//! Generic-stream symmetric Peer RPC server & client engine (`M6-04` / `M6-05`).
//!
//! Designed directly over `AuthenticatedServerStream<S>` / `AuthenticatedClientStream<S>`
//! (`S: AsyncRead + AsyncWrite + Unpin + Send + 'static`), so both M6 Tailscale TCP listeners
//! and M7 cloud Relay WSS tunnels reuse this exact service and client without modification.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;

use super::grant::{
    PairingV2Payload, PeerInviteRedeemRequest, PeerInviteRedeemResponse, constant_time_eq_ascii,
};
use super::identity::{HostIdentity, encode_lower_hex};
use super::mtls::{
    AcceptedPeerStream, AuthenticatedClientStream, AuthenticatedServerStream, PeerMtlsAcceptor,
    PeerMtlsConnector, build_pair_enrollment_client_config, peer_server_name,
};
use super::policy::audit_remote_json_value;
use super::relay_client::{RelayTlsConfig, open_relay_dial_stream_with_token};
use super::rpc::{
    AuthorizedFileBytesScope, AuthorizedThreadIndexSnapshot, AuthorizedThreadViewSnapshot,
    GetThreadPathParams, GetThreadPathResponse, ListRemoteThreadsParams,
    ListRemoteThreadsResponse, ListSharedWorkspacesResponse, ListThreadIndexParams,
    ListThreadIndexResponse, MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES, METHOD_AUTHORIZE_FILE_BYTES,
    METHOD_AUTHORIZE_THREAD_INDEX,
    METHOD_AUTHORIZE_THREAD_VIEW, METHOD_CHECK_THREAD_INDEX_VISIBILITY, METHOD_CREATE_THREAD,
    METHOD_DELEGATE_RECONCILE, METHOD_DELEGATE_START, METHOD_DELEGATE_STATUS,
    METHOD_GET_CAPABILITIES, METHOD_GET_THREAD_PATH, METHOD_LIST_CHANGES, METHOD_LIST_DIR,
    METHOD_LIST_SHARED_WORKSPACES, METHOD_LIST_THREAD_INDEX, METHOD_LIST_THREADS,
    METHOD_READ_FILE, METHOD_READ_FILE_BYTES, METHOD_READ_THREAD, METHOD_RESOLVE_INTERACTION,
    METHOD_SUBSCRIBE_THREAD_INDEX, METHOD_SUBSCRIBE_THREAD_VIEW, METHOD_THREAD_CANCEL,
    METHOD_THREAD_SEND, METHOD_THREAD_TRANSCRIPT_SNAPSHOT, METHOD_UNSUBSCRIBE_THREAD_INDEX,
    METHOD_UNSUBSCRIBE_THREAD_VIEW, METHOD_UPDATE_THREAD_CONFIG, METHOD_VERIFY_FILE_BYTES_GRANT,
    METHOD_WATCH_REGISTER, METHOD_WATCH_TERMINAL_CALLBACK, PeerPushEvent, PeerRpcError,
    PeerRpcFrame, ReadRemoteThreadParams, RemoteCapabilitiesResponse, RemoteCreateThreadParams,
    RemoteCreateThreadResponse, RemoteDelegateReconcileParams, RemoteDelegateReconcileResponse,
    RemoteDelegateStartParams, RemoteDelegateStartResponse, RemoteDelegateStatusParams,
    RemoteGetCapabilitiesParams, RemoteListChangesParams, RemoteListChangesResponse,
    RemoteListDirParams, RemoteListDirResponse, RemoteReadFileBytesParams,
    RemoteReadFileBytesResponse, RemoteReadFileParams, RemoteReadFileResponse,
    RemoteResolveInteractionParams, RemoteResolveInteractionResponse, RemoteThreadCancelParams,
    RemoteThreadSendParams, RemoteThreadViewUpdate, RemoteUpdateThreadConfigParams,
    RemoteUpdateThreadConfigResponse, RemoteWatchRegisterParams, RemoteWatchRegisterResponse,
    SubscribeThreadIndexParams, SubscribeThreadIndexResponse, SubscribeThreadViewParams,
    SubscribeThreadViewResponse, ThreadIndexVisibilityCheckParams,
    ThreadIndexVisibilityCheckResponse, ThreadTranscriptSnapshotParams,
    UnsubscribeThreadIndexParams, UnsubscribeThreadViewParams, VerifyFileBytesGrantParams,
    VerifyFileBytesGrantResponse, WatchTerminalCallbackParams, read_rpc_frame, write_rpc_frame,
};
use super::scoped_fs::{
    DEFAULT_REMOTE_FILE_CHUNK_BYTES, MAX_REMOTE_FILE_BYTES_TOTAL, MAX_REMOTE_FILE_CHUNK_BYTES,
    ScopedFileChunkRead, ScopedFileChunkRequest, ScopedFsError, compute_workspace_root_identity,
    read_scoped_file_chunk,
};
use super::tailnet::bind_peer_tcp_listener;
use super::view_stream::{
    RemoteDeltaCoalescer, ThreadIndexEventImpact, classify_thread_index_event,
    matches_remote_thread_index_filter, matches_remote_thread_view_filter,
};
use super::PeerError;
use crate::command::{CoreEvent, SequencedEvent};
use crate::control::{
    ControlClient, ControlRequest, ControlResponse, EventSubscription, EventSubscriptionRegistry,
    PeerRpcControlReply, SubscriberFrame,
};
use crate::model::TranscriptPage;
use crate::store::unix_epoch_ms;

const DEFAULT_RPC_CALL_TIMEOUT: Duration = Duration::from_secs(15);
const PAIR_ENROLLMENT_MAX_FRAME_BYTES: usize = 16 * 1024;
const PAIR_ENROLLMENT_TIMEOUT: Duration = Duration::from_secs(15);
const PAIR_ENROLLMENT_DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_VIEW_SUBSCRIPTION_CAPACITY: usize = 64;
const MAX_VIEW_SUBSCRIPTION_CAPACITY: usize = 1024;
const STREAM_WRITE_QUEUE_CAPACITY: usize = 128;
const CLIENT_PUSH_QUEUE_CAPACITY: usize = 256;
const THREAD_INDEX_SUBSCRIPTION_CAPACITY: usize = 256;
const THREAD_INDEX_COALESCE_WINDOW: Duration = Duration::from_millis(250);
pub const MAX_GLOBAL_FILE_BYTES_CONCURRENCY: usize = 8;

static NEXT_PEER_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// Live server-side counters for Peer RPC traffic and remote view subscriptions (observability & tests).
#[derive(Debug, Default)]
pub struct PeerRpcServerMetrics {
    pub total_requests: AtomicUsize,
    pub list_threads_requests: AtomicUsize,
    pub read_thread_requests: AtomicUsize,
    pub delegate_start_requests: AtomicUsize,
    pub delegate_reconcile_requests: AtomicUsize,
    pub resolve_interaction_requests: AtomicUsize,
    pub snapshot_resync_requests: AtomicUsize,
    pub active_view_subscriptions: AtomicUsize,
    pub total_view_subscribes: AtomicUsize,
    pub total_view_unsubscribes: AtomicUsize,
}

impl PeerRpcServerMetrics {
    pub fn total_requests(&self) -> usize {
        self.total_requests.load(Ordering::Relaxed)
    }

    pub fn list_threads_requests(&self) -> usize {
        self.list_threads_requests.load(Ordering::Relaxed)
    }

    pub fn active_view_subscriptions(&self) -> usize {
        self.active_view_subscriptions.load(Ordering::Relaxed)
    }

    pub fn total_view_subscribes(&self) -> usize {
        self.total_view_subscribes.load(Ordering::Relaxed)
    }

    pub fn total_view_unsubscribes(&self) -> usize {
        self.total_view_unsubscribes.load(Ordering::Relaxed)
    }

    pub fn snapshot_resync_requests(&self) -> usize {
        self.snapshot_resync_requests.load(Ordering::Relaxed)
    }

    pub fn resolve_interaction_requests(&self) -> usize {
        self.resolve_interaction_requests.load(Ordering::Relaxed)
    }
}

/// Server-side backend wiring Peer RPC requests into a `CoreRuntime`'s `ControlClient`
/// and `EventSubscriptionRegistry`.
#[derive(Clone)]
pub struct PeerRpcBackend {
    local_host_id: String,
    control: ControlClient,
    subscriptions: EventSubscriptionRegistry<SequencedEvent>,
    metrics: Arc<PeerRpcServerMetrics>,
    file_bytes_semaphore: Arc<Semaphore>,
}

impl PeerRpcBackend {
    pub fn new(
        local_host_id: impl Into<String>,
        control: ControlClient,
        subscriptions: EventSubscriptionRegistry<SequencedEvent>,
    ) -> Self {
        Self {
            local_host_id: local_host_id.into(),
            control,
            subscriptions,
            metrics: Arc::new(PeerRpcServerMetrics::default()),
            file_bytes_semaphore: Arc::new(Semaphore::new(MAX_GLOBAL_FILE_BYTES_CONCURRENCY)),
        }
    }

    /// Overrides the concurrency semaphore so direct TCP and Relay WSS backends share one
    /// host-wide limit (`P2-06`).
    pub fn with_file_bytes_semaphore(mut self, semaphore: Arc<Semaphore>) -> Self {
        self.file_bytes_semaphore = semaphore;
        self
    }

    pub fn file_bytes_semaphore(&self) -> &Arc<Semaphore> {
        &self.file_bytes_semaphore
    }

    pub fn local_host_id(&self) -> &str {
        &self.local_host_id
    }

    pub fn metrics(&self) -> &Arc<PeerRpcServerMetrics> {
        &self.metrics
    }

    pub fn subscriptions(&self) -> &EventSubscriptionRegistry<SequencedEvent> {
        &self.subscriptions
    }

    async fn call_core(
        &self,
        caller_host_id: &str,
        caller_fp: &str,
        conn_id: u64,
        method: &str,
        params: Value,
    ) -> PeerRpcControlReply {
        match self
            .control
            .call_async(ControlRequest::PeerRpcCall {
                caller_host_id: caller_host_id.to_string(),
                caller_fp: caller_fp.to_string(),
                conn_id,
                method: method.to_string(),
                params,
            })
            .await
        {
            Ok(ControlResponse::PeerRpcResult(reply)) => reply,
            Ok(_) => PeerRpcControlReply::err(
                500,
                "internal_error",
                "unexpected control response for PeerRpcCall",
            ),
            Err(err) => PeerRpcControlReply::err(
                err.status_code(),
                "control_error",
                err.to_string(),
            ),
        }
    }

