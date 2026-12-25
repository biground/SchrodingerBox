use std::fmt;

use ring::rand::SystemRandom;

use crate::auth::{encode_b64, random_bytes};
use crate::error::RelayError;

/// Canonical URI scheme for self-hosted Pocket4D relay connection links.
pub const RELAY_LINK_SCHEME: &str = "p4d-relay";
/// Canonical URI prefix (`p4d-relay://`).
pub const RELAY_LINK_PREFIX: &str = "p4d-relay://";
/// Backward-compatible URI prefixes accepted when parsing relay connection links.
pub const LEGACY_RELAY_LINK_PREFIXES: &[&str] = &["p4drelay://", "sb-relay://", "sbrelay://"];
/// Upper bound on accepted relay link string length (bytes).
pub const MAX_RELAY_LINK_LEN: usize = 4096;
/// Upper bound on accepted relay auth token length (bytes).
pub const MAX_RELAY_TOKEN_LEN: usize = 512;

/// Parsed self-hosted relay connection link containing a canonical WebSocket URL and access token.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayLink {
    pub relay_url: String,
    pub token: String,
}

impl fmt::Debug for RelayLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayLink")
            .field("relay_url", &self.relay_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl RelayLink {
    /// Formats this link as a canonical `p4d-relay://` URI.
    pub fn to_uri(&self) -> Result<String, RelayLinkError> {
        format_relay_link(&self.relay_url, &self.token)
    }

    /// Parses and validates a `p4d-relay://` (or legacy `sb-relay://` / `sbrelay://`) URI
    /// (trimming surrounding whitespace).
    pub fn parse(raw: &str) -> Result<Self, RelayLinkError> {
        parse_relay_link(raw)
    }
}

/// Structured error returned when generating or parsing a `p4d-relay://` connection link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayLinkError {
    Empty,
    TooLong,
    InvalidScheme(String),
    MissingAddress,
    InvalidAddress(String),
    MissingToken,
    InvalidToken(String),
    DuplicateParam(String),
    InvalidParam(String),
}

impl fmt::Display for RelayLinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("relay link must not be empty"),
            Self::TooLong => write!(f, "relay link exceeds maximum length of {MAX_RELAY_LINK_LEN} bytes"),
            Self::InvalidScheme(found) => write!(
                f,
                "invalid relay link scheme '{found}': expected '{RELAY_LINK_PREFIX}'"
            ),
            Self::MissingAddress => f.write_str("relay link is missing relay host/address"),
            Self::InvalidAddress(msg) => write!(f, "invalid relay address: {msg}"),
            Self::MissingToken => f.write_str("relay link is missing required 'token' parameter"),
            Self::InvalidToken(msg) => write!(f, "invalid relay token: {msg}"),
            Self::DuplicateParam(key) => write!(f, "duplicate query parameter '{key}' in relay link"),
            Self::InvalidParam(msg) => write!(f, "invalid query parameter in relay link: {msg}"),
        }
    }
}

impl std::error::Error for RelayLinkError {}

/// Generates a 256-bit cryptographically random URL-safe Base64 relay access token.
pub fn generate_random_relay_token() -> Result<String, RelayError> {
    let rng = SystemRandom::new();
    let raw = random_bytes::<32>(&rng)?;
    Ok(encode_b64(&raw))
}

