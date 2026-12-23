//! SSRF-hardened webhook URL validator, Standard Webhooks HMAC-SHA256 signer/verifier,
//! and pure-tokio + `tokio-rustls` HTTP/1.1 POST client (no automatic redirect following).

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use ring::hmac;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use super::constant_time_eq;

/// Maximum webhook HTTP response body size read into memory (256 KiB).
const MAX_WEBHOOK_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum HTTP header block size accepted from a webhook endpoint (32 KiB).
const MAX_WEBHOOK_HEADER_BYTES: usize = 32 * 1024;

/// Parsed webhook target URL components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWebhookUrl {
    pub is_https: bool,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

impl ParsedWebhookUrl {
    /// Formats the HTTP/1.1 `Host` header value.
    pub fn host_header(&self) -> String {
        let is_default_port = (self.is_https && self.port == 443) || (!self.is_https && self.port == 80);
        let formatted_host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if is_default_port {
            formatted_host
        } else {
            format!("{formatted_host}:{}", self.port)
        }
    }
}

/// Returns `true` when `ip` is a loopback, private, link-local, unspecified, CGNAT, multicast,
/// broadcast, or reserved address that MUST be blocked by webhook SSRF protection.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

fn is_forbidden_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_loopback() // 127.0.0.0/8
        || v4.is_private() // 10/8, 172.16/12, 192.168/16
        || v4.is_link_local() // 169.254.0.0/16
        || v4.is_unspecified() // 0.0.0.0
        || a == 0 // 0.0.0.0/8 ("this host on this network")
        || (a == 100 && (64..=127).contains(&b)) // 100.64.0.0/10 (CGNAT / Tailscale)
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 (IETF Protocol Assignments)
        || (a == 192 && b == 0 && c == 2) // 192.0.2.0/24 (TEST-NET-1)
        || (a == 192 && b == 88 && c == 99) // 192.88.99.0/24 (6to4 Relay Anycast)
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 (Benchmarking)
        || (a == 198 && b == 51 && c == 100) // 198.51.100.0/24 (TEST-NET-2)
        || (a == 203 && b == 0 && c == 113) // 203.0.113.0/24 (TEST-NET-3)
        || v4.is_broadcast() // 255.255.255.255
        || v4.is_multicast() // 224.0.0.0/4
        || a >= 240 // 240.0.0.0/4 reserved
}

fn is_forbidden_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped_v4) = v6.to_ipv4_mapped() {
        return is_forbidden_ipv4(mapped_v4);
    }
    let segs = v6.segments();
    let seg0 = segs[0];
    let is_unique_local = (seg0 & 0xfe00) == 0xfc00; // fc00::/7
    let is_link_local = (seg0 & 0xffc0) == 0xfe80; // fe80::/10
    let is_site_local = (seg0 & 0xffc0) == 0xfec0; // fec0::/10 (deprecated site-local)
    let is_ipv4_compatible = segs[0..6] == [0, 0, 0, 0, 0, 0]; // ::a.b.c.d (includes :: and ::1)
    let is_nat64 = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0, 0, 0, 0]; // 64:ff9b::/96
    let is_6to4 = seg0 == 0x2002; // 2002::/16
    let is_teredo = seg0 == 0x2001 && segs[1] == 0x0000; // 2001::/32
    let is_documentation = seg0 == 0x2001 && segs[1] == 0x0db8; // 2001:db8::/32
    v6.is_loopback() // ::1
        || v6.is_unspecified() // ::
        || is_unique_local
        || is_link_local
        || is_site_local
        || is_ipv4_compatible
        || is_nat64
        || is_6to4
        || is_teredo
        || is_documentation
        || v6.is_multicast() // ff00::/8
}

/// Parses and validates a production webhook callback URL with strict SSRF protection.
///
/// Production rules:
/// - Scheme MUST be `https://` (`http://` and all other schemes are rejected).
/// - Userinfo (`user:pass@host`) and control characters are rejected.
/// - Hostnames `localhost`, `*.localhost`, `*.local` are rejected.
/// - Literal IPs in loopback, private, link-local, unspecified, CGNAT, multicast, or reserved
///   ranges are rejected immediately.
pub fn validate_webhook_url(raw_url: &str) -> Result<ParsedWebhookUrl, String> {
    parse_webhook_url_inner(raw_url, false)
}

/// Parses a webhook URL permitting `http://` and loopback addresses ONLY for test helpers.
pub fn parse_webhook_url_for_loopback_test(raw_url: &str) -> Result<ParsedWebhookUrl, String> {
    parse_webhook_url_inner(raw_url, true)
}

