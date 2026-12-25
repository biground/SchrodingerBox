//! Self-hosted `p4d-relay` connection link (`p4d-relay://...`) generator & parser (`WO-156`).
//!
//! Canonical format emitted by `p4d-relay link`:
//! - TLS (default): `p4d-relay://<host>[:<port>][<base_path>]?token=<percent_encoded_token>`
//! - Loopback plaintext test: `p4d-relay://<loopback>:<port>[<base_path>]?token=<token>&tls=0`
//!
//! Also accepts explicit query form `p4d-relay://v1?url=<percent_encoded_wss_url>&token=<token>`
//! and legacy prefixes (`sb-relay://`, `sbrelay://`, `p4drelay://`) for backward compatibility.

use std::fmt;

use super::relay_client::ParsedRelayUrl;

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

/// Parsed self-hosted relay connection link containing canonical `relay_url` and access `token`.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayConnectionLink {
    pub relay_url: String,
    pub token: String,
}

impl fmt::Debug for RelayConnectionLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayConnectionLink")
            .field("relay_url", &self.relay_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl RelayConnectionLink {
    pub fn to_uri(&self) -> Result<String, RelayLinkParseError> {
        format_relay_connection_link(&self.relay_url, &self.token)
    }

    pub fn parse(raw: &str) -> Result<Self, RelayLinkParseError> {
        parse_relay_connection_link(raw)
    }
}

/// Structured error returned when generating or parsing a `p4d-relay://` connection link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayLinkParseError {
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

impl fmt::Display for RelayLinkParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("中继接入链接不能为空，请粘贴 p4d-relay link 输出的 p4d-relay:// 链接"),
            Self::TooLong => write!(f, "中继接入链接过长（超过 {MAX_RELAY_LINK_LEN} 字节）"),
            Self::InvalidScheme(found) => write!(
                f,
                "链接协议不受支持（{found}）：请粘贴以 {RELAY_LINK_PREFIX} 开头的自建中继接入链接"
            ),
            Self::MissingAddress => f.write_str("中继接入链接缺少服务器地址（主机名或 IP）"),
            Self::InvalidAddress(msg) => write!(f, "中继服务器地址无效：{msg}"),
            Self::MissingToken => f.write_str("中继接入链接缺少必需的 token 参数"),
            Self::InvalidToken(msg) => write!(f, "中继鉴权 Token 无效：{msg}"),
            Self::DuplicateParam(key) => write!(f, "中继接入链接包含重复参数 '{key}'"),
            Self::InvalidParam(msg) => write!(f, "中继接入链接参数无效：{msg}"),
        }
    }
}

impl std::error::Error for RelayLinkParseError {}

/// Validates and trims a relay access token (non-empty printable ASCII without whitespace).
pub fn validate_relay_token(raw: &str) -> Result<String, RelayLinkParseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RelayLinkParseError::MissingToken);
    }
    if trimmed.len() > MAX_RELAY_TOKEN_LEN {
        return Err(RelayLinkParseError::InvalidToken(format!(
            "长度超过上限 {MAX_RELAY_TOKEN_LEN} 字节"
        )));
    }
    if !trimmed.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(RelayLinkParseError::InvalidToken(
            "只能包含不含空白与控制字符的可打印 ASCII 字符".into(),
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NormalizedLinkEndpoint {
    use_tls: bool,
    host: String,
    port: u16,
    base_path: String,
    canonical_url: String,
}

fn normalize_and_validate_relay_url(raw: &str) -> Result<NormalizedLinkEndpoint, RelayLinkParseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RelayLinkParseError::MissingAddress);
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(RelayLinkParseError::InvalidAddress(
            "中继 URL 不应包含查询参数或 # 片段".into(),
        ));
    }
    let canonical_scheme_url = if let Some(rest) = strip_prefix_ascii_ci(trimmed, "wss://") {
        format!("wss://{rest}")
    } else if let Some(rest) = strip_prefix_ascii_ci(trimmed, "https://") {
        format!("https://{rest}")
    } else if let Some(rest) = strip_prefix_ascii_ci(trimmed, "ws://") {
        format!("ws://{rest}")
    } else {
        trimmed.to_string()
    };
    let parsed = ParsedRelayUrl::parse(&canonical_scheme_url)
        .map_err(|err| RelayLinkParseError::InvalidAddress(err.to_string()))?;
    let host = validate_normalized_host(&parsed.host)?;
    let default_port = if parsed.use_tls { 443 } else { 80 };
    let scheme = if parsed.use_tls { "wss" } else { "ws" };
    let host_disp = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let port_disp = if parsed.port == default_port {
        String::new()
    } else {
        format!(":{}", parsed.port)
    };
    let canonical_url = format!("{scheme}://{host_disp}{port_disp}{}", parsed.base_path);
    Ok(NormalizedLinkEndpoint {
        use_tls: parsed.use_tls,
        host,
        port: parsed.port,
        base_path: parsed.base_path,
        canonical_url,
    })
}