    pub(crate) async fn has_active_peer_invite(&self) -> bool {
        matches!(
            self.control
                .call_async(ControlRequest::HasActivePeerInvite)
                .await,
            Ok(ControlResponse::HasActivePeerInvite(true))
        )
    }

    pub(crate) async fn redeem_peer_invite_enrollment(
        &self,
        invite_id: String,
        secret: String,
        peer_host_id: String,
        peer_cert_fp: String,
        peer_display_name: String,
    ) -> PeerInviteRedeemResponse {
        match self
            .control
            .call_async(ControlRequest::RedeemPeerInviteEnrollment {
                invite_id,
                secret,
                peer_host_id,
                peer_cert_fp,
                peer_display_name,
            })
            .await
        {
            Ok(ControlResponse::PeerInviteRedeemed(resp)) => resp,
            Ok(_) => PeerInviteRedeemResponse::err(
                "internal_error",
                "unexpected control response for RedeemPeerInviteEnrollment",
            ),
            Err(err) => PeerInviteRedeemResponse::err("control_error", err.to_string()),
        }
    }
}

struct ActiveRemoteViewSub {
    resync_tx: mpsc::UnboundedSender<()>,
    task: JoinHandle<()>,
}

fn decode_hex_32(hex: &str) -> Result<[u8; 32], PeerError> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return Err(PeerError::InvalidInput(
            "pairing secret must be 64 hex characters".into(),
        ));
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = (bytes[i * 2] as char)
            .to_digit(16)
            .ok_or_else(|| PeerError::InvalidInput("invalid hex in pairing secret".into()))?;
        let lo = (bytes[i * 2 + 1] as char)
            .to_digit(16)
            .ok_or_else(|| PeerError::InvalidInput("invalid hex in pairing secret".into()))?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

fn encode_pairing_secret_b64(secret_hex: &str) -> Result<String, PeerError> {
    let raw = decode_hex_32(secret_hex)?;
    Ok(URL_SAFE_NO_PAD.encode(raw))
}

fn decode_pairing_secret_b64(secret_b64: &str) -> Result<String, PeerError> {
    let trimmed = secret_b64.trim();
    let decoded = URL_SAFE_NO_PAD
        .decode(trimmed.as_bytes())
        .or_else(|_| URL_SAFE.decode(trimmed.as_bytes()))
        .or_else(|_| STANDARD.decode(trimmed.as_bytes()))
        .map_err(|err| PeerError::InvalidInput(format!("invalid secret_b64: {err}")))?;
    if decoded.len() == 32 {
        return Ok(encode_lower_hex(&decoded));
    }
    if decoded.len() == 64 && decoded.iter().all(|b| b.is_ascii_hexdigit()) {
        return Ok(String::from_utf8_lossy(&decoded).to_ascii_lowercase());
    }
    Err(PeerError::InvalidInput(
        "secret_b64 must decode to 32 raw bytes".into(),
    ))
}

async fn read_bounded_json_frame<R, T>(reader: &mut R, max_bytes: usize) -> Result<T, PeerError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .await
        .map_err(|err| PeerError::Io(format!("failed reading enrollment frame length: {err}")))?;
    let frame_len = u32::from_be_bytes(len_buf) as usize;
    if frame_len == 0 || frame_len > max_bytes {
        return Err(PeerError::InvalidInput(format!(
            "enrollment frame length {frame_len} out of bounds (1..={max_bytes})"
        )));
    }
    let mut payload = vec![0u8; frame_len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|err| PeerError::Io(format!("failed reading enrollment frame body: {err}")))?;
    serde_json::from_slice(&payload)
        .map_err(|err| PeerError::InvalidInput(format!("invalid enrollment JSON frame: {err}")))
}

async fn write_bounded_json_frame<W, T>(
    writer: &mut W,
    value: &T,
    max_bytes: usize,
) -> Result<(), PeerError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = serde_json::to_vec(value)
        .map_err(|err| PeerError::InvalidInput(format!("encode enrollment JSON frame: {err}")))?;
    if payload.is_empty() || payload.len() > max_bytes {
        return Err(PeerError::InvalidInput(format!(
            "enrollment response frame length {} out of bounds (1..={max_bytes})",
            payload.len()
        )));
    }
    let len_buf = (payload.len() as u32).to_be_bytes();
    writer
        .write_all(&len_buf)
        .await
        .map_err(|err| PeerError::Io(format!("write enrollment frame length failed: {err}")))?;
    writer
        .write_all(&payload)
        .await
        .map_err(|err| PeerError::Io(format!("write enrollment frame body failed: {err}")))?;
    writer
        .flush()
        .await
        .map_err(|err| PeerError::Io(format!("flush enrollment frame failed: {err}")))?;
    Ok(())
}

/// Handles a single-shot `sb-pair/1` remote enrollment exchange over a verified TLS 1.3 stream,
/// then immediately closes the stream. Never enters everyday Peer RPC dispatch (`WO-130`).
pub async fn handle_pair_enrollment_stream<S>(
    mut stream: tokio_rustls::server::TlsStream<S>,
    peer_host_id: String,
    peer_cert_fp: String,
    backend: Arc<PeerRpcBackend>,
) -> Result<(), PeerError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let result = tokio::time::timeout(PAIR_ENROLLMENT_TIMEOUT, async {
        let req: PeerInviteRedeemRequest =
            match read_bounded_json_frame(&mut stream, PAIR_ENROLLMENT_MAX_FRAME_BYTES).await {
                Ok(req) => req,
                Err(err) => {
                    let resp = PeerInviteRedeemResponse::err("invalid_request", err.to_string());
                    let _ = write_bounded_json_frame(
                        &mut stream,
                        &resp,
                        PAIR_ENROLLMENT_MAX_FRAME_BYTES,
                    )
                    .await;
                    let _ = stream.shutdown().await;
                    return Err(err);
                }
            };

        let resp = match decode_pairing_secret_b64(&req.secret_b64) {
            Ok(secret_hex) => {
                backend
                    .redeem_peer_invite_enrollment(
                        req.invite_id,
                        secret_hex,
                        peer_host_id,
                        peer_cert_fp,
                        req.peer_display_name,
                    )
                    .await
            }
            Err(err) => PeerInviteRedeemResponse::err("invalid_request", err.to_string()),
        };

        write_bounded_json_frame(&mut stream, &resp, PAIR_ENROLLMENT_MAX_FRAME_BYTES).await?;
        let _ = stream.shutdown().await;
        Ok(())
    })
    .await;

    match result {
        Ok(inner) => inner,
        Err(_) => {
            let _ = stream.shutdown().await;
            Err(PeerError::Io(
                "sb-pair/1 enrollment stream timed out".into(),
            ))
        }
    }
}

/// Redeems a decoded `p4dpair2:` invite over an already-connected raw async stream `S`
/// (direct TCP or WSS `p4d-relay` `WsOpaqueStream`) using the `sb-pair/1` TLS 1.3 handshake (`WO-130`).
pub async fn redeem_peer_invite_over_stream<S>(
    identity: &HostIdentity,
    invite: &PairingV2Payload,
    device_name: &str,
    raw_stream: S,
) -> Result<PeerInviteRedeemResponse, PeerError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let display_name = device_name.trim();
    if display_name.is_empty() {
        return Err(PeerError::InvalidInput(
            "device_name must not be empty".into(),
        ));
    }
    let config = Arc::new(build_pair_enrollment_client_config(
        identity,
        &invite.issuer_host_id,
        &invite.issuer_fp,
    )?);
    let connector = TlsConnector::from(config);
    let server_name = peer_server_name(&invite.issuer_host_id)?;
    let secret_b64 = encode_pairing_secret_b64(&invite.secret)?;

    tokio::time::timeout(PAIR_ENROLLMENT_TIMEOUT, async {
        let mut tls = connector.connect(server_name, raw_stream).await.map_err(|err| {
            let is_tls_error = err
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
                .is_some();
            if is_tls_error {
                PeerError::TrustRejected(format!("sb-pair/1 TLS handshake failed: {err}"))
            } else {
                PeerError::Io(format!("sb-pair/1 transport failed during handshake: {err}"))
            }
        })?;

        let req = PeerInviteRedeemRequest {
            invite_id: invite.invite_id.clone(),
            secret_b64,
            peer_display_name: display_name.to_string(),
        };
        write_bounded_json_frame(&mut tls, &req, PAIR_ENROLLMENT_MAX_FRAME_BYTES).await?;
        let resp: PeerInviteRedeemResponse =
            read_bounded_json_frame(&mut tls, PAIR_ENROLLMENT_MAX_FRAME_BYTES).await?;
        let _ = tls.shutdown().await;
        Ok(resp)
    })
    .await
    .map_err(|_| PeerError::Io("sb-pair/1 enrollment request timed out".into()))?
}

/// Redeems a decoded `p4dpair2:` invite over TLS (`sb-pair/1`), trying direct TCP endpoints first
/// and automatically falling back to `invite.relay_url` (`WSS /dial/<issuer_host_id>`) when
/// direct endpoints are unavailable (`WO-130`).
pub async fn redeem_peer_invite_over_tls(
    identity: &HostIdentity,
    invite: &PairingV2Payload,
    device_name: &str,
    relay_tls: &RelayTlsConfig,
) -> Result<PeerInviteRedeemResponse, PeerError> {
    redeem_peer_invite_over_tls_with_relay_token(identity, invite, device_name, relay_tls, None)
        .await
}