fn parse_webhook_url_inner(
    raw_url: &str,
    allow_insecure_loopback_for_test: bool,
) -> Result<ParsedWebhookUrl, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("callbackUrl must not be empty".into());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("callbackUrl contains illegal control characters".into());
    }

    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        if !allow_insecure_loopback_for_test {
            return Err("callbackUrl must use https:// scheme".into());
        }
        (false, r)
    } else {
        return Err("callbackUrl must use https:// scheme".into());
    };

    // Strip fragment if present.
    let without_fragment = rest.split('#').next().unwrap_or(rest);
    let (authority, path_and_query) = match without_fragment.find(['/', '?']) {
        Some(idx) => {
            let (auth, tail) = without_fragment.split_at(idx);
            let pq = if tail.starts_with('?') {
                format!("/{tail}")
            } else {
                tail.to_string()
            };
            (auth, pq)
        }
        None => (without_fragment, "/".to_string()),
    };

    if authority.is_empty() {
        return Err("callbackUrl is missing host".into());
    }
    if authority.contains('@') {
        return Err("callbackUrl must not contain userinfo".into());
    }

    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some(end_bracket) = bracketed.find(']') else {
            return Err("callbackUrl contains malformed IPv6 literal".into());
        };
        let host_part = &bracketed[..end_bracket];
        let after = &bracketed[end_bracket + 1..];
        let port = if after.is_empty() {
            if is_https { 443 } else { 80 }
        } else if let Some(port_str) = after.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "callbackUrl contains invalid port".to_string())?
        } else {
            return Err("callbackUrl contains invalid authority suffix".into());
        };
        (host_part.to_string(), port)
    } else if let Some((h, port_str)) = authority.rsplit_once(':') {
        let port = port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| "callbackUrl contains invalid port".to_string())?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), if is_https { 443 } else { 80 })
    };

    if host.is_empty() {
        return Err("callbackUrl is missing host".into());
    }

    if !allow_insecure_loopback_for_test {
        let lower = host.to_ascii_lowercase();
        if lower == "localhost"
            || lower.ends_with(".localhost")
            || lower.ends_with(".local")
            || lower == "localhost."
        {
            return Err(format!("SSRF blocked: host '{host}' is not allowed"));
        }
        if let Ok(ip) = host.parse::<IpAddr>()
            && is_forbidden_ip(ip)
        {
            return Err(format!(
                "SSRF blocked: IP address '{ip}' is in a restricted range"
            ));
        }
    }

    Ok(ParsedWebhookUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

/// Resolves DNS for `parsed` and rejects the target if ANY resolved IP falls in a forbidden range.
pub async fn resolve_and_validate_webhook_addrs(
    parsed: &ParsedWebhookUrl,
) -> Result<Vec<SocketAddr>, String> {
    if let Ok(ip) = parsed.host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(format!(
                "SSRF blocked: IP address '{ip}' is in a restricted range"
            ));
        }
        return Ok(vec![SocketAddr::new(ip, parsed.port)]);
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((parsed.host.as_str(), parsed.port))
        .await
        .map_err(|err| format!("failed to resolve webhook host '{}': {err}", parsed.host))?
        .collect();

    if addrs.is_empty() {
        return Err(format!(
            "webhook host '{}' resolved to no addresses",
            parsed.host
        ));
    }

    for addr in &addrs {
        if is_forbidden_ip(addr.ip()) {
            return Err(format!(
                "SSRF blocked: host '{}' resolved to restricted IP '{}'",
                parsed.host,
                addr.ip()
            ));
        }
    }
    Ok(addrs)
}

/// Signs `raw_body` using Standard Webhooks HMAC-SHA256:
/// - Key: base64-decoded bytes of `secret` after stripping `whsec_` prefix.
/// - Message: `{webhook_id}.{webhook_timestamp}.{raw_body}`.
/// - Output: `v1,<base64(hmac_sha256)>`.
pub fn sign_standard_webhook(
    secret: &str,
    webhook_id: &str,
    webhook_timestamp: i64,
    raw_body: &[u8],
) -> Result<String, String> {
    let raw_b64 = secret
        .strip_prefix("whsec_")
        .ok_or_else(|| "webhook secret must start with 'whsec_'".to_string())?;
    let key_bytes = base64::engine::general_purpose::STANDARD
        .decode(raw_b64)
        .map_err(|err| format!("invalid base64 webhook secret: {err}"))?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &key_bytes);
    let mut ctx = hmac::Context::with_key(&key);
    ctx.update(webhook_id.as_bytes());
    ctx.update(b".");
    ctx.update(webhook_timestamp.to_string().as_bytes());
    ctx.update(b".");
    ctx.update(raw_body);
    let tag = ctx.sign();
    Ok(format!(
        "v1,{}",
        base64::engine::general_purpose::STANDARD.encode(tag.as_ref())
    ))
}