/// Formats a canonical `p4d-relay://` connection link from a relay URL (`wss://...`) and access token.
pub fn format_relay_connection_link(
    relay_url: &str,
    token: &str,
) -> Result<String, RelayLinkParseError> {
    let endpoint = normalize_and_validate_relay_url(relay_url)?;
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
/// Trims leading/trailing whitespace before parsing and strictly validates scheme, address, and token.
pub fn parse_relay_connection_link(raw: &str) -> Result<RelayConnectionLink, RelayLinkParseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RelayLinkParseError::Empty);
    }
    if trimmed.len() > MAX_RELAY_LINK_LEN {
        return Err(RelayLinkParseError::TooLong);
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(RelayLinkParseError::InvalidAddress(
            "链接内部不能包含空白或控制字符".into(),
        ));
    }
    if trimmed.contains('#') {
        return Err(RelayLinkParseError::InvalidParam(
            "不支持 URI 片段（#...）".into(),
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
                _ => "缺少协议前缀".to_string(),
            },
        };
        return Err(RelayLinkParseError::InvalidScheme(found));
    };

    let (authority_and_path, query) = match after_scheme.split_once('?') {
        Some((head, q)) => (head, q),
        None => return Err(RelayLinkParseError::MissingToken),
    };

    if query.is_empty() {
        return Err(RelayLinkParseError::MissingToken);
    }

    let mut token_raw: Option<String> = None;
    let mut url_param: Option<String> = None;
    let mut tls_override: Option<bool> = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, val)) = pair.split_once('=') else {
            return Err(RelayLinkParseError::InvalidParam(format!(
                "查询参数格式错误：'{pair}'"
            )));
        };
        match key {
            "token" => {
                if token_raw.is_some() {
                    return Err(RelayLinkParseError::DuplicateParam("token".into()));
                }
                token_raw = Some(percent_decode_query_value(val)?);
            }
            "url" => {
                if url_param.is_some() {
                    return Err(RelayLinkParseError::DuplicateParam("url".into()));
                }
                url_param = Some(percent_decode_query_value(val)?);
            }
            "tls" => {
                if tls_override.is_some() {
                    return Err(RelayLinkParseError::DuplicateParam("tls".into()));
                }
                let flag = match val.to_ascii_lowercase().as_str() {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => {
                        return Err(RelayLinkParseError::InvalidParam(format!(
                            "无效的 tls 参数值 '{val}'（仅允许 0/1/true/false）"
                        )));
                    }
                };
                tls_override = Some(flag);
            }
            _ => {
                let _ = percent_decode_query_value(val)?;
            }
        }
    }

    let token_str = token_raw.ok_or(RelayLinkParseError::MissingToken)?;
    let token = validate_relay_token(&token_str)?;

    let canonical_url = if let Some(explicit_url) = url_param {
        let head_trimmed = authority_and_path.trim_end_matches('/');
        if !head_trimmed.is_empty()
            && !head_trimmed.eq_ignore_ascii_case("v1")
            && !head_trimmed.eq_ignore_ascii_case("connect")
        {
            return Err(RelayLinkParseError::InvalidParam(
                "不能同时指定主机路径与 url 查询参数".into(),
            ));
        }
        if tls_override.is_some() {
            return Err(RelayLinkParseError::InvalidParam(
                "不能同时指定 tls 与 url 查询参数".into(),
            ));
        }
        let trimmed_explicit = explicit_url.trim();
        if trimmed_explicit.is_empty() {
            return Err(RelayLinkParseError::MissingAddress);
        }
        if trimmed_explicit.contains('?') || trimmed_explicit.contains('#') {
            return Err(RelayLinkParseError::InvalidAddress(
                "url 参数中不应包含额外查询串或片段".into(),
            ));
        }
        normalize_and_validate_relay_url(trimmed_explicit)?.canonical_url
    } else {
        let (authority, _path) = match authority_and_path.find('/') {
            Some(idx) => (&authority_and_path[..idx], &authority_and_path[idx..]),
            None => (authority_and_path, ""),
        };
        if authority.is_empty() || authority.starts_with(':') {
            return Err(RelayLinkParseError::MissingAddress);
        }
        validate_authority_host_chars(authority)?;
        let scheme = if tls_override.unwrap_or(true) {
            "wss://"
        } else {
            "ws://"
        };
        let reconstructed = format!("{scheme}{authority_and_path}");
        normalize_and_validate_relay_url(&reconstructed)?.canonical_url
    };

    Ok(RelayConnectionLink {
        relay_url: canonical_url,
        token,
    })
}