/// Validates and trims a relay access token (non-empty printable ASCII without whitespace).
pub fn validate_relay_token(raw: &str) -> Result<String, RelayLinkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RelayLinkError::MissingToken);
    }
    if trimmed.len() > MAX_RELAY_TOKEN_LEN {
        return Err(RelayLinkError::InvalidToken(format!(
            "token exceeds maximum length of {MAX_RELAY_TOKEN_LEN} bytes"
        )));
    }
    if !trimmed.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(RelayLinkError::InvalidToken(
            "token must contain only printable ASCII characters without whitespace".into(),
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NormalizedRelayEndpoint {
    use_tls: bool,
    host: String,
    port: u16,
    base_path: String,
    canonical_url: String,
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn parse_authority_and_path(
    rest: &str,
    use_tls: bool,
) -> Result<NormalizedRelayEndpoint, RelayLinkError> {
    let default_port = if use_tls { 443u16 } else { 80u16 };
    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(RelayLinkError::MissingAddress);
    }
    if authority.contains('@') {
        return Err(RelayLinkError::InvalidAddress(
            "userinfo ('@') is not permitted in relay authority".into(),
        ));
    }

    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(RelayLinkError::InvalidAddress(
                "IPv6 host is missing closing ']'".into(),
            ));
        };
        let ipv6_raw = &after_open[..close_idx];
        let ipv6 = ipv6_raw.to_ascii_lowercase();
        if ipv6.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(RelayLinkError::InvalidAddress(format!(
                "invalid IPv6 address '{ipv6_raw}'"
            )));
        }
        let tail = &after_open[close_idx + 1..];
        let port = if tail.is_empty() {
            default_port
        } else if let Some(port_str) = tail.strip_prefix(':') {
            port_str.parse::<u16>().map_err(|_| {
                RelayLinkError::InvalidAddress(format!("invalid port '{port_str}'"))
            })?
        } else {
            return Err(RelayLinkError::InvalidAddress(
                "invalid suffix after IPv6 host".into(),
            ));
        };
        (ipv6, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err(RelayLinkError::InvalidAddress(
                "IPv6 hosts must be enclosed in brackets '[...]'".into(),
            ));
        }
        let port = p
            .parse::<u16>()
            .map_err(|_| RelayLinkError::InvalidAddress(format!("invalid port '{p}'")))?;
        (h.trim_end_matches('.').to_ascii_lowercase(), port)
    } else {
        (authority.trim_end_matches('.').to_ascii_lowercase(), default_port)
    };

    if host.is_empty() {
        return Err(RelayLinkError::MissingAddress);
    }
    if port == 0 {
        return Err(RelayLinkError::InvalidAddress("port must be 1..=65535".into()));
    }
    if !host.contains(':') {
        let valid_host = host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
            && !host.starts_with('.')
            && !host.ends_with('.')
            && !host.starts_with('-')
            && !host.ends_with('-')
            && !host.contains("..");
        if !valid_host {
            return Err(RelayLinkError::InvalidAddress(format!(
                "invalid relay hostname '{host}'"
            )));
        }
    }

    if !use_tls && !is_loopback_host(&host) {
        return Err(RelayLinkError::InvalidAddress(
            "plaintext ws:// relay is only allowed for loopback hosts (127.0.0.1 / ::1 / localhost); use wss://"
                .into(),
        ));
    }

    if raw_path.contains('?') || raw_path.contains('#') {
        return Err(RelayLinkError::InvalidAddress(
            "relay path must not contain '?' or '#'".into(),
        ));
    }
    let base_path = raw_path.trim_end_matches('/').to_string();

    let scheme = if use_tls { "wss" } else { "ws" };
    let host_disp = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let port_disp = if port == default_port {
        String::new()
    } else {
        format!(":{port}")
    };
    let canonical_url = format!("{scheme}://{host_disp}{port_disp}{base_path}");

    Ok(NormalizedRelayEndpoint {
        use_tls,
        host,
        port,
        base_path,
        canonical_url,
    })
}

fn normalize_relay_url(raw: &str) -> Result<NormalizedRelayEndpoint, RelayLinkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RelayLinkError::MissingAddress);
    }
    if trimmed.len() > 2048 || trimmed.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(RelayLinkError::InvalidAddress(
            "relay URL contains invalid whitespace or control characters".into(),
        ));
    }
    if trimmed.contains('#') || trimmed.contains('?') {
        return Err(RelayLinkError::InvalidAddress(
            "relay URL must not contain query parameters or fragments".into(),
        ));
    }

    let (use_tls, rest) = if let Some(r) = strip_prefix_ascii_ci(trimmed, "wss://") {
        (true, r)
    } else if let Some(r) = strip_prefix_ascii_ci(trimmed, "https://") {
        (true, r)
    } else if let Some(r) = strip_prefix_ascii_ci(trimmed, "ws://") {
        (false, r)
    } else {
        return Err(RelayLinkError::InvalidAddress(
            "relay URL must start with wss:// or https:// (or loopback ws://)".into(),
        ));
    };

    parse_authority_and_path(rest, use_tls)
}