/// Constant-time verification of a Standard Webhooks `webhook-signature` header.
pub fn verify_standard_webhook_signature(
    secret: &str,
    webhook_id: &str,
    webhook_timestamp: i64,
    raw_body: &[u8],
    signature_header: &str,
) -> bool {
    let Ok(expected) = sign_standard_webhook(secret, webhook_id, webhook_timestamp, raw_body) else {
        return false;
    };
    // Standard Webhooks allows space-separated multiple signatures; accept if any matches.
    signature_header
        .split_whitespace()
        .any(|candidate| constant_time_eq(candidate.as_bytes(), expected.as_bytes()))
}

/// Raw HTTP response returned by [`WebhookDeliveryClient::post_json`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookHttpResponse {
    pub status_code: u16,
    pub body: Vec<u8>,
}

/// Pluggable outbound HTTP POST client used for webhook verification & event delivery.
///
/// Production always uses [`ProductionWebhookClient`] with strict HTTPS + SSRF enforcement.
/// Unit/integration tests may inject a loopback-capable implementation to test end-to-end
/// verification handshakes and HMAC-SHA256 signatures against a local mock server.
pub trait WebhookDeliveryClient: Send + Sync {
    fn validate_url<'a>(
        &'a self,
        raw_url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

    fn post_json<'a>(
        &'a self,
        raw_url: &'a str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WebhookHttpResponse, String>> + Send + 'a>>;
}

/// Production webhook client: enforces HTTPS, blocks SSRF ranges on both literal IPs and DNS
/// resolution, connects directly to the validated IP over `tokio-rustls`, and never follows redirects.
#[derive(Default)]
pub struct ProductionWebhookClient;

impl ProductionWebhookClient {
    fn build_tls_config() -> Result<Arc<ClientConfig>, String> {
        let mut roots = RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        let mut added = 0usize;
        for cert in native.certs {
            if roots.add(cert).is_ok() {
                added += 1;
            }
        }
        if added == 0 {
            let detail = native
                .errors
                .into_iter()
                .next()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no trusted root certificates found in OS store".into());
            return Err(format!(
                "failed to load OS root certificates for webhook HTTPS client: {detail}"
            ));
        }
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|err| format!("failed to build webhook TLS config: {err}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Arc::new(cfg))
    }
}

impl WebhookDeliveryClient for ProductionWebhookClient {
    fn validate_url<'a>(
        &'a self,
        raw_url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let parsed = validate_webhook_url(raw_url)?;
            let _ = resolve_and_validate_webhook_addrs(&parsed).await?;
            Ok(())
        })
    }

    fn post_json<'a>(
        &'a self,
        raw_url: &'a str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WebhookHttpResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            let fut = async move {
                let parsed = validate_webhook_url(raw_url)?;
                let addrs = resolve_and_validate_webhook_addrs(&parsed).await?;
                let tls_cfg = Self::build_tls_config()?;
                let server_name = ServerName::try_from(parsed.host.clone())
                    .map_err(|err| format!("invalid TLS server name '{}': {err}", parsed.host))?;

                let mut last_err = String::new();
                let mut connected = None;
                for addr in addrs {
                    match TcpStream::connect(addr).await {
                        Ok(stream) => {
                            connected = Some(stream);
                            break;
                        }
                        Err(err) => {
                            last_err = err.to_string();
                        }
                    }
                }
                let tcp = connected.ok_or_else(|| {
                    format!("failed to connect to webhook '{}': {last_err}", parsed.host)
                })?;

                let connector = TlsConnector::from(tls_cfg);
                let tls_stream = connector
                    .connect(server_name, tcp)
                    .await
                    .map_err(|err| format!("TLS handshake failed for '{}': {err}", parsed.host))?;

                send_http1_post(tls_stream, &parsed, &headers, &body).await
            };

            tokio::time::timeout(timeout, fut)
                .await
                .map_err(|_| format!("webhook request timed out after {}ms", timeout.as_millis()))?
        })
    }
}

/// Test-only loopback webhook client permitting plain `http://127.0.0.1:<port>/...` so integration
/// tests can verify callback challenge handshakes and HMAC-SHA256 signatures against a local mock
/// server while still refusing non-loopback targets.
#[derive(Default)]
pub struct LoopbackTestWebhookClient;