fn validate_normalized_host(host_raw: &str) -> Result<String, RelayLinkParseError> {
    if host_raw.contains(':') {
        let ipv6 = host_raw.to_ascii_lowercase();
        if ipv6.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(RelayLinkParseError::InvalidAddress(format!(
                "无效的 IPv6 地址 '{host_raw}'"
            )));
        }
        return Ok(ipv6);
    }
    let host = host_raw.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(RelayLinkParseError::MissingAddress);
    }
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
        return Err(RelayLinkParseError::InvalidAddress(format!(
            "主机名 '{host}' 格式无效"
        )));
    }
    Ok(host)
}

fn validate_authority_host_chars(authority: &str) -> Result<(), RelayLinkParseError> {
    if authority.contains('@') {
        return Err(RelayLinkParseError::InvalidAddress(
            "地址中不能包含用户信息（@）".into(),
        ));
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(close_idx) = rest.find(']') else {
            return Err(RelayLinkParseError::InvalidAddress(
                "IPv6 地址缺少右括号 ']'".into(),
            ));
        };
        let ipv6 = &rest[..close_idx];
        let _ = validate_normalized_host(ipv6)?;
        return Ok(());
    }
    let host_raw = match authority.rsplit_once(':') {
        Some((h, _)) => {
            if h.contains(':') {
                return Err(RelayLinkParseError::InvalidAddress(
                    "IPv6 地址请使用方括号包裹，例如 [::1]:8443".into(),
                ));
            }
            h
        }
        None => authority,
    };
    let _ = validate_normalized_host(host_raw)?;
    Ok(())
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

fn percent_decode_query_value(input: &str) -> Result<String, RelayLinkParseError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err(RelayLinkParseError::InvalidParam(
                    "百分比编码不完整".into(),
                ));
            }
            let hi = hex_nibble(bytes[idx + 1]).ok_or_else(|| {
                RelayLinkParseError::InvalidParam("百分比编码包含非法十六进制字符".into())
            })?;
            let lo = hex_nibble(bytes[idx + 2]).ok_or_else(|| {
                RelayLinkParseError::InvalidParam("百分比编码包含非法十六进制字符".into())
            })?;
            out.push((hi << 4) | lo);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| RelayLinkParseError::InvalidParam("解码后的参数不是有效 UTF-8 文本".into()))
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
    fn wo_156_relay_connection_link_roundtrip_and_query_compat() {
        let uri = format_relay_connection_link("wss://Relay.Example.COM:443/", "tok_core_123")
            .expect("format canonical p4d-relay link");
        assert_eq!(uri, "p4d-relay://relay.example.com?token=tok_core_123");

        let parsed = parse_relay_connection_link(&uri).expect("parse canonical p4d-relay link");
        assert_eq!(parsed.relay_url, "wss://relay.example.com");
        assert_eq!(parsed.token, "tok_core_123");
        assert_eq!(parsed.to_uri().unwrap(), uri);

        // Legacy sb-relay:// and sbrelay:// links remain parseable for backward compatibility.
        for legacy_uri in [
            "sb-relay://relay.example.com?token=tok_core_123",
            "sbrelay://relay.example.com?token=tok_core_123",
            "SB-RELAY://Relay.Example.COM?token=tok_core_123",
        ] {
            let legacy = parse_relay_connection_link(legacy_uri).expect("parse legacy relay link");
            assert_eq!(legacy.relay_url, "wss://relay.example.com");
            assert_eq!(legacy.token, "tok_core_123");
        }

        // Custom port, path prefix, and special token characters.
        let uri2 = format_relay_connection_link(
            "https://relay.example.com:8443/prefix/",
            "tok+1/2=3&4",
        )
        .unwrap();
        assert_eq!(
            uri2,
            "p4d-relay://relay.example.com:8443/prefix?token=tok%2B1%2F2%3D3%264"
        );
        let parsed2 = parse_relay_connection_link(&uri2).unwrap();
        assert_eq!(parsed2.relay_url, "wss://relay.example.com:8443/prefix");
        assert_eq!(parsed2.token, "tok+1/2=3&4");

        // IPv6 + loopback plaintext.
        let parsed_v6 =
            parse_relay_connection_link("p4d-relay://[2001:db8::1]:8443?token=tok_v6").unwrap();
        assert_eq!(parsed_v6.relay_url, "wss://[2001:db8::1]:8443");
        assert_eq!(parsed_v6.token, "tok_v6");

        let uri_local = format_relay_connection_link("ws://127.0.0.1:18443", "tok_local").unwrap();
        assert_eq!(uri_local, "p4d-relay://127.0.0.1:18443?token=tok_local&tls=0");
        let parsed_local = parse_relay_connection_link(&uri_local).unwrap();
        assert_eq!(parsed_local.relay_url, "ws://127.0.0.1:18443");
        assert_eq!(parsed_local.token, "tok_local");

        // Explicit url query form.
        let parsed_q = parse_relay_connection_link(
            "p4d-relay://v1?url=wss%3A%2F%2Frelay.example.com%2Fedge&token=tok_q",
        )
        .unwrap();
        assert_eq!(parsed_q.relay_url, "wss://relay.example.com/edge");
        assert_eq!(parsed_q.token, "tok_q");
    }

    #[test]
    fn wo_156_relay_connection_link_whitespace_missing_fields_and_scheme_boundaries() {
        // Surrounding whitespace trimmed cleanly.
        let trimmed =
            parse_relay_connection_link("  \r\n\t p4d-relay://relay.example.com?token=tok_ok \n ")
                .unwrap();
        assert_eq!(trimmed.relay_url, "wss://relay.example.com");
        assert_eq!(trimmed.token, "tok_ok");

        // Case-insensitive scheme accepted (both new and legacy).
        let upper = parse_relay_connection_link("P4D-RELAY://RELAY.EXAMPLE.COM?token=tok_up").unwrap();
        assert_eq!(upper.relay_url, "wss://relay.example.com");
        assert_eq!(upper.token, "tok_up");
        let upper_legacy = parse_relay_connection_link("SBRELAY://RELAY.EXAMPLE.COM?token=tok_up").unwrap();
        assert_eq!(upper_legacy.relay_url, "wss://relay.example.com");

        // Internal whitespace rejected.
        assert!(parse_relay_connection_link("p4d-relay://relay.example.com?token=tok bad").is_err());
        assert!(parse_relay_connection_link("p4d-relay://relay.example.com?token=tok%20bad").is_err());

        // Empty / whitespace-only rejected.
        assert_eq!(parse_relay_connection_link(""), Err(RelayLinkParseError::Empty));
        assert_eq!(
            parse_relay_connection_link("   \t\r\n  "),
            Err(RelayLinkParseError::Empty)
        );

        // Invalid schemes rejected with InvalidScheme.
        for bad in [
            "wss://relay.example.com?token=abc",
            "https://relay.example.com?token=abc",
            "http://relay.example.com?token=abc",
            "kettu://relay.example.com?token=abc",
            "p4d-relay:relay.example.com?token=abc",
            "relay.example.com?token=abc",
        ] {
            assert!(
                matches!(
                    parse_relay_connection_link(bad),
                    Err(RelayLinkParseError::InvalidScheme(_))
                ),
                "expected InvalidScheme for '{bad}'"
            );
        }

        // Missing token rejected.
        for no_tok in [
            "p4d-relay://relay.example.com",
            "p4d-relay://relay.example.com?",
            "p4d-relay://relay.example.com?tls=1",
            "p4d-relay://relay.example.com?token=",
            "p4d-relay://relay.example.com?token=%20",
        ] {
            assert_eq!(
                parse_relay_connection_link(no_tok),
                Err(RelayLinkParseError::MissingToken),
                "expected MissingToken for '{no_tok}'"
            );
        }

        // Missing address rejected.
        for no_addr in [
            "p4d-relay://?token=abc",
            "p4d-relay:///?token=abc",
            "p4d-relay://:443?token=abc",
            "p4d-relay://v1?url=&token=abc",
        ] {
            assert_eq!(
                parse_relay_connection_link(no_addr),
                Err(RelayLinkParseError::MissingAddress),
                "expected MissingAddress for '{no_addr}'"
            );
        }

        // Non-loopback plaintext, port 0, duplicate params, bad percent-encoding rejected.
        assert!(parse_relay_connection_link("p4d-relay://relay.example.com?token=abc&tls=0").is_err());
        assert!(parse_relay_connection_link("p4d-relay://relay.example.com:0?token=abc").is_err());
        assert!(parse_relay_connection_link("p4d-relay://relay.example.com?token=a&token=b").is_err());
        assert!(parse_relay_connection_link("p4d-relay://relay.example.com?token=%ZZ").is_err());

        // Debug must never leak plaintext token.
        let dbg = format!("{trimmed:?}");
        assert!(!dbg.contains("tok_ok"));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn wo_156_rejects_non_ascii_and_chinese_inputs_without_panicking() {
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
                parse_relay_connection_link(raw).is_err(),
                "non-ASCII input '{raw}' must return Err without panicking"
            );
        }
        assert!(format_relay_connection_link("中中中中", "tok_ok").is_err());
        assert!(format_relay_connection_link("wss://中文.example.com", "tok_ok").is_err());
        assert!(format_relay_connection_link("wss://relay.example.com", "中文令牌").is_err());
    }

    #[test]
    fn wo_156_consistent_host_validation_and_trailing_dot_canonicalization() {
        // Invalid hostname chars (`_`) must be rejected consistently across format & url= & authority paths.
        assert!(format_relay_connection_link("wss://bad_host", "tok_1").is_err());
        assert!(
            parse_relay_connection_link("p4d-relay://v1?url=wss%3A%2F%2Fbad_host&token=tok_1")
                .is_err()
        );
        assert!(parse_relay_connection_link("p4d-relay://bad_host?token=tok_1").is_err());

        // Trailing FQDN dot canonicalizes identically to `workbench-relay` (`wss://relay.example.com`).
        let parsed = parse_relay_connection_link("p4d-relay://Relay.Example.COM.?token=tok_dot")
            .expect("trailing dot FQDN should normalize cleanly");
        assert_eq!(parsed.relay_url, "wss://relay.example.com");
        assert_eq!(parsed.token, "tok_dot");

        let parsed_q = parse_relay_connection_link(
            "p4d-relay://v1?url=wss%3A%2F%2Frelay.example.com.%2Fedge%2F&token=tok_dot",
        )
        .unwrap();
        assert_eq!(parsed_q.relay_url, "wss://relay.example.com/edge");

        let formatted =
            format_relay_connection_link("WSS://Relay.Example.COM./", "tok_dot").unwrap();
        assert_eq!(formatted, "p4d-relay://relay.example.com?token=tok_dot");

        let parsed_upper_q = parse_relay_connection_link(
            "p4d-relay://v1?url=HTTPS%3A%2F%2FRelay.Example.COM.%2Fedge&token=tok_dot",
        )
        .unwrap();
        assert_eq!(parsed_upper_q.relay_url, "wss://relay.example.com/edge");
    }
}