/// Formats a canonical `p4d-relay://` connection link from a relay URL (`wss://...`) and access token.
///
/// Output form:
/// - TLS (default): `p4d-relay://<host>[:<port>][<base_path>]?token=<percent_encoded_token>`
/// - Loopback plaintext test: `p4d-relay://<loopback>:<port>[<base_path>]?token=<token>&tls=0`
pub fn format_relay_link(relay_url: &str, token: &str) -> Result<String, RelayLinkError> {
    let endpoint = normalize_relay_url(relay_url)?;
    let valid_token = validate_relay_token(token)?;
    let encoded_token = percent_encode_query_value(&valid_token);

    let host_disp = if endpoint.host.contains(':') {
        format!("[{}]", endpoint.host)
    } else {
        endpoint.host
    };
    let default_port = if endpoint.use_tls { 443 } else { 80 };
    let port_disp = if endpoint.port == default_port {
        String::new()
    } else {
        format!(":{}", endpoint.port)
    };
    let tls_suffix = if endpoint.use_tls { "" } else { "&tls=0" };

    Ok(format!(
        "{RELAY_LINK_PREFIX}{host_disp}{port_disp}{}?token={encoded_token}{tls_suffix}",
        endpoint.base_path
    ))
}

/// Parses a `p4d-relay://` (or legacy `sb-relay://` / `sbrelay://`) connection link into its
/// canonical `relay_url` and access `token`.
///
/// Leading and trailing whitespace is trimmed before validation. Supports both:
/// - Canonical authority form: `p4d-relay://<host>[:<port>][<path>]?token=<token>[&tls=0|1]`
/// - Explicit URL query form: `p4d-relay://v1?url=<encoded_wss_url>&token=<token>`
pub fn parse_relay_link(raw: &str) -> Result<RelayLink, RelayLinkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RelayLinkError::Empty);
    }
    if trimmed.len() > MAX_RELAY_LINK_LEN {
        return Err(RelayLinkError::TooLong);
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(RelayLinkError::InvalidAddress(
            "relay link must not contain internal whitespace or control characters".into(),
        ));
    }
    if trimmed.contains('#') {
        return Err(RelayLinkError::InvalidParam(
            "URI fragments ('#...') are not supported".into(),
        ));
    }

    let after_scheme = strip_prefix_ascii_ci(trimmed, RELAY_LINK_PREFIX).or_else(|| {
        LEGACY_RELAY_LINK_PREFIXES
            .iter()
            .find_map(|prefix| strip_prefix_ascii_ci(trimmed, prefix))
    });
    let Some(after_scheme) = after_scheme else {
        let found = match trimmed.find("://") {
            Some(idx) => trimmed[..idx + 3].to_string(),
            None => match trimmed.find(':') {
                Some(idx) if idx <= 16 => trimmed[..idx + 1].to_string(),
                _ => "<missing>".to_string(),
            },
        };
        return Err(RelayLinkError::InvalidScheme(found));
    };

    let (authority_and_path, query) = match after_scheme.split_once('?') {
        Some((head, q)) => (head, q),
        None => return Err(RelayLinkError::MissingToken),
    };

    if query.is_empty() {
        return Err(RelayLinkError::MissingToken);
    }

    let mut token_raw: Option<String> = None;
    let mut url_param: Option<String> = None;
    let mut tls_override: Option<bool> = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, val)) = pair.split_once('=') else {
            return Err(RelayLinkError::InvalidParam(format!(
                "malformed query segment '{pair}'"
            )));
        };
        match key {
            "token" => {
                if token_raw.is_some() {
                    return Err(RelayLinkError::DuplicateParam("token".into()));
                }
                let decoded = percent_decode_query_value(val)?;
                token_raw = Some(decoded);
            }
            "url" => {
                if url_param.is_some() {
                    return Err(RelayLinkError::DuplicateParam("url".into()));
                }
                let decoded = percent_decode_query_value(val)?;
                url_param = Some(decoded);
            }
            "tls" => {
                if tls_override.is_some() {
                    return Err(RelayLinkError::DuplicateParam("tls".into()));
                }
                let flag = match val.to_ascii_lowercase().as_str() {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => {
                        return Err(RelayLinkError::InvalidParam(format!(
                            "invalid tls value '{val}' (expected 0/1/true/false)"
                        )));
                    }
                };
                tls_override = Some(flag);
            }
            _ => {
                // Validate percent-encoding on unknown metadata parameters for hygiene, then ignore.
                let _ = percent_decode_query_value(val)?;
            }
        }
    }

    let token_str = token_raw.ok_or(RelayLinkError::MissingToken)?;
    let token = validate_relay_token(&token_str)?;

    let endpoint = if let Some(explicit_url) = url_param {
        let head_trimmed = authority_and_path.trim_end_matches('/');
        if !head_trimmed.is_empty()
            && !head_trimmed.eq_ignore_ascii_case("v1")
            && !head_trimmed.eq_ignore_ascii_case("connect")
        {
            return Err(RelayLinkError::InvalidParam(
                "cannot combine a relay host authority with an explicit 'url' query parameter"
                    .into(),
            ));
        }
        if tls_override.is_some() {
            return Err(RelayLinkError::InvalidParam(
                "cannot combine 'tls' parameter with explicit 'url' parameter".into(),
            ));
        }
        normalize_relay_url(&explicit_url)?
    } else {
        let use_tls = tls_override.unwrap_or(true);
        parse_authority_and_path(authority_and_path, use_tls)?
    };

    Ok(RelayLink {
        relay_url: endpoint.canonical_url,
        token,
    })
}