/// Redeems a decoded `p4dpair2:` invite over TLS (`sb-pair/1`), optionally attaching a self-hosted
/// relay pre-shared access token when dialing `invite.relay_url` (`WO-156`).
pub async fn redeem_peer_invite_over_tls_with_relay_token(
    identity: &HostIdentity,
    invite: &PairingV2Payload,
    device_name: &str,
    relay_tls: &RelayTlsConfig,
    relay_auth_token: Option<&str>,
) -> Result<PeerInviteRedeemResponse, PeerError> {
    let mut last_direct_err: Option<PeerError> = None;

    for ep in &invite.endpoints {
        let trimmed = ep.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tcp = match tokio::time::timeout(
            PAIR_ENROLLMENT_DIRECT_CONNECT_TIMEOUT,
            TcpStream::connect(trimmed),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) => {
                last_direct_err = Some(PeerError::Io(format!(
                    "connect to invite endpoint '{trimmed}' failed: {err}"
                )));
                continue;
            }
            Err(_) => {
                last_direct_err = Some(PeerError::Io(format!(
                    "connect to invite endpoint '{trimmed}' timed out"
                )));
                continue;
            }
        };
        let _ = tcp.set_nodelay(true);
        match redeem_peer_invite_over_stream(identity, invite, device_name, tcp).await {
            Ok(resp) => return Ok(resp),
            Err(err @ PeerError::TrustRejected(_)) => return Err(err),
            Err(err) => last_direct_err = Some(err),
        }
    }

    if let Some(relay_url) = invite
        .relay_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let stream = open_relay_dial_stream_with_token(
            relay_url,
            &invite.issuer_host_id,
            relay_tls,
            relay_auth_token,
        )
        .await?;
        return redeem_peer_invite_over_stream(identity, invite, device_name, stream).await;
    }

    if let Some(err) = last_direct_err {
        return Err(err);
    }

    Err(PeerError::Io(format!(
        "invite '{}' has no reachable endpoints or relay_url",
        invite.invite_id
    )))
}

/// Performs an ALPN-routed TLS 1.3 server handshake over any generic async stream `S`
/// (reused identically by M6 Tailscale TCP and M7 Relay WSS tunnels):
/// - `workbench-peer/1` -> everyday mTLS Peer RPC (`serve_mtls_stream`)
/// - `sb-pair/1` -> single-shot first-time enrollment (`handle_pair_enrollment_stream`) ONLY when
///   an active unconsumed invite exists on this host.
pub async fn accept_and_serve_stream<S>(
    acceptor: &PeerMtlsAcceptor,
    raw_stream: S,
    backend: Arc<PeerRpcBackend>,
) -> Result<(), PeerError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let backend_check = Arc::clone(&backend);
    match acceptor
        .accept_alpn(raw_stream, move || async move {
            backend_check.has_active_peer_invite().await
        })
        .await?
    {
        AcceptedPeerStream::PeerRpc(authed) => serve_mtls_stream(authed, backend).await,
        AcceptedPeerStream::PairEnrollment {
            stream,
            peer_host_id,
            peer_cert_fp,
        } => handle_pair_enrollment_stream(stream, peer_host_id, peer_cert_fp, backend).await,
    }
}

