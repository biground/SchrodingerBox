use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rustls::ServerConfig;

use crate::auth::normalize_relay_host;
use crate::error::RelayError;
use crate::link::validate_relay_token;

/// TLS termination mode for [`RelayConfig`].
#[derive(Clone)]
pub enum RelayTlsMode {
    /// Production WSS mode using `rustls` over TCP (standard port 443).
    Rustls(Arc<ServerConfig>),
    /// Plaintext WS mode strictly for local automated testing (`--allow-plaintext-ws-for-test`).
    PlaintextForTest,
}

impl std::fmt::Debug for RelayTlsMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rustls(_) => f.write_str("RelayTlsMode::Rustls(..)"),
            Self::PlaintextForTest => f.write_str("RelayTlsMode::PlaintextForTest"),
        }
    }
}

/// Complete runtime configuration for [`crate::server::RelayServer`].
#[derive(Clone)]
pub struct RelayConfig {
    pub listen_addr: SocketAddr,
    pub relay_host: String,
    pub tls: RelayTlsMode,
    /// Optional pre-shared access token required on `/register` (and on `/dial` when
    /// `require_dial_auth` is enabled or whenever a client supplies a token header).
    pub auth_token: Option<String>,
    /// When `true` alongside `auth_token`, `/dial` also strictly requires the access token.
    /// Defaults to `false` so mobile `p4dpair2:` QR pairing can dial an already-registered host slot
    /// while inner pinned mTLS still authenticates the peer end-to-end.
    pub require_dial_auth: bool,
    pub max_global_conns: usize,
    pub max_tunnels_per_slot: usize,
    pub max_frame_bytes: usize,
    pub backpressure_queue_depth: usize,
    pub rate_limit_bytes_per_sec: u64,
    pub rate_limit_burst_bytes: u64,
    pub idle_timeout: Duration,
    pub register_timeout: Duration,
    pub tunnel_attach_timeout: Duration,
    pub heartbeat_interval: Duration,
    pub ready_file: Option<PathBuf>,
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig")
            .field("listen_addr", &self.listen_addr)
            .field("relay_host", &self.relay_host)
            .field("tls", &self.tls)
            .field("auth_token", &self.auth_token.as_ref().map(|_| "<redacted>"))
            .field("require_dial_auth", &self.require_dial_auth)
            .field("max_global_conns", &self.max_global_conns)
            .field("max_tunnels_per_slot", &self.max_tunnels_per_slot)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .field("backpressure_queue_depth", &self.backpressure_queue_depth)
            .field("rate_limit_bytes_per_sec", &self.rate_limit_bytes_per_sec)
            .field("rate_limit_burst_bytes", &self.rate_limit_burst_bytes)
            .field("idle_timeout", &self.idle_timeout)
            .field("register_timeout", &self.register_timeout)
            .field("tunnel_attach_timeout", &self.tunnel_attach_timeout)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("ready_file", &self.ready_file)
            .finish()
    }
}

impl RelayConfig {
    pub const DEFAULT_MAX_GLOBAL_CONNS: usize = 1024;
    pub const DEFAULT_MAX_TUNNELS_PER_SLOT: usize = 32;
    pub const DEFAULT_MAX_FRAME_BYTES: usize = 256 * 1024;
    pub const DEFAULT_BACKPRESSURE_QUEUE_DEPTH: usize = 16;
    pub const DEFAULT_RATE_LIMIT_BYTES_PER_SEC: u64 = 10 * 1024 * 1024;
    pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 120;
    pub const DEFAULT_REGISTER_TIMEOUT_SECS: u64 = 10;
    pub const DEFAULT_TUNNEL_ATTACH_TIMEOUT_SECS: u64 = 10;
    pub const DEFAULT_HEARTBEAT_INTERVAL_SECS: u64 = 25;

    pub fn new(listen_addr: SocketAddr, relay_host: impl Into<String>, tls: RelayTlsMode) -> Self {
        let rate = Self::DEFAULT_RATE_LIMIT_BYTES_PER_SEC;
        Self {
            listen_addr,
            relay_host: relay_host.into(),
            tls,
            auth_token: None,
            require_dial_auth: false,
            max_global_conns: Self::DEFAULT_MAX_GLOBAL_CONNS,
            max_tunnels_per_slot: Self::DEFAULT_MAX_TUNNELS_PER_SLOT,
            max_frame_bytes: Self::DEFAULT_MAX_FRAME_BYTES,
            backpressure_queue_depth: Self::DEFAULT_BACKPRESSURE_QUEUE_DEPTH,
            rate_limit_bytes_per_sec: rate,
            rate_limit_burst_bytes: default_burst_bytes(rate, Self::DEFAULT_MAX_FRAME_BYTES),
            idle_timeout: Duration::from_secs(Self::DEFAULT_IDLE_TIMEOUT_SECS),
            register_timeout: Duration::from_secs(Self::DEFAULT_REGISTER_TIMEOUT_SECS),
            tunnel_attach_timeout: Duration::from_secs(Self::DEFAULT_TUNNEL_ATTACH_TIMEOUT_SECS),
            heartbeat_interval: Duration::from_secs(Self::DEFAULT_HEARTBEAT_INTERVAL_SECS),
            ready_file: None,
        }
    }

    pub fn validate(&mut self) -> Result<(), RelayError> {
        self.relay_host = normalize_relay_host(&self.relay_host)?;
        if let Some(ref raw_token) = self.auth_token {
            let valid = validate_relay_token(raw_token)
                .map_err(|err| RelayError::Config(format!("invalid auth_token: {err}")))?;
            self.auth_token = Some(valid);
        }
        if self.max_global_conns == 0 {
            return Err(RelayError::Config("max_global_conns must be >= 1".into()));
        }
        if self.max_tunnels_per_slot == 0 {
            return Err(RelayError::Config("max_tunnels_per_slot must be >= 1".into()));
        }
        if self.max_frame_bytes < 1024 {
            return Err(RelayError::Config("max_frame_bytes must be >= 1024".into()));
        }
        if self.backpressure_queue_depth == 0 {
            return Err(RelayError::Config(
                "backpressure_queue_depth must be >= 1".into(),
            ));
        }
        if self.idle_timeout.is_zero() {
            return Err(RelayError::Config("idle_timeout must be > 0".into()));
        }
        if self.register_timeout.is_zero() {
            return Err(RelayError::Config("register_timeout must be > 0".into()));
        }
        if self.tunnel_attach_timeout.is_zero() {
            return Err(RelayError::Config("tunnel_attach_timeout must be > 0".into()));
        }
        if self.heartbeat_interval.is_zero() {
            return Err(RelayError::Config("heartbeat_interval must be > 0".into()));
        }
        if self.rate_limit_bytes_per_sec > 0 && self.rate_limit_burst_bytes == 0 {
            self.rate_limit_burst_bytes =
                default_burst_bytes(self.rate_limit_bytes_per_sec, self.max_frame_bytes);
        }
        Ok(())
    }
}

pub fn default_burst_bytes(rate_bytes_per_sec: u64, max_frame_bytes: usize) -> u64 {
    if rate_bytes_per_sec == 0 {
        return 0;
    }
    (rate_bytes_per_sec / 2).max(max_frame_bytes.min(64 * 1024) as u64)
}