fn strip_prefix_ascii_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let bytes = input.as_bytes();
    let prefix_bytes = prefix.as_bytes();
    if bytes.len() < prefix_bytes.len() {
        return None;
    }
    // `prefix` is strictly ASCII; once the leading bytes match ASCII case-insensitively,
    // `prefix_bytes.len()` is guaranteed to be a valid UTF-8 char boundary in `input`.
    if bytes[..prefix_bytes.len()].eq_ignore_ascii_case(prefix_bytes) {
        Some(&input[prefix_bytes.len()..])
    } else {
        None
    }
}

fn percent_encode_query_value(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        let is_unreserved =
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn percent_decode_query_value(input: &str) -> Result<String, RelayLinkError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err(RelayLinkError::InvalidParam(
                    "truncated percent-encoding sequence".into(),
                ));
            }
            let hi = hex_nibble(bytes[idx + 1]).ok_or_else(|| {
                RelayLinkError::InvalidParam("invalid hex digit in percent-encoding".into())
            })?;
            let lo = hex_nibble(bytes[idx + 2]).ok_or_else(|| {
                RelayLinkError::InvalidParam("invalid hex digit in percent-encoding".into())
            })?;
            out.push((hi << 4) | lo);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| RelayLinkError::InvalidParam("percent-decoded value is not valid UTF-8".into()))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_parses_canonical_wss_links_roundtrip() {
        let uri = format_relay_link("wss://Relay.Example.COM:443/", "tok_AbCdEf_123456").unwrap();
        assert_eq!(uri, "p4d-relay://relay.example.com?token=tok_AbCdEf_123456");

        let parsed = parse_relay_link(&uri).unwrap();
        assert_eq!(parsed.relay_url, "wss://relay.example.com");
        assert_eq!(parsed.token, "tok_AbCdEf_123456");
        assert_eq!(parsed.to_uri().unwrap(), uri);

        // Legacy sb-relay:// and sbrelay:// links remain parseable.
        for legacy_uri in [
            "sb-relay://relay.example.com?token=tok_AbCdEf_123456",
            "sbrelay://relay.example.com?token=tok_AbCdEf_123456",
        ] {
            let legacy = parse_relay_link(legacy_uri).unwrap();
            assert_eq!(legacy.relay_url, "wss://relay.example.com");
            assert_eq!(legacy.token, "tok_AbCdEf_123456");
        }

        // Custom port, path prefix, and special token characters requiring percent-encoding.
        let uri2 = format_relay_link("https://relay.example.com:8443/ws/", "a+b/c=1?2&3").unwrap();
        assert_eq!(
            uri2,
            "p4d-relay://relay.example.com:8443/ws?token=a%2Bb%2Fc%3D1%3F2%263"
        );
        let parsed2 = parse_relay_link(&uri2).unwrap();
        assert_eq!(parsed2.relay_url, "wss://relay.example.com:8443/ws");
        assert_eq!(parsed2.token, "a+b/c=1?2&3");

        // IPv6 authority.
        let uri_v6 = format_relay_link("wss://[2001:db8::1]:8443", "v6_token").unwrap();
        assert_eq!(uri_v6, "p4d-relay://[2001:db8::1]:8443?token=v6_token");
        let parsed_v6 = parse_relay_link(&uri_v6).unwrap();
        assert_eq!(parsed_v6.relay_url, "wss://[2001:db8::1]:8443");
        assert_eq!(parsed_v6.token, "v6_token");

        // Loopback plaintext ws:// carries tls=0.
        let uri_plain = format_relay_link("ws://127.0.0.1:18443", "local_tok").unwrap();
        assert_eq!(uri_plain, "p4d-relay://127.0.0.1:18443?token=local_tok&tls=0");
        let parsed_plain = parse_relay_link(&uri_plain).unwrap();
        assert_eq!(parsed_plain.relay_url, "ws://127.0.0.1:18443");
        assert_eq!(parsed_plain.token, "local_tok");

        // Explicit url query form also parses cleanly.
        let parsed_query =
            parse_relay_link("p4d-relay://v1?url=wss%3A%2F%2Frelay.example.com%3A8443%2Fws&token=tok_q")
                .unwrap();
        assert_eq!(parsed_query.relay_url, "wss://relay.example.com:8443/ws");
        assert_eq!(parsed_query.token, "tok_q");
    }

    #[test]
    fn trims_surrounding_whitespace_and_rejects_internal_whitespace() {
        let parsed = parse_relay_link("  \r\n\t p4d-relay://relay.example.com?token=tok_trim \n\t ")
            .expect("leading/trailing whitespace must be trimmed");
        assert_eq!(parsed.relay_url, "wss://relay.example.com");
        assert_eq!(parsed.token, "tok_trim");

        // Case-insensitive scheme is accepted (both new and legacy).
        let parsed_ci = parse_relay_link("  P4D-RELAY://RELAY.EXAMPLE.COM?token=tok_ci  ").unwrap();
        assert_eq!(parsed_ci.relay_url, "wss://relay.example.com");
        assert_eq!(parsed_ci.token, "tok_ci");
        let parsed_legacy_ci = parse_relay_link("  SBRELAY://RELAY.EXAMPLE.COM?token=tok_ci  ").unwrap();
        assert_eq!(parsed_legacy_ci.relay_url, "wss://relay.example.com");

        // Internal spaces must be rejected.
        assert!(parse_relay_link("p4d-relay://relay.example.com?token=tok with space").is_err());
        assert!(parse_relay_link("p4d-relay://relay .example.com?token=tok").is_err());
        assert!(parse_relay_link("p4d-relay://relay.example.com?token=tok%20space").is_err());
    }

    #[test]
    fn rejects_invalid_schemes_and_missing_fields() {
        assert_eq!(parse_relay_link(""), Err(RelayLinkError::Empty));
        assert_eq!(parse_relay_link("   \r\n\t  "), Err(RelayLinkError::Empty));

        // Invalid schemes.
        for bad_scheme in [
            "https://relay.example.com?token=abc",
            "wss://relay.example.com?token=abc",
            "ws://127.0.0.1:8443?token=abc",
            "relay://relay.example.com?token=abc",
            "p4d-relay:relay.example.com?token=abc",
            "relay.example.com?token=abc",
        ] {
            assert!(
                matches!(parse_relay_link(bad_scheme), Err(RelayLinkError::InvalidScheme(_))),
                "expected InvalidScheme for '{bad_scheme}'"
            );
        }

        // Missing token.
        for missing_tok in [
            "p4d-relay://relay.example.com",
            "p4d-relay://relay.example.com?",
            "p4d-relay://relay.example.com?tls=1",
            "p4d-relay://relay.example.com?token=",
            "p4d-relay://relay.example.com?token=%20%20",
        ] {
            assert_eq!(
                parse_relay_link(missing_tok),
                Err(RelayLinkError::MissingToken),
                "expected MissingToken for '{missing_tok}'"
            );
        }

        // Missing address.
        for missing_addr in [
            "p4d-relay://?token=abc",
            "p4d-relay:///?token=abc",
            "p4d-relay://:443?token=abc",
            "p4d-relay://v1?url=&token=abc",
        ] {
            assert_eq!(
                parse_relay_link(missing_addr),
                Err(RelayLinkError::MissingAddress),
                "expected MissingAddress for '{missing_addr}'"
            );
        }

        // Non-loopback plaintext and malformed parameters.
        assert!(parse_relay_link("p4d-relay://relay.example.com?token=abc&tls=0").is_err());
        assert!(parse_relay_link("p4d-relay://relay.example.com:0?token=abc").is_err());
        assert!(parse_relay_link("p4d-relay://user@relay.example.com?token=abc").is_err());
        assert!(parse_relay_link("p4d-relay://relay.example.com?token=a&token=b").is_err());
        assert!(parse_relay_link("p4d-relay://relay.example.com?token=%ZZ").is_err());
        assert!(parse_relay_link("p4d-relay://relay.example.com?token=abc#frag").is_err());
    }

    #[test]
    fn random_token_generator_and_debug_redaction() {
        let t1 = generate_random_relay_token().unwrap();
        let t2 = generate_random_relay_token().unwrap();
        assert_eq!(t1.len(), 43);
        assert_ne!(t1, t2);
        assert_eq!(validate_relay_token(&t1).unwrap(), t1);

        let link = RelayLink {
            relay_url: "wss://relay.example.com".into(),
            token: t1.clone(),
        };
        let dbg = format!("{link:?}");
        assert!(!dbg.contains(&t1), "Debug must redact token");
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn rejects_non_ascii_and_chinese_inputs_without_panicking() {
        for raw in [
            "中中中中",
            "中文错误提示信息长度超过十字节",
            "中文:测试",
            "中文://relay.example.com?token=abc",
            "🔐🔐🔐🔐",
            "  中中中中  ",
            "p4d-relay://中文.example.com?token=abc",
            "p4d-relay://relay.example.com?token=中文",
            "p4d-relay://v1?url=中中中中&token=abc",
        ] {
            assert!(
                parse_relay_link(raw).is_err(),
                "non-ASCII input '{raw}' must return Err without panicking"
            );
        }
        assert!(format_relay_link("中中中中", "tok_ok").is_err());
        assert!(format_relay_link("wss://中文.example.com", "tok_ok").is_err());
        assert!(format_relay_link("wss://relay.example.com", "中文令牌").is_err());

        // Trailing dot in FQDN canonicalizes cleanly without trailing dot.
        let dot = parse_relay_link("p4d-relay://relay.example.com.?token=tok_dot").unwrap();
        assert_eq!(dot.relay_url, "wss://relay.example.com");
        assert_eq!(dot.token, "tok_dot");
    }
}