/// Serves multiplexed Peer RPC frames on an already-authenticated mTLS server stream `S`.
pub async fn serve_mtls_stream<S>(
    stream: AuthenticatedServerStream<S>,
    backend: Arc<PeerRpcBackend>,
) -> Result<(), PeerError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let caller_host_id = stream.peer().host_id.clone();
    let caller_fp = stream.peer().cert_sha256.clone();
    let conn_id = NEXT_PEER_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (out_tx, mut out_rx) = mpsc::channel::<PeerRpcFrame>(STREAM_WRITE_QUEUE_CAPACITY);

    let writer_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if write_rpc_frame(&mut writer, &frame).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });

    let active_subs: Arc<Mutex<HashMap<u64, ActiveRemoteViewSub>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let active_index_sub: Arc<Mutex<Option<(u64, JoinHandle<()>)>>> =
        Arc::new(Mutex::new(None));
    let conn_file_bytes_inflight = Arc::new(AtomicBool::new(false));
    let next_sub_id = Arc::new(AtomicU64::new(1));

    let loop_result: Result<(), PeerError> = loop {
        let frame = match read_rpc_frame(&mut reader).await {
            Ok(Some(f)) => f,
            Ok(None) => break Ok(()),
            Err(err) => break Err(err),
        };

        match frame {
            PeerRpcFrame::Request { id, method, params } => {
                backend.metrics.total_requests.fetch_add(1, Ordering::Relaxed);
                match method.as_str() {
                    METHOD_LIST_THREADS => {
                        backend
                            .metrics
                            .list_threads_requests
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    METHOD_READ_THREAD => {
                        backend
                            .metrics
                            .read_thread_requests
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    METHOD_DELEGATE_START => {
                        backend
                            .metrics
                            .delegate_start_requests
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    METHOD_DELEGATE_RECONCILE => {
                        backend
                            .metrics
                            .delegate_reconcile_requests
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    METHOD_RESOLVE_INTERACTION => {
                        backend
                            .metrics
                            .resolve_interaction_requests
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    METHOD_THREAD_TRANSCRIPT_SNAPSHOT => {
                        backend
                            .metrics
                            .snapshot_resync_requests
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                }

                // Hard security boundary: audit EVERY incoming RPC parameter tree against
                // `policy::FORBIDDEN_REMOTE_FIELDS` BEFORE any deserialization or CoreWorker hop.
                if let Err(rej) = audit_remote_json_value(&params) {
                    let resp = PeerRpcFrame::Response {
                        id,
                        ok: false,
                        status_code: rej.status_code,
                        error_code: Some(rej.code),
                        error_message: Some(rej.reason),
                        result: None,
                    };
                    if out_tx.send(resp).await.is_err() {
                        break Ok(());
                    }
                    continue;
                }

                let backend_c = Arc::clone(&backend);
                let out_tx_c = out_tx.clone();
                let caller_c = caller_host_id.clone();
                let caller_fp_c = caller_fp.clone();
                let active_subs_c = Arc::clone(&active_subs);
                let active_index_sub_c = Arc::clone(&active_index_sub);
                let conn_file_bytes_inflight_c = Arc::clone(&conn_file_bytes_inflight);
                let next_sub_id_c = Arc::clone(&next_sub_id);

                tokio::spawn(async move {
                    let reply = dispatch_server_request(
                        &backend_c,
                        &caller_c,
                        &caller_fp_c,
                        conn_id,
                        &method,
                        params,
                        &out_tx_c,
                        &active_subs_c,
                        &active_index_sub_c,
                        &conn_file_bytes_inflight_c,
                        &next_sub_id_c,
                    )
                    .await;
                    let frame = PeerRpcFrame::Response {
                        id,
                        ok: reply.ok,
                        status_code: reply.status_code,
                        error_code: reply.error_code,
                        error_message: reply.error_message,
                        result: reply.result,
                    };
                    let _ = out_tx_c.send(frame).await;
                });
            }
            PeerRpcFrame::Response { .. } | PeerRpcFrame::Event { .. } => {
                // Server connections only process incoming requests.
            }
        }
    };

    // Connection teardown: immediately abort and release every active view & index subscription.
    if let Some((_, index_task)) = active_index_sub
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
    {
        index_task.abort();
    }
    let drained: Vec<ActiveRemoteViewSub> = {
        let mut guard = active_subs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.drain().map(|(_, sub)| sub).collect()
    };
    let dropped_count = drained.len();
    for sub in drained {
        sub.task.abort();
    }
    if dropped_count > 0 {
        backend
            .metrics
            .active_view_subscriptions
            .fetch_sub(dropped_count, Ordering::Relaxed);
        backend
            .metrics
            .total_view_unsubscribes
            .fetch_add(dropped_count, Ordering::Relaxed);
    }

    drop(out_tx);
    let _ = writer_task.await;
    loop_result
}

struct AtomicFlagResetGuard(Arc<AtomicBool>);

impl Drop for AtomicFlagResetGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_server_request(
    backend: &Arc<PeerRpcBackend>,
    caller_host_id: &str,
    caller_fp: &str,
    conn_id: u64,
    method: &str,
    params: Value,
    out_tx: &mpsc::Sender<PeerRpcFrame>,
    active_subs: &Arc<Mutex<HashMap<u64, ActiveRemoteViewSub>>>,
    active_index_sub: &Arc<Mutex<Option<(u64, JoinHandle<()>)>>>,
    conn_file_bytes_inflight: &Arc<AtomicBool>,
    next_sub_id: &Arc<AtomicU64>,
) -> PeerRpcControlReply {
    match method {
        // Internal-only control methods; MUST NEVER be directly reachable from the wire.
        METHOD_AUTHORIZE_THREAD_VIEW
        | METHOD_AUTHORIZE_THREAD_INDEX
        | METHOD_CHECK_THREAD_INDEX_VISIBILITY
        | METHOD_AUTHORIZE_FILE_BYTES
        | METHOD_VERIFY_FILE_BYTES_GRANT => PeerRpcControlReply::err(
            404,
            "unknown_method",
            format!("unsupported Peer RPC method '{method}'"),
        ),
        METHOD_SUBSCRIBE_THREAD_INDEX => {
            let _parsed: SubscribeThreadIndexParams = match serde_json::from_value(params) {
                Ok(v) => v,
                Err(err) => {
                    let code = if err.to_string().contains("unknown field") {
                        "unknown_field"
                    } else {
                        "invalid_payload"
                    };
                    return PeerRpcControlReply::err(400, code, err.to_string());
                }
            };
            let filter_caller = caller_host_id.to_string();
            let event_sub = backend
                .subscriptions
                .subscribe_filtered(THREAD_INDEX_SUBSCRIPTION_CAPACITY, move |ev| {
                    matches_remote_thread_index_filter(&filter_caller, ev)
                });
            let auth_reply = backend
                .call_core(
                    caller_host_id,
                    caller_fp,
                    conn_id,
                    METHOD_AUTHORIZE_THREAD_INDEX,
                    json!({}),
                )
                .await;
            if !auth_reply.ok {
                drop(event_sub);
                return auth_reply;
            }
            let Some(result_val) = auth_reply.result else {
                drop(event_sub);
                return PeerRpcControlReply::err(
                    500,
                    "internal_error",
                    "missing thread index authorization payload",
                );
            };
            let snap: AuthorizedThreadIndexSnapshot = match serde_json::from_value(result_val) {
                Ok(v) => v,
                Err(err) => {
                    drop(event_sub);
                    return PeerRpcControlReply::err(
                        500,
                        "internal_error",
                        format!("failed to decode thread index snapshot: {err}"),
                    );
                }
            };

            let sub_id = next_sub_id.fetch_add(1, Ordering::Relaxed);
            let host_id = snap.host_id.clone();
            let task = spawn_thread_index_forwarder(
                sub_id,
                caller_host_id.to_string(),
                caller_fp.to_string(),
                conn_id,
                host_id.clone(),
                snap.grant_id,
                snap.grant_version,
                snap.grant_expires_at_ms,
                snap.visible_thread_ids,
                snap.visible_digest,
                event_sub,
                out_tx.clone(),
                Arc::clone(backend),
                Arc::downgrade(active_index_sub),
            );
            {
                let mut guard = active_index_sub
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some((_, old_task)) = guard.replace((sub_id, task)) {
                    old_task.abort();
                }
            }
            PeerRpcControlReply::ok(
                serde_json::to_value(SubscribeThreadIndexResponse {
                    host_id,
                    subscription_id: sub_id,
                })
                .unwrap_or_else(|_| json!({})),
            )
        }
        METHOD_UNSUBSCRIBE_THREAD_INDEX => {
            let parsed: UnsubscribeThreadIndexParams = match serde_json::from_value(params) {
                Ok(v) => v,
                Err(err) => {
                    return PeerRpcControlReply::err(400, "invalid_payload", err.to_string());
                }
            };
            let removed = {
                let mut guard = active_index_sub
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if guard
                    .as_ref()
                    .is_some_and(|(id, _)| *id == parsed.subscription_id)
                {
                    guard.take().map(|(_, task)| task)
                } else {
                    None
                }
            };
            if let Some(task) = removed {
                task.abort();
                PeerRpcControlReply::ok(json!({
                    "unsubscribed": true,
                    "subscription_id": parsed.subscription_id,
                }))
            } else {
                PeerRpcControlReply::ok(json!({
                    "unsubscribed": false,
                    "subscription_id": parsed.subscription_id,
                }))
            }
        }
        METHOD_READ_FILE_BYTES => {
            let req: RemoteReadFileBytesParams = match serde_json::from_value(params.clone()) {
                Ok(v) => v,
                Err(err) => {
                    let code = if err.to_string().contains("unknown field") {
                        "unknown_field"
                    } else {
                        "invalid_payload"
                    };
                    return PeerRpcControlReply::err(400, code, err.to_string());
                }
            };
            let length = req.length.unwrap_or(DEFAULT_REMOTE_FILE_CHUNK_BYTES);
            if length == 0 || length > MAX_REMOTE_FILE_CHUNK_BYTES {
                return PeerRpcControlReply::err(
                    400,
                    "invalid_range",
                    format!(
                        "chunk length must be between 1 and {MAX_REMOTE_FILE_CHUNK_BYTES} bytes"
                    ),
                );
            }
            if req.offset > MAX_REMOTE_FILE_BYTES_TOTAL
                || req.offset.checked_add(length as u64).is_none()
            {
                return PeerRpcControlReply::err(
                    400,
                    "invalid_range",
                    "requested file byte range is out of bounds",
                );
            }
            if req.offset > 0
                && req
                    .expected_revision
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
            {
                return PeerRpcControlReply::err(
                    400,
                    "invalid_payload",
                    "non-zero offset requires expected_revision",
                );
            }

            if conn_file_bytes_inflight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return PeerRpcControlReply::err(
                    503,
                    "busy",
                    "another read_file_bytes request is already in flight on this connection",
                );
            }
            let _conn_slot = AtomicFlagResetGuard(Arc::clone(conn_file_bytes_inflight));
            let Ok(_global_permit) = Arc::clone(&backend.file_bytes_semaphore).try_acquire_owned()
            else {
                return PeerRpcControlReply::err(
                    503,
                    "busy",
                    "host file transfer concurrency limit reached; retry shortly",
                );
            };

            let auth_reply = backend
                .call_core(
                    caller_host_id,
                    caller_fp,
                    conn_id,
                    METHOD_AUTHORIZE_FILE_BYTES,
                    params,
                )
                .await;
            if !auth_reply.ok {
                return auth_reply;
            }
            let Some(scope_val) = auth_reply.result else {
                return PeerRpcControlReply::err(
                    500,
                    "internal_error",
                    "missing file_bytes authorization scope",
                );
            };
            let scope: AuthorizedFileBytesScope = match serde_json::from_value(scope_val) {
                Ok(v) => v,
                Err(err) => {
                    return PeerRpcControlReply::err(
                        500,
                        "internal_error",
                        format!("failed to decode file_bytes scope: {err}"),
                    );
                }
            };
            if scope
                .grant_expires_at_ms
                .is_some_and(|exp| unix_epoch_ms() >= exp)
            {
                return PeerRpcControlReply::err(
                    403,
                    "permission_denied",
                    "caller peer permission grant has expired",
                );
            }

            let root_path = PathBuf::from(&scope.local_root);
            let rel_path = req.relative_path.clone();
            let expected_rev = req.expected_revision.clone();
            let grant_id = scope.grant_id.clone();
            let grant_version = scope.grant_version;
            let root_identity = scope.root_identity.clone();
            let offset = req.offset;

            // Perform ALL blocking disk I/O (scoped chunk read + post-read OS root identity
            // verification) inside ONE bounded `spawn_blocking` task BEFORE the final CoreWorker
            // authorization gate so zero blocking I/O ever executes after final authorization (`P1-R3-02`).
            let io_res = tokio::task::spawn_blocking(
                move || -> Result<ScopedFileChunkRead, ScopedFsError> {
                    let chunk_req = ScopedFileChunkRequest {
                        workspace_root: &root_path,
                        relative_path: &rel_path,
                        offset,
                        length,
                        expected_revision: expected_rev.as_deref(),
                        max_total_bytes: MAX_REMOTE_FILE_BYTES_TOTAL,
                        grant_id: &grant_id,
                        grant_version,
                        root_identity: &root_identity,
                    };
                    let chunk = read_scoped_file_chunk(&chunk_req)?;
                    let post_root_id = compute_workspace_root_identity(&root_path)?;
                    if !constant_time_eq_ascii(&post_root_id, &root_identity) {
                        return Err(ScopedFsError::RootIdentityMismatch);
                    }
                    Ok(chunk)
                },
            )
            .await;

            let chunk = match io_res {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(fs_err)) => {
                    return PeerRpcControlReply::err(
                        fs_err.file_bytes_http_status(),
                        fs_err.error_code(),
                        fs_err.remote_message(),
                    );
                }
                Err(_) => {
                    return PeerRpcControlReply::err(
                        500,
                        "fs_io_error",
                        "scoped file read worker failed",
                    );
                }
            };

            // Final authorization gate in CoreWorker (grant / version / expiry /
            // `allow_read_file_bytes` / workspace binding) executes strictly AFTER all blocking
            // disk I/O completes; upon approval, encode and return immediately (`P1-R3-02`).
            let verify_params = serde_json::to_value(VerifyFileBytesGrantParams {
                shared_workspace_id: scope.shared_workspace_id.clone(),
                grant_id: scope.grant_id.clone(),
                grant_version: scope.grant_version,
                root_identity: scope.root_identity.clone(),
            })
            .unwrap_or_else(|_| json!({}));
            let verify_reply = backend
                .call_core(
                    caller_host_id,
                    caller_fp,
                    conn_id,
                    METHOD_VERIFY_FILE_BYTES_GRANT,
                    verify_params,
                )
                .await;
            let still_authorized = verify_reply
                .ok
                .then_some(verify_reply.result)
                .flatten()
                .and_then(|v| serde_json::from_value::<VerifyFileBytesGrantResponse>(v).ok())
                .is_some_and(|r| r.authorized);
            if !still_authorized {
                return PeerRpcControlReply::err(
                    403,
                    "permission_denied",
                    "caller peer permission grant changed or was revoked during file read",
                );
            }

            let bytes_read = chunk.bytes.len();
            let data_base64 = STANDARD.encode(&chunk.bytes);
            PeerRpcControlReply::ok(
                serde_json::to_value(RemoteReadFileBytesResponse {
                    host_id: scope.host_id,
                    shared_workspace_id: scope.shared_workspace_id,
                    relative_path: chunk.relative_path,
                    revision: chunk.revision,
                    offset: chunk.offset,
                    bytes_read,
                    total_bytes: chunk.total_bytes,
                    eof: chunk.eof,
                    mime_hint: chunk.mime_hint,
                    content_sha256: chunk.content_sha256,
                    data_base64,
                })
                .unwrap_or_else(|_| json!({})),
            )
        }
        METHOD_SUBSCRIBE_THREAD_VIEW => {
            let parsed: SubscribeThreadViewParams = match serde_json::from_value(params.clone()) {
                Ok(v) => v,
                Err(err) => {
                    let code = if err.to_string().contains("unknown field") {
                        "unknown_field"
                    } else {
                        "invalid_payload"
                    };
                    return PeerRpcControlReply::err(400, code, err.to_string());
                }
            };
            let queue_cap = parsed
                .queue_capacity
                .unwrap_or(DEFAULT_VIEW_SUBSCRIPTION_CAPACITY)
                .clamp(1, MAX_VIEW_SUBSCRIPTION_CAPACITY);

            // Register filtered subscriber BEFORE capturing the initial snapshot so zero live
            // updates occurring during snapshot capture are missed, while unrelated threads
            // consume 0 queue slots and never cause `Lagged` (`WO-119B`).
            let filter_tid = parsed.thread_id.trim().to_string();
            let filter_caller = caller_host_id.to_string();
            let event_sub = backend.subscriptions.subscribe_filtered(queue_cap, move |ev| {
                matches_remote_thread_view_filter(&filter_tid, &filter_caller, ev)
            });

            let auth_reply = backend
                .call_core(
                    caller_host_id,
                    caller_fp,
                    conn_id,
                    METHOD_AUTHORIZE_THREAD_VIEW,
                    params,
                )
                .await;
            if !auth_reply.ok {
                drop(event_sub);
                return auth_reply;
            }
            let Some(result_val) = auth_reply.result else {
                drop(event_sub);
                return PeerRpcControlReply::err(
                    500,
                    "internal_error",
                    "missing thread view snapshot payload",
                );
            };
            let snapshot_bundle: AuthorizedThreadViewSnapshot =
                match serde_json::from_value(result_val) {
                    Ok(v) => v,
                    Err(err) => {
                        drop(event_sub);
                        return PeerRpcControlReply::err(
                            500,
                            "internal_error",
                            format!("failed to decode thread view snapshot: {err}"),
                        );
                    }
                };

            let sub_id = next_sub_id.fetch_add(1, Ordering::Relaxed);
            let target_thread_id = snapshot_bundle.thread.thread_id.clone();
            let target_shared_workspace_id = snapshot_bundle.thread.shared_workspace_id.clone();
            let target_project_id = snapshot_bundle.project_id.clone();
            let grant_expires_at_ms = snapshot_bundle.grant_expires_at_ms;
            let host_id = snapshot_bundle.host_id.clone();

            // Enforce the unified 3 MiB frame-size budget BEFORE registering the subscription or
            // spawning the forwarder so an oversized snapshot returns `413 response_too_large`
            // cleanly without leaking a subscription or disconnecting the mTLS stream (`P1-04`).
            let response = SubscribeThreadViewResponse {
                host_id: host_id.clone(),
                subscription_id: sub_id,
                thread: snapshot_bundle.thread,
                snapshot: snapshot_bundle.snapshot,
                pending_interactions: snapshot_bundle.pending_interactions,
            };
            let encoded_len = serde_json::to_vec(&response)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if encoded_len > MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES {
                drop(event_sub);
                return PeerRpcControlReply::err(
                    413,
                    "response_too_large",
                    "response_too_large: subscribe_thread_view response exceeds frame size budget",
                );
            }

            let (resync_tx, resync_rx) = mpsc::unbounded_channel::<()>();

            {
                let mut guard = active_subs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let task = spawn_thread_view_forwarder(
                    sub_id,
                    caller_host_id.to_string(),
                    host_id,
                    target_thread_id,
                    target_shared_workspace_id,
                    target_project_id,
                    grant_expires_at_ms,
                    event_sub,
                    resync_rx,
                    out_tx.clone(),
                    Arc::downgrade(active_subs),
                    Arc::clone(&backend.metrics),
                );
                guard.insert(sub_id, ActiveRemoteViewSub { resync_tx, task });
                backend
                    .metrics
                    .active_view_subscriptions
                    .fetch_add(1, Ordering::Relaxed);
                backend
                    .metrics
                    .total_view_subscribes
                    .fetch_add(1, Ordering::Relaxed);
            }

            PeerRpcControlReply::ok(serde_json::to_value(response).unwrap_or_else(|_| json!({})))
        }
        METHOD_UNSUBSCRIBE_THREAD_VIEW => {
            let parsed: UnsubscribeThreadViewParams = match serde_json::from_value(params) {
                Ok(v) => v,
                Err(err) => {
                    return PeerRpcControlReply::err(400, "invalid_payload", err.to_string());
                }
            };
            let removed = {
                let mut guard = active_subs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(&parsed.subscription_id)
            };
            if let Some(sub) = removed {
                sub.task.abort();
                backend
                    .metrics
                    .active_view_subscriptions
                    .fetch_sub(1, Ordering::Relaxed);
                backend
                    .metrics
                    .total_view_unsubscribes
                    .fetch_add(1, Ordering::Relaxed);
                PeerRpcControlReply::ok(json!({
                    "unsubscribed": true,
                    "subscription_id": parsed.subscription_id,
                }))
            } else {
                PeerRpcControlReply::ok(json!({
                    "unsubscribed": false,
                    "subscription_id": parsed.subscription_id,
                }))
            }
        }
        METHOD_THREAD_TRANSCRIPT_SNAPSHOT => {
            let ack_sub_id = params
                .get("ack_subscription_id")
                .and_then(Value::as_u64);
            let reply = backend
                .call_core(
                    caller_host_id,
                    caller_fp,
                    conn_id,
                    METHOD_THREAD_TRANSCRIPT_SNAPSHOT,
                    params,
                )
                .await;
            if reply.ok
                && let Some(sub_id) = ack_sub_id
            {
                let guard = active_subs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(sub) = guard.get(&sub_id) {
                    let _ = sub.resync_tx.send(());
                }
            }
            reply
        }
        other => {
            backend
                .call_core(caller_host_id, caller_fp, conn_id, other, params)
                .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_thread_index_forwarder(
    subscription_id: u64,
    caller_host_id: String,
    caller_fp: String,
    conn_id: u64,
    host_id: String,
    initial_grant_id: String,
    initial_grant_version: i64,
    mut grant_expires_at_ms: Option<i64>,
    initial_visible_ids: Vec<String>,
    initial_visible_digest: String,
    subscription: EventSubscription<SequencedEvent>,
    out_tx: mpsc::Sender<PeerRpcFrame>,
    backend: Arc<PeerRpcBackend>,
    active_index_sub: Weak<Mutex<Option<(u64, JoinHandle<()>)>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut known_visible: HashSet<String> = initial_visible_ids.into_iter().collect();
        let mut known_visible_digest: String = initial_visible_digest;
        let mut dirty_candidates: BTreeSet<String> = BTreeSet::new();
        let mut pending_full_refresh = false;
        let mut pending_lagged = false;
        let mut flush_deadline: Option<tokio::time::Instant> = None;

        loop {
            if grant_expires_at_ms.is_some_and(|exp| unix_epoch_ms() >= exp) {
                let _ = out_tx
                    .send(PeerRpcFrame::Event {
                        event: PeerPushEvent::ThreadIndexClosed {
                            subscription_id,
                            host_id: host_id.clone(),
                            reason: "grant_expired".to_string(),
                        },
                    })
                    .await;
                break;
            }
            let expiry_deadline: Option<tokio::time::Instant> = grant_expires_at_ms.map(|exp_ms| {
                let remaining_ms = exp_ms.saturating_sub(unix_epoch_ms()).max(0) as u64;
                tokio::time::Instant::now() + Duration::from_millis(remaining_ms)
            });

            tokio::select! {
                biased;
                _ = async {
                    if let Some(deadline) = expiry_deadline {
                        tokio::time::sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    let _ = out_tx
                        .send(PeerRpcFrame::Event {
                            event: PeerPushEvent::ThreadIndexClosed {
                                subscription_id,
                                host_id: host_id.clone(),
                                reason: "grant_expired".to_string(),
                            },
                        })
                        .await;
                    break;
                }
                _ = async {
                    if let Some(deadline) = flush_deadline {
                        tokio::time::sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    flush_deadline = None;
                    let full_refresh = pending_full_refresh || pending_lagged;
                    pending_full_refresh = false;
                    pending_lagged = false;
                    let candidates: Vec<String> = std::mem::take(&mut dirty_candidates)
                        .into_iter()
                        .collect();
                    let any_candidate_was_known =
                        candidates.iter().any(|tid| known_visible.contains(tid));

                    let check_params = serde_json::to_value(ThreadIndexVisibilityCheckParams {
                        candidate_thread_ids: if full_refresh {
                            Vec::new()
                        } else {
                            candidates.clone()
                        },
                        full_refresh,
                        include_digest: full_refresh || any_candidate_was_known,
                    })
                    .unwrap_or_else(|_| json!({}));
                    let check_reply = backend
                        .call_core(
                            &caller_host_id,
                            &caller_fp,
                            conn_id,
                            METHOD_CHECK_THREAD_INDEX_VISIBILITY,
                            check_params,
                        )
                        .await;
                    let Some(result_val) = check_reply.result.filter(|_| check_reply.ok) else {
                        break;
                    };
                    let Ok(check) =
                        serde_json::from_value::<ThreadIndexVisibilityCheckResponse>(result_val)
                    else {
                        break;
                    };
                    if !check.authorized {
                        let _ = out_tx
                            .send(PeerRpcFrame::Event {
                                event: PeerPushEvent::ThreadIndexClosed {
                                    subscription_id,
                                    host_id: host_id.clone(),
                                    reason: "unauthorized".to_string(),
                                },
                            })
                            .await;
                        break;
                    }
                    // P1-01b: Bind `(grant_id, grant_version)` so even if `SubscriberFrame::Lagged`
                    // drops a `PeerGrantUpdated` event, the subscription still closes cleanly with
                    // `ThreadIndexClosed(reason = "grant_changed")` and forces re-subscription.
                    let grant_changed = check.grant_id.as_deref() != Some(initial_grant_id.as_str())
                        || check.grant_version != Some(initial_grant_version);
                    if grant_changed {
                        let _ = out_tx
                            .send(PeerRpcFrame::Event {
                                event: PeerPushEvent::ThreadIndexClosed {
                                    subscription_id,
                                    host_id: host_id.clone(),
                                    reason: "grant_changed".to_string(),
                                },
                            })
                            .await;
                        break;
                    }
                    grant_expires_at_ms = check.grant_expires_at_ms;

                    let should_emit = if full_refresh {
                        let next_visible: HashSet<String> =
                            check.visible_thread_ids.into_iter().collect();
                        let ids_changed = next_visible != known_visible;
                        let digest_changed = check
                            .visible_digest
                            .as_deref()
                            .is_some_and(|d| d != known_visible_digest);
                        // Preserve any visible candidate events collected in the same window as a
                        // `FullRefresh` so rapid in-place updates are never dropped (`P1-01`).
                        let candidate_visible = candidates
                            .iter()
                            .any(|tid| next_visible.contains(tid) || known_visible.contains(tid));
                        known_visible = next_visible;
                        if let Some(d) = check.visible_digest {
                            known_visible_digest = d;
                        }
                        ids_changed || digest_changed || candidate_visible
                    } else {
                        let now_visible: HashSet<String> =
                            check.visible_thread_ids.into_iter().collect();
                        let mut any_visible_impact = false;
                        for tid in &candidates {
                            if now_visible.contains(tid) {
                                known_visible.insert(tid.clone());
                                any_visible_impact = true;
                            } else if known_visible.remove(tid) {
                                any_visible_impact = true;
                            }
                        }
                        if let Some(d) = check.visible_digest {
                            known_visible_digest = d;
                        }
                        any_visible_impact
                    };

                    if should_emit {
                        let push = PeerRpcFrame::Event {
                            event: PeerPushEvent::ThreadIndexInvalidated {
                                subscription_id,
                                host_id: host_id.clone(),
                            },
                        };
                        if out_tx.send(push).await.is_err() {
                            break;
                        }
                    }
                }
                maybe_frame = subscription.recv_async() => {
                    let Some(frame) = maybe_frame else {
                        break;
                    };
                    match frame {
                        SubscriberFrame::Event(seq_ev) => {
                            match classify_thread_index_event(&caller_host_id, &seq_ev.event) {
                                ThreadIndexEventImpact::GrantChanged => {
                                    let _ = out_tx
                                        .send(PeerRpcFrame::Event {
                                            event: PeerPushEvent::ThreadIndexClosed {
                                                subscription_id,
                                                host_id: host_id.clone(),
                                                reason: "grant_changed".to_string(),
                                            },
                                        })
                                        .await;
                                    break;
                                }
                                ThreadIndexEventImpact::FullRefresh => {
                                    pending_full_refresh = true;
                                    flush_deadline.get_or_insert_with(|| {
                                        tokio::time::Instant::now() + THREAD_INDEX_COALESCE_WINDOW
                                    });
                                }
                                ThreadIndexEventImpact::Threads(ids) => {
                                    if !ids.is_empty() {
                                        dirty_candidates.extend(ids);
                                        flush_deadline.get_or_insert_with(|| {
                                            tokio::time::Instant::now()
                                                + THREAD_INDEX_COALESCE_WINDOW
                                        });
                                    }
                                }
                                ThreadIndexEventImpact::Ignore => {}
                            }
                        }
                        SubscriberFrame::Lagged { .. } => {
                            subscription.ack_resync();
                            pending_lagged = true;
                            flush_deadline.get_or_insert_with(|| {
                                tokio::time::Instant::now() + THREAD_INDEX_COALESCE_WINDOW
                            });
                        }
                    }
                }
            }
        }

        drop(subscription);
        if let Some(slot) = active_index_sub.upgrade() {
            let mut guard = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.as_ref().is_some_and(|(id, _)| *id == subscription_id) {
                *guard = None;
            }
        }
    })
}

async fn send_thread_view_updates(
    out_tx: &mpsc::Sender<PeerRpcFrame>,
    subscription_id: u64,
    host_id: &str,
    thread_id: &str,
    grant_expires_at_ms: Option<i64>,
    updates: Vec<RemoteThreadViewUpdate>,
) -> bool {
    for update in updates {
        if grant_expires_at_ms.is_some_and(|exp| unix_epoch_ms() >= exp) {
            return false;
        }
        let push = PeerRpcFrame::Event {
            event: PeerPushEvent::ThreadViewUpdate {
                subscription_id,
                host_id: host_id.to_string(),
                thread_id: thread_id.to_string(),
                update,
            },
        };
        if out_tx.send(push).await.is_err() {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn spawn_thread_view_forwarder(
    subscription_id: u64,
    caller_host_id: String,
    host_id: String,
    target_thread_id: String,
    target_shared_workspace_id: String,
    target_project_id: String,
    grant_expires_at_ms: Option<i64>,
    subscription: EventSubscription<SequencedEvent>,
    mut resync_rx: mpsc::UnboundedReceiver<()>,
    out_tx: mpsc::Sender<PeerRpcFrame>,
    active_subs: Weak<Mutex<HashMap<u64, ActiveRemoteViewSub>>>,
    metrics: Arc<PeerRpcServerMetrics>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let expiry_deadline: Option<tokio::time::Instant> = grant_expires_at_ms.map(|exp_ms| {
            let remaining_ms = exp_ms.saturating_sub(unix_epoch_ms()).max(0) as u64;
            tokio::time::Instant::now() + Duration::from_millis(remaining_ms)
        });
        let mut coalescer = RemoteDeltaCoalescer::default();

        loop {
            if grant_expires_at_ms.is_some_and(|exp| unix_epoch_ms() >= exp) {
                coalescer.clear();
                break;
            }
            let coalesce_deadline = coalescer.deadline();
            tokio::select! {
                biased;
                _ = async {
                    if let Some(deadline) = expiry_deadline {
                        tokio::time::sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    coalescer.clear();
                    break;
                }
                ack = resync_rx.recv() => {
                    match ack {
                        Some(()) => {
                            coalescer.clear();
                            subscription.ack_resync();
                        }
                        None => break,
                    }
                }
                _ = async {
                    if let Some(deadline) = coalesce_deadline {
                        tokio::time::sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    let ready = coalescer.flush_all();
                    if !send_thread_view_updates(
                        &out_tx,
                        subscription_id,
                        &host_id,
                        &target_thread_id,
                        grant_expires_at_ms,
                        ready,
                    )
                    .await
                    {
                        break;
                    }
                }
                maybe_frame = subscription.recv_async() => {
                    let Some(frame) = maybe_frame else {
                        break;
                    };
                    if grant_expires_at_ms.is_some_and(|exp| unix_epoch_ms() >= exp) {
                        coalescer.clear();
                        break;
                    }
                    match frame {
                        SubscriberFrame::Event(seq_ev) => {
                            match &seq_ev.event {
                                CoreEvent::PeerGrantRevoked { peer_id } if peer_id == &caller_host_id => {
                                    coalescer.clear();
                                    break;
                                }
                                CoreEvent::PeerGrantUpdated { grant }
                                    if grant.peer_id == caller_host_id =>
                                {
                                    coalescer.clear();
                                    break;
                                }
                                CoreEvent::PairedPeerRevocationUpdated {
                                    host_id: revoked_id,
                                    revoked: true,
                                    ..
                                }
                                | CoreEvent::PairedPeerRemoved {
                                    host_id: revoked_id,
                                    ..
                                } if revoked_id == &caller_host_id => {
                                    coalescer.clear();
                                    break;
                                }
                                CoreEvent::SharedWorkspaceUpdated { workspace, .. }
                                    if (workspace.shared_workspace_id == target_shared_workspace_id
                                        && !workspace.enabled)
                                        || (workspace.project_id == target_project_id
                                            && (!workspace.enabled
                                                || workspace.shared_workspace_id
                                                    != target_shared_workspace_id)) =>
                                {
                                    coalescer.clear();
                                    break;
                                }
                                CoreEvent::WorkspaceRemoved { project_id, .. }
                                    if project_id == &target_project_id =>
                                {
                                    coalescer.clear();
                                    break;
                                }
                                _ => {}
                            }
                            if let Some(update) = project_event_for_thread(&target_thread_id, seq_ev.event) {
                                let ready = coalescer.push_update(update, tokio::time::Instant::now());
                                if !send_thread_view_updates(
                                    &out_tx,
                                    subscription_id,
                                    &host_id,
                                    &target_thread_id,
                                    grant_expires_at_ms,
                                    ready,
                                )
                                .await
                                {
                                    break;
                                }
                            }
                        }
                        SubscriberFrame::Lagged { missed_from_seq } => {
                            if grant_expires_at_ms.is_some_and(|exp| unix_epoch_ms() >= exp) {
                                coalescer.clear();
                                break;
                            }
                            let flushed = coalescer.flush_all();
                            if !send_thread_view_updates(
                                &out_tx,
                                subscription_id,
                                &host_id,
                                &target_thread_id,
                                grant_expires_at_ms,
                                flushed,
                            )
                            .await
                            {
                                break;
                            }
                            let push = PeerRpcFrame::Event {
                                event: PeerPushEvent::ThreadViewLagged {
                                    subscription_id,
                                    host_id: host_id.clone(),
                                    thread_id: target_thread_id.clone(),
                                    missed_from_seq,
                                },
                            };
                            if out_tx.send(push).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        drop(subscription);
        let removed_self = active_subs.upgrade().is_some_and(|subs| {
            let mut guard = subs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&subscription_id).is_some()
        });
        if removed_self {
            metrics
                .active_view_subscriptions
                .fetch_sub(1, Ordering::Relaxed);
            metrics
                .total_view_unsubscribes
                .fetch_add(1, Ordering::Relaxed);
        }
    })
}

fn project_event_for_thread(
    target_thread_id: &str,
    event: CoreEvent,
) -> Option<RemoteThreadViewUpdate> {
    match event {
        CoreEvent::TranscriptItemAppended { thread_id, item } if thread_id == target_thread_id => {
            Some(RemoteThreadViewUpdate::TranscriptItemAppended {
                item: Box::new(item),
            })
        }
        CoreEvent::TranscriptItemUpserted { thread_id, item } if thread_id == target_thread_id => {
            Some(RemoteThreadViewUpdate::TranscriptItemUpserted {
                item: Box::new(item),
            })
        }
        CoreEvent::PromptSubmitted {
            thread, user_item, ..
        } if thread.id == target_thread_id => {
            Some(RemoteThreadViewUpdate::TranscriptItemAppended {
                item: Box::new(user_item),
            })
        }
        CoreEvent::TurnStopped {
            updated_thread,
            notice_item,
            ..
        } if updated_thread.id == target_thread_id => {
            Some(RemoteThreadViewUpdate::TranscriptItemAppended {
                item: Box::new(notice_item),
            })
        }
        CoreEvent::StreamTextDelta {
            thread_id,
            item_id,
            delta,
        } if thread_id == target_thread_id => {
            Some(RemoteThreadViewUpdate::StreamTextDelta { item_id, delta })
        }
        CoreEvent::ReasoningDelta {
            thread_id,
            item_id,
            delta,
            is_summary,
        } if thread_id == target_thread_id => Some(RemoteThreadViewUpdate::ReasoningDelta {
            item_id,
            delta,
            is_summary,
        }),
        CoreEvent::ToolOutputDelta {
            thread_id,
            item_id,
            delta,
        } if thread_id == target_thread_id => {
            Some(RemoteThreadViewUpdate::ToolOutputDelta { item_id, delta })
        }
        CoreEvent::ThreadStateUpdated {
            thread_id,
            state,
            turn_metrics,
        } if thread_id == target_thread_id => Some(RemoteThreadViewUpdate::ThreadStateUpdated {
            state,
            turn_metrics,
        }),
        CoreEvent::ThreadTitleUpdated { thread_id, title } if thread_id == target_thread_id => {
            Some(RemoteThreadViewUpdate::ThreadTitleUpdated { title })
        }
        CoreEvent::TurnMetricsUpdated {
            thread_id,
            turn_metrics,
        } if thread_id == target_thread_id => {
            Some(RemoteThreadViewUpdate::TurnMetricsUpdated { turn_metrics })
        }
        CoreEvent::InteractionRequested {
            updated_thread,
            item,
        } if updated_thread.id == target_thread_id => {
            Some(RemoteThreadViewUpdate::InteractionRequested {
                item: Box::new(item),
                state: updated_thread.state,
                pending_interactions: updated_thread.pending_interactions,
            })
        }
        CoreEvent::InteractionResolved {
            updated_thread,
            interaction_id,
            resolution,
        } if updated_thread.id == target_thread_id => {
            Some(RemoteThreadViewUpdate::InteractionResolved {
                interaction_id,
                resolution,
                state: updated_thread.state,
                pending_interactions: updated_thread.pending_interactions,
            })
        }
        _ => None,
    }
}

/// TCP mTLS Peer RPC listener bound strictly through [`bind_peer_tcp_listener`].
pub struct PeerRpcServer {
    local_addr: SocketAddr,
    metrics: Arc<PeerRpcServerMetrics>,
    shutdown_tx: Option<watch::Sender<bool>>,
    accept_task: Option<JoinHandle<()>>,
}

impl PeerRpcServer {
    pub async fn bind(
        addr: SocketAddr,
        allow_loopback_for_test: bool,
        acceptor: PeerMtlsAcceptor,
        backend: Arc<PeerRpcBackend>,
    ) -> Result<Self, PeerError> {
        let listener = bind_peer_tcp_listener(addr, allow_loopback_for_test).await?;
        let local_addr = listener.local_addr()?;
        let metrics = Arc::clone(backend.metrics());
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((tcp, _)) = accepted else {
                            break;
                        };
                        let acceptor_c = acceptor.clone();
                        let backend_c = Arc::clone(&backend);
                        let mut conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            tokio::select! {
                                _ = conn_shutdown.changed() => {}
                                _ = accept_and_serve_stream(&acceptor_c, tcp, backend_c) => {}
                            }
                        });
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            metrics,
            shutdown_tx: Some(shutdown_tx),
            accept_task: Some(accept_task),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn metrics(&self) -> &Arc<PeerRpcServerMetrics> {
        &self.metrics
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.accept_task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for PeerRpcServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
    }
}

/// Multiplexed full-duplex Peer RPC client over any authenticated mTLS stream (`M6-04`/`M6-05`).
#[derive(Clone)]
pub struct PeerRpcClient {
    remote_host_id: String,
    out_tx: mpsc::Sender<PeerRpcFrame>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<PeerRpcFrame>>>>,
    next_request_id: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    push_rx: Arc<tokio::sync::Mutex<mpsc::Receiver<PeerPushEvent>>>,
}

impl PeerRpcClient {
    /// Connects over any generic async byte stream `S` (TCP, `tokio::io::duplex`, or M7 Relay WSS)
    /// performing TLS 1.3 mTLS pinned to `expected_host_id`.
    pub async fn connect_over_stream<S>(
        connector: &PeerMtlsConnector,
        expected_host_id: &str,
        raw_stream: S,
    ) -> Result<Self, PeerError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let authed = connector.connect(expected_host_id, raw_stream).await?;
        Ok(Self::from_mtls_stream(authed))
    }

    /// Connects over TCP to `endpoint` (e.g. `"100.64.1.10:41234"` or loopback in tests)
    /// and completes pinned TLS 1.3 mTLS authentication.
    pub async fn connect_tcp(
        connector: &PeerMtlsConnector,
        expected_host_id: &str,
        endpoint: &str,
    ) -> Result<Self, PeerError> {
        let tcp = TcpStream::connect(endpoint)
            .await
            .map_err(|err| PeerError::Io(format!("connect to peer '{endpoint}' failed: {err}")))?;
        Self::connect_over_stream(connector, expected_host_id, tcp).await
    }

    /// Wraps an already-authenticated mTLS client stream into a multiplexed [`PeerRpcClient`].
    pub fn from_mtls_stream<S>(stream: AuthenticatedClientStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let remote_host_id = stream.peer().host_id.clone();
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (out_tx, mut out_rx) = mpsc::channel::<PeerRpcFrame>(STREAM_WRITE_QUEUE_CAPACITY);
        let (push_tx, push_rx) = mpsc::channel::<PeerPushEvent>(CLIENT_PUSH_QUEUE_CAPACITY);
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<PeerRpcFrame>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));

        let closed_w = Arc::clone(&closed);
        tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                if write_rpc_frame(&mut writer, &frame).await.is_err() {
                    break;
                }
            }
            closed_w.store(true, Ordering::Release);
            let _ = writer.shutdown().await;
        });

        let pending_r = Arc::clone(&pending);
        let closed_r = Arc::clone(&closed);
        tokio::spawn(async move {
            while let Ok(Some(frame)) = read_rpc_frame(&mut reader).await {
                match frame {
                    PeerRpcFrame::Response { id, .. } => {
                        let waiter = {
                            let mut guard = pending_r
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.remove(&id)
                        };
                        if let Some(tx) = waiter {
                            let _ = tx.send(frame);
                        }
                    }
                    PeerRpcFrame::Event { event } => {
                        if push_tx.send(event).await.is_err() {
                            break;
                        }
                    }
                    PeerRpcFrame::Request { .. } => {}
                }
            }
            closed_r.store(true, Ordering::Release);
            let mut guard = pending_r
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clear();
        });

        Self {
            remote_host_id,
            out_tx,
            pending,
            next_request_id: Arc::new(AtomicU64::new(1)),
            closed,
            push_rx: Arc::new(tokio::sync::Mutex::new(push_rx)),
        }
    }

    pub fn remote_host_id(&self) -> &str {
        &self.remote_host_id
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.out_tx.is_closed()
    }

    /// Receives the next server-pushed [`PeerPushEvent`] (`ThreadViewUpdate`, `ThreadViewLagged`,
    /// or `WatchTerminal`), or `None` when the underlying mTLS stream closes.
    pub async fn recv_push_event(&self) -> Option<PeerPushEvent> {
        let mut rx = self.push_rx.lock().await;
        rx.recv().await
    }

    /// Sends a raw JSON Peer RPC request and returns the raw JSON result value (or structured error).
    pub async fn call_raw(&self, method: &str, params: Value) -> Result<Value, PeerRpcError> {
        if self.is_closed() {
            return Err(PeerRpcError::transport(format!(
                "connection to peer '{}' is closed",
                self.remote_host_id
            )));
        }
        let id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(id, tx);
        }

        let frame = PeerRpcFrame::Request {
            id,
            method: method.to_string(),
            params,
        };
        if self.out_tx.send(frame).await.is_err() {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&id);
            return Err(PeerRpcError::transport(format!(
                "failed to send RPC '{method}' to peer '{}'",
                self.remote_host_id
            )));
        }

        let reply = match tokio::time::timeout(DEFAULT_RPC_CALL_TIMEOUT, rx).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(_)) => {
                return Err(PeerRpcError::transport(format!(
                    "peer '{}' disconnected before replying to '{method}'",
                    self.remote_host_id
                )));
            }
            Err(_) => {
                let mut guard = self
                    .pending
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(&id);
                return Err(PeerRpcError::new(
                    504,
                    "rpc_timeout",
                    format!("peer RPC '{method}' timed out"),
                ));
            }
        };

        match reply {
            PeerRpcFrame::Response {
                ok: true, result, ..
            } => Ok(result.unwrap_or_else(|| json!({}))),
            PeerRpcFrame::Response {
                ok: false,
                status_code,
                error_code,
                error_message,
                ..
            } => Err(PeerRpcError::new(
                status_code,
                error_code.unwrap_or_else(|| "rpc_error".into()),
                error_message.unwrap_or_else(|| format!("remote RPC '{method}' failed")),
            )),
            _ => Err(PeerRpcError::new(
                500,
                "protocol_error",
                "unexpected non-response frame for RPC call",
            )),
        }
    }

    async fn call_typed<P, R>(&self, method: &str, params: &P) -> Result<R, PeerRpcError>
    where
        P: Serialize,
        R: DeserializeOwned,
    {
        let raw_params = serde_json::to_value(params).map_err(|err| {
            PeerRpcError::new(400, "invalid_payload", format!("encode params: {err}"))
        })?;
        let val = self.call_raw(method, raw_params).await?;
        serde_json::from_value(val).map_err(|err| {
            PeerRpcError::new(500, "decode_error", format!("decode '{method}' reply: {err}"))
        })
    }

    pub async fn list_shared_workspaces(&self) -> Result<ListSharedWorkspacesResponse, PeerRpcError> {
        self.call_typed(METHOD_LIST_SHARED_WORKSPACES, &json!({})).await
    }

    pub async fn get_capabilities(
        &self,
        params: &RemoteGetCapabilitiesParams,
    ) -> Result<RemoteCapabilitiesResponse, PeerRpcError> {
        self.call_typed(METHOD_GET_CAPABILITIES, params).await
    }

    pub async fn create_thread(
        &self,
        params: &RemoteCreateThreadParams,
    ) -> Result<RemoteCreateThreadResponse, PeerRpcError> {
        self.call_typed(METHOD_CREATE_THREAD, params).await
    }

    pub async fn update_thread_config(
        &self,
        params: &RemoteUpdateThreadConfigParams,
    ) -> Result<RemoteUpdateThreadConfigResponse, PeerRpcError> {
        self.call_typed(METHOD_UPDATE_THREAD_CONFIG, params).await
    }

    pub async fn list_threads(
        &self,
        params: &ListRemoteThreadsParams,
    ) -> Result<ListRemoteThreadsResponse, PeerRpcError> {
        self.call_typed(METHOD_LIST_THREADS, params).await
    }

    pub async fn read_thread(
        &self,
        params: &ReadRemoteThreadParams,
    ) -> Result<Value, PeerRpcError> {
        let raw = serde_json::to_value(params)
            .map_err(|err| PeerRpcError::new(400, "invalid_payload", err.to_string()))?;
        self.call_raw(METHOD_READ_THREAD, raw).await
    }

    pub async fn delegate_start(
        &self,
        params: &RemoteDelegateStartParams,
    ) -> Result<RemoteDelegateStartResponse, PeerRpcError> {
        self.call_typed(METHOD_DELEGATE_START, params).await
    }

    pub async fn delegate_reconcile(
        &self,
        params: &RemoteDelegateReconcileParams,
    ) -> Result<RemoteDelegateReconcileResponse, PeerRpcError> {
        self.call_typed(METHOD_DELEGATE_RECONCILE, params).await
    }

    pub async fn delegate_status(
        &self,
        params: &RemoteDelegateStatusParams,
    ) -> Result<Value, PeerRpcError> {
        let raw = serde_json::to_value(params)
            .map_err(|err| PeerRpcError::new(400, "invalid_payload", err.to_string()))?;
        self.call_raw(METHOD_DELEGATE_STATUS, raw).await
    }

    pub async fn thread_send(&self, params: &RemoteThreadSendParams) -> Result<Value, PeerRpcError> {
        let raw = serde_json::to_value(params)
            .map_err(|err| PeerRpcError::new(400, "invalid_payload", err.to_string()))?;
        self.call_raw(METHOD_THREAD_SEND, raw).await
    }

    pub async fn thread_cancel(
        &self,
        params: &RemoteThreadCancelParams,
    ) -> Result<Value, PeerRpcError> {
        let raw = serde_json::to_value(params)
            .map_err(|err| PeerRpcError::new(400, "invalid_payload", err.to_string()))?;
        self.call_raw(METHOD_THREAD_CANCEL, raw).await
    }

    pub async fn watch_register(
        &self,
        params: &RemoteWatchRegisterParams,
    ) -> Result<RemoteWatchRegisterResponse, PeerRpcError> {
        self.call_typed(METHOD_WATCH_REGISTER, params).await
    }

    pub async fn watch_terminal_callback(
        &self,
        params: &WatchTerminalCallbackParams,
    ) -> Result<Value, PeerRpcError> {
        let raw = serde_json::to_value(params)
            .map_err(|err| PeerRpcError::new(400, "invalid_payload", err.to_string()))?;
        self.call_raw(METHOD_WATCH_TERMINAL_CALLBACK, raw).await
    }

    pub async fn subscribe_thread_view(
        &self,
        params: &SubscribeThreadViewParams,
    ) -> Result<SubscribeThreadViewResponse, PeerRpcError> {
        self.call_typed(METHOD_SUBSCRIBE_THREAD_VIEW, params).await
    }

    pub async fn unsubscribe_thread_view(
        &self,
        subscription_id: u64,
    ) -> Result<Value, PeerRpcError> {
        let raw = serde_json::to_value(UnsubscribeThreadViewParams { subscription_id })
            .map_err(|err| PeerRpcError::new(400, "invalid_payload", err.to_string()))?;
        self.call_raw(METHOD_UNSUBSCRIBE_THREAD_VIEW, raw).await
    }

    pub async fn thread_transcript_snapshot(
        &self,
        params: &ThreadTranscriptSnapshotParams,
    ) -> Result<TranscriptPage, PeerRpcError> {
        self.call_typed(METHOD_THREAD_TRANSCRIPT_SNAPSHOT, params).await
    }

    /// Manual desktop UI-only RPC to resolve a pending approval or question on the remote peer (`V3-06`).
    pub async fn resolve_interaction(
        &self,
        params: &RemoteResolveInteractionParams,
    ) -> Result<RemoteResolveInteractionResponse, PeerRpcError> {
        self.call_typed(METHOD_RESOLVE_INTERACTION, params).await
    }

    /// Read-only scoped workspace directory listing RPC (`WO-119C-2`).
    pub async fn list_dir(
        &self,
        params: &RemoteListDirParams,
    ) -> Result<RemoteListDirResponse, PeerRpcError> {
        self.call_typed(METHOD_LIST_DIR, params).await
    }

    /// Read-only bounded workspace file preview RPC (`WO-119C-2`).
    pub async fn read_file(
        &self,
        params: &RemoteReadFileParams,
    ) -> Result<RemoteReadFileResponse, PeerRpcError> {
        self.call_typed(METHOD_READ_FILE, params).await
    }

    /// Read-only confirmed thread change summary & diff preview RPC (`WO-119C-2`).
    pub async fn list_changes(
        &self,
        params: &RemoteListChangesParams,
    ) -> Result<RemoteListChangesResponse, PeerRpcError> {
        self.call_typed(METHOD_LIST_CHANGES, params).await
    }

    /// Authorized v2 thread index query (`main` / `children` / `attention` / `all`, `WO-142A`).
    pub async fn list_thread_index(
        &self,
        params: &ListThreadIndexParams,
    ) -> Result<ListThreadIndexResponse, PeerRpcError> {
        self.call_typed(METHOD_LIST_THREAD_INDEX, params).await
    }

    /// Authorized contiguous ancestor path lookup for notification deep links (`WO-142A`).
    pub async fn get_thread_path(
        &self,
        params: &GetThreadPathParams,
    ) -> Result<GetThreadPathResponse, PeerRpcError> {
        self.call_typed(METHOD_GET_THREAD_PATH, params).await
    }

    /// Subscribes to connection-scoped thread index invalidation hints (`WO-142A`).
    pub async fn subscribe_thread_index(
        &self,
    ) -> Result<SubscribeThreadIndexResponse, PeerRpcError> {
        self.call_typed(METHOD_SUBSCRIBE_THREAD_INDEX, &SubscribeThreadIndexParams {})
            .await
    }

    /// Unsubscribes an active thread index invalidation subscription (`WO-142A`).
    pub async fn unsubscribe_thread_index(
        &self,
        subscription_id: u64,
    ) -> Result<Value, PeerRpcError> {
        let raw = serde_json::to_value(UnsubscribeThreadIndexParams { subscription_id })
            .map_err(|err| PeerRpcError::new(400, "invalid_payload", err.to_string()))?;
        self.call_raw(METHOD_UNSUBSCRIBE_THREAD_INDEX, raw).await
    }

    /// Offset-addressed chunked binary file read RPC (<= 192 KiB/chunk, <= 16 MiB total, `WO-142A`).
    pub async fn read_file_bytes(
        &self,
        params: &RemoteReadFileBytesParams,
    ) -> Result<RemoteReadFileBytesResponse, PeerRpcError> {
        self.call_typed(METHOD_READ_FILE_BYTES, params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wo_142a_p1_r3_02_final_auth_runs_after_all_blocking_io_and_blocks_revoked_release() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "p4d-service-p1-r3-02-{}-{nanos}",
            std::process::id()
        ));
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let secret = b"TOP-SECRET-ORIGINAL-BYTES";
        std::fs::write(ws.join("secret.bin"), secret).unwrap();
        let root_id = compute_workspace_root_identity(&ws).expect("compute root id");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, rx) = flume::bounded(8);
            let control = ControlClient::new(tx);
            let backend = Arc::new(PeerRpcBackend::new(
                "wb-host-1",
                control,
                EventSubscriptionRegistry::new(),
            ));

            let allow_verify = Arc::new(AtomicBool::new(false));
            let move_ws_during_verify = Arc::new(AtomicBool::new(false));
            let call_order = Arc::new(Mutex::new(Vec::<String>::new()));

            let ws_for_mock = ws.clone();
            let ws_moved_for_mock = base.join("ws-moved-after-io");
            let root_id_for_mock = root_id.clone();
            let allow_verify_mock = Arc::clone(&allow_verify);
            let move_ws_mock = Arc::clone(&move_ws_during_verify);
            let call_order_mock = Arc::clone(&call_order);

            let mock_core = tokio::spawn(async move {
                while let Ok(env) = rx.recv_async().await {
                    let ControlRequest::PeerRpcCall { method, .. } = &env.request else {
                        let _ = env.respond(Ok(ControlResponse::PeerRpcResult(
                            PeerRpcControlReply::err(400, "unexpected", "unexpected request"),
                        )));
                        continue;
                    };
                    call_order_mock.lock().unwrap().push(method.clone());
                    let reply = match method.as_str() {
                        METHOD_AUTHORIZE_FILE_BYTES => PeerRpcControlReply::ok(
                            serde_json::to_value(AuthorizedFileBytesScope {
                                host_id: "wb-host-1".into(),
                                shared_workspace_id: "sws-1".into(),
                                local_root: ws_for_mock.to_string_lossy().to_string(),
                                root_identity: root_id_for_mock.clone(),
                                grant_id: "pgr-1".into(),
                                grant_version: 1,
                                grant_expires_at_ms: None,
                            })
                            .unwrap(),
                        ),
                        METHOD_VERIFY_FILE_BYTES_GRANT => {
                            if move_ws_mock.load(Ordering::SeqCst) {
                                // Move the directory AFTER blocking I/O finished and DURING the
                                // final CoreWorker auth check: because zero blocking disk I/O runs
                                // after final auth, this proves no post-auth disk check exists.
                                let _ = std::fs::rename(&ws_for_mock, &ws_moved_for_mock);
                            }
                            PeerRpcControlReply::ok(
                                serde_json::to_value(VerifyFileBytesGrantResponse {
                                    authorized: allow_verify_mock.load(Ordering::SeqCst),
                                })
                                .unwrap(),
                            )
                        }
                        other => PeerRpcControlReply::err(404, "unknown", other.to_string()),
                    };
                    let _ = env.respond(Ok(ControlResponse::PeerRpcResult(reply)));
                }
            });

            let (out_tx, _out_rx) = mpsc::channel(8);
            let active_subs = Arc::new(Mutex::new(HashMap::new()));
            let active_index_sub = Arc::new(Mutex::new(None));
            let conn_inflight = Arc::new(AtomicBool::new(false));
            let next_sub_id = Arc::new(AtomicU64::new(1));
            let req_params = serde_json::to_value(RemoteReadFileBytesParams {
                shared_workspace_id: "sws-1".into(),
                relative_path: "secret.bin".into(),
                offset: 0,
                length: Some(64),
                expected_revision: None,
            })
            .unwrap();

            // 1. Revoked after blocking I/O completes and before release -> 403, zero leaked bytes.
            let denied = dispatch_server_request(
                &backend,
                "wb-peer-1",
                "a".repeat(64).as_str(),
                1,
                METHOD_READ_FILE_BYTES,
                req_params.clone(),
                &out_tx,
                &active_subs,
                &active_index_sub,
                &conn_inflight,
                &next_sub_id,
            )
            .await;
            assert!(!denied.ok);
            assert_eq!(denied.status_code, 403);
            assert_eq!(denied.error_code.as_deref(), Some("permission_denied"));
            assert!(
                denied.result.is_none(),
                "revoked read_file_bytes must never leak file bytes"
            );
            assert_eq!(
                *call_order.lock().unwrap(),
                vec![
                    METHOD_AUTHORIZE_FILE_BYTES.to_string(),
                    METHOD_VERIFY_FILE_BYTES_GRANT.to_string()
                ]
            );

            // 2. Final auth approved -> immediately returns encoded bytes with ZERO post-auth disk I/O.
            call_order.lock().unwrap().clear();
            allow_verify.store(true, Ordering::SeqCst);
            move_ws_during_verify.store(true, Ordering::SeqCst);
            let allowed = dispatch_server_request(
                &backend,
                "wb-peer-1",
                "a".repeat(64).as_str(),
                1,
                METHOD_READ_FILE_BYTES,
                req_params,
                &out_tx,
                &active_subs,
                &active_index_sub,
                &conn_inflight,
                &next_sub_id,
            )
            .await;
            assert!(
                allowed.ok,
                "approved read after all blocking I/O must return immediately with zero post-auth disk I/O: {allowed:?}"
            );
            let resp: RemoteReadFileBytesResponse =
                serde_json::from_value(allowed.result.expect("result")).unwrap();
            assert_eq!(STANDARD.decode(&resp.data_base64).unwrap(), secret);
            assert_eq!(
                *call_order.lock().unwrap(),
                vec![
                    METHOD_AUTHORIZE_FILE_BYTES.to_string(),
                    METHOD_VERIFY_FILE_BYTES_GRANT.to_string()
                ]
            );

            drop(backend);
            let _ = mock_core.await;
        });

        let _ = std::fs::remove_dir_all(&base);
    }
}