impl WebhookDeliveryClient for LoopbackTestWebhookClient {
    fn validate_url<'a>(
        &'a self,
        raw_url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let parsed = parse_webhook_url_for_loopback_test(raw_url)?;
            let ip = parsed.host.parse::<IpAddr>().map_err(|_| {
                format!(
                    "LoopbackTestWebhookClient only allows literal loopback IPs, got '{}'",
                    parsed.host
                )
            })?;
            if !ip.is_loopback() {
                return Err(format!(
                    "LoopbackTestWebhookClient refused non-loopback IP '{ip}'"
                ));
            }
            Ok(())
        })
    }

    fn post_json<'a>(
        &'a self,
        raw_url: &'a str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WebhookHttpResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            let fut = async move {
                let parsed = parse_webhook_url_for_loopback_test(raw_url)?;
                let ip = parsed.host.parse::<IpAddr>().map_err(|_| {
                    format!(
                        "LoopbackTestWebhookClient only allows literal loopback IPs, got '{}'",
                        parsed.host
                    )
                })?;
                if !ip.is_loopback() {
                    return Err(format!(
                        "LoopbackTestWebhookClient refused non-loopback IP '{ip}'"
                    ));
                }
                let addr = SocketAddr::new(ip, parsed.port);
                let tcp = TcpStream::connect(addr)
                    .await
                    .map_err(|err| format!("failed to connect to mock webhook {addr}: {err}"))?;
                send_http1_post(tcp, &parsed, &headers, &body).await
            };
            tokio::time::timeout(timeout, fut)
                .await
                .map_err(|_| format!("webhook request timed out after {}ms", timeout.as_millis()))?
        })
    }
}

/// Sends a single HTTP/1.1 POST request over `stream` and reads the response without following redirects.
async fn send_http1_post<S>(
    mut stream: S,
    parsed: &ParsedWebhookUrl,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<WebhookHttpResponse, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut req = String::with_capacity(256 + body.len());
    req.push_str(&format!("POST {} HTTP/1.1\r\n", parsed.path_and_query));
    req.push_str(&format!("Host: {}\r\n", parsed.host_header()));
    req.push_str("Connection: close\r\n");
    req.push_str("User-Agent: SchrodingerBox-MCP-Gateway/1.0\r\n");
    let mut has_content_type = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        if k.eq_ignore_ascii_case("host")
            || k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_content_type {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|err| format!("failed to write webhook headers: {err}"))?;
    stream
        .write_all(body)
        .await
        .map_err(|err| format!("failed to write webhook body: {err}"))?;
    stream
        .flush()
        .await
        .map_err(|err| format!("failed to flush webhook request: {err}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .await
        .map_err(|err| format!("failed to read webhook status line: {err}"))?;
    if n == 0 {
        return Err("webhook server closed connection without response".into());
    }
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed webhook HTTP status line: '{}'", status_line.trim()))?;

    let mut total_header_bytes = status_line.len();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|err| format!("failed to read webhook response headers: {err}"))?;
        if read == 0 {
            break;
        }
        total_header_bytes += read;
        if total_header_bytes > MAX_WEBHOOK_HEADER_BYTES {
            return Err("webhook response headers exceeded 32 KiB limit".into());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            let name = name.trim();
            let val = val.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().ok();
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let resp_body = if is_chunked {
        read_chunked_body(&mut reader, MAX_WEBHOOK_RESPONSE_BYTES).await?
    } else if let Some(len) = content_length {
        if len > MAX_WEBHOOK_RESPONSE_BYTES {
            return Err("webhook response body exceeded 256 KiB limit".into());
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .await
            .map_err(|err| format!("failed to read webhook response body: {err}"))?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .take((MAX_WEBHOOK_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .await
            .map_err(|err| format!("failed to read webhook response body: {err}"))?;
        if buf.len() > MAX_WEBHOOK_RESPONSE_BYTES {
            buf.truncate(MAX_WEBHOOK_RESPONSE_BYTES);
        }
        buf
    };

    Ok(WebhookHttpResponse {
        status_code,
        body: resp_body,
    })
}

async fn read_chunked_body<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .await
            .map_err(|err| format!("failed to read chunk size: {err}"))?;
        if n == 0 {
            break;
        }
        let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|err| format!("invalid chunked encoding size '{size_hex}': {err}"))?;
        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return Err("chunked body exceeded size limit".into());
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .await
            .map_err(|err| format!("failed to read chunk payload: {err}"))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .await
            .map_err(|err| format!("failed to read chunk CRLF: {err}"))?;
    }
    Ok(out)
}
