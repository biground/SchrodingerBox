use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use workbench_relay::{
    RelayConfig, RelayError, RelayServer, RelayTlsMode, default_burst_bytes, format_relay_link,
    generate_random_relay_token, load_server_config_from_pem_files, parse_relay_link,
};

struct CliArgs {
    listen: SocketAddr,
    relay_host: Option<String>,
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
    allow_plaintext_ws_for_test: bool,
    auth_token: Option<String>,
    auth_token_file: Option<PathBuf>,
    require_dial_auth: bool,
    max_global_conns: usize,
    max_tunnels_per_slot: usize,
    max_frame_bytes: usize,
    backpressure_queue_depth: usize,
    rate_limit_bytes_per_sec: u64,
    rate_limit_burst_bytes: Option<u64>,
    idle_timeout_secs: u64,
    register_timeout_secs: u64,
    tunnel_attach_timeout_secs: u64,
    heartbeat_interval_secs: u64,
    ready_file: Option<PathBuf>,
    show_help: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 443)),
            relay_host: None,
            tls_cert: None,
            tls_key: None,
            allow_plaintext_ws_for_test: false,
            auth_token: None,
            auth_token_file: None,
            require_dial_auth: false,
            max_global_conns: RelayConfig::DEFAULT_MAX_GLOBAL_CONNS,
            max_tunnels_per_slot: RelayConfig::DEFAULT_MAX_TUNNELS_PER_SLOT,
            max_frame_bytes: RelayConfig::DEFAULT_MAX_FRAME_BYTES,
            backpressure_queue_depth: RelayConfig::DEFAULT_BACKPRESSURE_QUEUE_DEPTH,
            rate_limit_bytes_per_sec: RelayConfig::DEFAULT_RATE_LIMIT_BYTES_PER_SEC,
            rate_limit_burst_bytes: None,
            idle_timeout_secs: RelayConfig::DEFAULT_IDLE_TIMEOUT_SECS,
            register_timeout_secs: RelayConfig::DEFAULT_REGISTER_TIMEOUT_SECS,
            tunnel_attach_timeout_secs: RelayConfig::DEFAULT_TUNNEL_ATTACH_TIMEOUT_SECS,
            heartbeat_interval_secs: RelayConfig::DEFAULT_HEARTBEAT_INTERVAL_SECS,
            ready_file: None,
            show_help: false,
        }
    }
}

impl CliArgs {
    fn from_env() -> Result<Self, RelayError> {
        Self::from_env_with(non_empty_env)
    }

    fn from_env_with<F>(env_lookup: F) -> Result<Self, RelayError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let lookup = |suffix: &str| -> Option<String> {
            env_lookup(&format!("P4D_RELAY_{suffix}"))
                .or_else(|| env_lookup(&format!("SB_RELAY_{suffix}")))
        };
        let mut args = Self::default();
        if let Some(v) = lookup("LISTEN") {
            args.listen = v
                .parse()
                .map_err(|err| RelayError::Config(format!("invalid P4D_RELAY_LISTEN '{v}': {err}")))?;
        }
        if let Some(v) = lookup("HOST") {
            args.relay_host = Some(v);
        }
        if let Some(v) = lookup("TLS_CERT") {
            args.tls_cert = Some(PathBuf::from(v));
        }
        if let Some(v) = lookup("TLS_KEY") {
            args.tls_key = Some(PathBuf::from(v));
        }
        if let Some(v) = lookup("ALLOW_PLAINTEXT_WS") {
            args.allow_plaintext_ws_for_test = parse_bool_env("P4D_RELAY_ALLOW_PLAINTEXT_WS", &v)?;
        }
        if let Some(v) = lookup("AUTH_TOKEN") {
            args.auth_token = Some(v);
        }
        if let Some(v) = lookup("AUTH_TOKEN_FILE") {
            args.auth_token_file = Some(PathBuf::from(v));
        }
        if let Some(v) = lookup("REQUIRE_DIAL_AUTH") {
            args.require_dial_auth = parse_bool_env("P4D_RELAY_REQUIRE_DIAL_AUTH", &v)?;
        }
        if let Some(v) = lookup("MAX_GLOBAL_CONNS") {
            args.max_global_conns = parse_env_num("P4D_RELAY_MAX_GLOBAL_CONNS", &v)?;
        }
        if let Some(v) = lookup("MAX_TUNNELS_PER_SLOT") {
            args.max_tunnels_per_slot = parse_env_num("P4D_RELAY_MAX_TUNNELS_PER_SLOT", &v)?;
        }
        if let Some(v) = lookup("MAX_FRAME_BYTES") {
            args.max_frame_bytes = parse_env_num("P4D_RELAY_MAX_FRAME_BYTES", &v)?;
        }
        if let Some(v) = lookup("BACKPRESSURE_QUEUE_DEPTH") {
            args.backpressure_queue_depth = parse_env_num("P4D_RELAY_BACKPRESSURE_QUEUE_DEPTH", &v)?;
        }
        if let Some(v) = lookup("RATE_LIMIT_BYTES_PER_SEC") {
            args.rate_limit_bytes_per_sec = parse_env_num("P4D_RELAY_RATE_LIMIT_BYTES_PER_SEC", &v)?;
        }
        if let Some(v) = lookup("RATE_LIMIT_BURST_BYTES") {
            args.rate_limit_burst_bytes =
                Some(parse_env_num("P4D_RELAY_RATE_LIMIT_BURST_BYTES", &v)?);
        }
        if let Some(v) = lookup("IDLE_TIMEOUT_SECS") {
            args.idle_timeout_secs = parse_env_num("P4D_RELAY_IDLE_TIMEOUT_SECS", &v)?;
        }
        if let Some(v) = lookup("REGISTER_TIMEOUT_SECS") {
            args.register_timeout_secs = parse_env_num("P4D_RELAY_REGISTER_TIMEOUT_SECS", &v)?;
        }
        if let Some(v) = lookup("TUNNEL_ATTACH_TIMEOUT_SECS") {
            args.tunnel_attach_timeout_secs =
                parse_env_num("P4D_RELAY_TUNNEL_ATTACH_TIMEOUT_SECS", &v)?;
        }
        if let Some(v) = lookup("HEARTBEAT_INTERVAL_SECS") {
            args.heartbeat_interval_secs = parse_env_num("P4D_RELAY_HEARTBEAT_INTERVAL_SECS", &v)?;
        }
        if let Some(v) = lookup("READY_FILE") {
            args.ready_file = Some(PathBuf::from(v));
        }
        Ok(args)
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_bool_env(name: &str, raw: &str) -> Result<bool, RelayError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(RelayError::Config(format!(
            "invalid boolean value '{other}' for {name}"
        ))),
    }
}

fn parse_env_num<T>(name: &str, raw: &str) -> Result<T, RelayError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    raw.trim()
        .parse::<T>()
        .map_err(|err| RelayError::Config(format!("invalid {name} '{raw}': {err}")))
}

fn usage_text() -> &'static str {
    "\
p4d-relay - minimal cross-platform opaque WSS relay server

USAGE:
    p4d-relay [OPTIONS]
    p4d-relay serve [OPTIONS]
    p4d-relay link [LINK_OPTIONS]
    p4d-relay generate-token
    p4d-relay healthcheck [--addr <ADDR>] [--timeout-secs <N>]

SUBCOMMANDS:
    serve                               Run the relay server (default when omitted)
    link                                Print a standard p4d-relay:// connection link for desktop import
    generate-token                      Generate a 256-bit random URL-safe auth token
    healthcheck                         Verify local TCP readiness of a running p4d-relay instance

OPTIONS (also configurable via P4D_RELAY_* or legacy SB_RELAY_* environment variables):
    --listen <ADDR>                     Bind address (default: 0.0.0.0:443, env: P4D_RELAY_LISTEN)
    --relay-host <HOSTNAME>             Canonical relay hostname bound into Ed25519 signatures (env: P4D_RELAY_HOST)
    --tls-cert <PEM_PATH>               Server TLS certificate chain PEM for WSS (env: P4D_RELAY_TLS_CERT)
    --tls-key <PEM_PATH>                Server TLS private key PEM for WSS (env: P4D_RELAY_TLS_KEY)
    --allow-plaintext-ws-for-test       Allow plaintext WS without TLS (local/loopback reverse proxy only)
    --auth-token <TOKEN>                Pre-shared access token guarding /register (env: P4D_RELAY_AUTH_TOKEN)
    --auth-token-file <PATH>            Read pre-shared access token from file (env: P4D_RELAY_AUTH_TOKEN_FILE)
    --require-dial-auth                 Also require auth token on /dial requests (env: P4D_RELAY_REQUIRE_DIAL_AUTH)
    --max-global-conns <N>              Global concurrent WebSocket connection limit (default: 1024)
    --max-tunnels-per-slot <N>          Max concurrent tunnels per registered slot (default: 32)
    --max-frame-bytes <N>               Max binary frame size in bytes (default: 262144)
    --backpressure-queue-depth <N>      Bounded per-direction frame queue depth (default: 16)
    --rate-limit-bytes-per-sec <N>      Per-slot bandwidth cap in bytes/sec, 0=unlimited (default: 10485760)
    --rate-limit-burst-bytes <N>        Token bucket burst bytes (default: auto)
    --idle-timeout-secs <N>             Idle timeout in seconds for slots/tunnels (default: 120)
    --register-timeout-secs <N>         Ed25519 challenge-response timeout in seconds (default: 10)
    --tunnel-attach-timeout-secs <N>    Host tunnel attach timeout in seconds (default: 10)
    --heartbeat-interval-secs <N>       Control WebSocket ping interval in seconds (default: 25)
    --ready-file <PATH>                 Write bound socket address once listening
    -h, --help                          Show this help message"
}

fn link_usage_text() -> &'static str {
    "\
p4d-relay link - print a self-hosted relay connection link (p4d-relay://...)

USAGE:
    p4d-relay link [OPTIONS]

OPTIONS:
    --url <WSS_URL>             Public relay URL, e.g. wss://relay.example.com (env: P4D_RELAY_PUBLIC_URL)
    --relay-host <HOSTNAME>     Public relay hostname if --url is omitted (env: P4D_RELAY_HOST)
    --port <PORT>               Public port when building from --relay-host (env: P4D_RELAY_PUBLIC_PORT, default: 443)
    --path <PATH>               Optional URL path prefix, e.g. /ws (env: P4D_RELAY_PUBLIC_PATH)
    --plaintext-ws              Build loopback ws:// link (sets tls=0; loopback hosts only)
    --token <TOKEN>             Access token to embed in the link (env: P4D_RELAY_AUTH_TOKEN)
    --token-file <PATH>         Read access token from a file (env: P4D_RELAY_AUTH_TOKEN_FILE)
    --env-file <PATH>           Load defaults from a KEY=VALUE env file (e.g. /etc/p4d-relay/relay.env)
    --json                      Output compact JSON {link, relay_url, token} instead of raw URI
    -h, --help                  Show this help message"
}

fn parse_args_from_base<I>(mut args: CliArgs, iter: I) -> Result<CliArgs, RelayError>
where
    I: IntoIterator<Item = String>,
{
    let mut it = iter.into_iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "-h" | "--help" => {
                args.show_help = true;
                return Ok(args);
            }
            "--allow-plaintext-ws-for-test" => args.allow_plaintext_ws_for_test = true,
            "--require-dial-auth" => args.require_dial_auth = true,
            "--listen" => {
                let val = next_val(&mut it, "--listen")?;
                args.listen = val
                    .parse()
                    .map_err(|err| RelayError::Config(format!("invalid --listen '{val}': {err}")))?;
            }
            "--relay-host" => args.relay_host = Some(next_val(&mut it, "--relay-host")?),
            "--tls-cert" => args.tls_cert = Some(PathBuf::from(next_val(&mut it, "--tls-cert")?)),
            "--tls-key" => args.tls_key = Some(PathBuf::from(next_val(&mut it, "--tls-key")?)),
            "--auth-token" => {
                args.auth_token = Some(next_val(&mut it, "--auth-token")?);
                args.auth_token_file = None;
            }
            "--auth-token-file" => {
                args.auth_token_file = Some(PathBuf::from(next_val(&mut it, "--auth-token-file")?));
                args.auth_token = None;
            }
            "--ready-file" => {
                args.ready_file = Some(PathBuf::from(next_val(&mut it, "--ready-file")?))
            }
            "--max-global-conns" => {
                args.max_global_conns = parse_num(&mut it, "--max-global-conns")?;
            }
            "--max-tunnels-per-slot" => {
                args.max_tunnels_per_slot = parse_num(&mut it, "--max-tunnels-per-slot")?;
            }
            "--max-frame-bytes" => {
                args.max_frame_bytes = parse_num(&mut it, "--max-frame-bytes")?;
            }
            "--backpressure-queue-depth" => {
                args.backpressure_queue_depth = parse_num(&mut it, "--backpressure-queue-depth")?;
            }
            "--rate-limit-bytes-per-sec" => {
                args.rate_limit_bytes_per_sec = parse_num(&mut it, "--rate-limit-bytes-per-sec")?;
            }
            "--rate-limit-burst-bytes" => {
                args.rate_limit_burst_bytes = Some(parse_num(&mut it, "--rate-limit-burst-bytes")?);
            }
            "--idle-timeout-secs" => {
                args.idle_timeout_secs = parse_num(&mut it, "--idle-timeout-secs")?;
            }
            "--register-timeout-secs" => {
                args.register_timeout_secs = parse_num(&mut it, "--register-timeout-secs")?;
            }
            "--tunnel-attach-timeout-secs" => {
                args.tunnel_attach_timeout_secs =
                    parse_num(&mut it, "--tunnel-attach-timeout-secs")?;
            }
            "--heartbeat-interval-secs" => {
                args.heartbeat_interval_secs = parse_num(&mut it, "--heartbeat-interval-secs")?;
            }
            other => {
                return Err(RelayError::Config(format!(
                    "unknown argument '{other}' (use --help for usage)"
                )));
            }
        }
    }
    Ok(args)
}

fn next_val<I>(it: &mut I, flag: &str) -> Result<String, RelayError>
where
    I: Iterator<Item = String>,
{
    it.next()
        .ok_or_else(|| RelayError::Config(format!("missing value for {flag}")))
}

fn parse_num<T, I>(it: &mut I, flag: &str) -> Result<T, RelayError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
    I: Iterator<Item = String>,
{
    let raw = next_val(it, flag)?;
    raw.parse::<T>()
        .map_err(|err| RelayError::Config(format!("invalid {flag} '{raw}': {err}")))
}

fn build_config(args: CliArgs) -> Result<RelayConfig, RelayError> {
    let tls = match (args.tls_cert, args.tls_key, args.allow_plaintext_ws_for_test) {
        (Some(cert), Some(key), false) => {
            RelayTlsMode::Rustls(load_server_config_from_pem_files(&cert, &key)?)
        }
        (None, None, true) => RelayTlsMode::PlaintextForTest,
        (Some(_), Some(_), true) => {
            return Err(RelayError::Config(
                "cannot combine --tls-cert/--tls-key with --allow-plaintext-ws-for-test".into(),
            ));
        }
        (Some(_), None, _) | (None, Some(_), _) => {
            return Err(RelayError::Config(
                "both --tls-cert and --tls-key must be provided together".into(),
            ));
        }
        (None, None, false) => {
            return Err(RelayError::Config(
                "TLS is required: provide --tls-cert and --tls-key (or --allow-plaintext-ws-for-test for local tests)".into(),
            ));
        }
    };

    let relay_host = match args.relay_host {
        Some(h) => h,
        None if matches!(tls, RelayTlsMode::PlaintextForTest) => "localhost".to_string(),
        None => {
            return Err(RelayError::Config(
                "--relay-host <hostname> is required when running with TLS".into(),
            ));
        }
    };

    let auth_token = match (args.auth_token, args.auth_token_file) {
        (Some(_), Some(_)) => {
            return Err(RelayError::Config(
                "cannot combine --auth-token and --auth-token-file".into(),
            ));
        }
        (Some(tok), None) => Some(tok),
        (None, Some(path)) => {
            let content = std::fs::read_to_string(&path).map_err(|err| {
                RelayError::Config(format!(
                    "failed to read --auth-token-file '{}': {err}",
                    path.display()
                ))
            })?;
            Some(content)
        }
        (None, None) => None,
    };

    let mut cfg = RelayConfig::new(args.listen, relay_host, tls);
    cfg.auth_token = auth_token;
    cfg.require_dial_auth = args.require_dial_auth;
    cfg.max_global_conns = args.max_global_conns;
    cfg.max_tunnels_per_slot = args.max_tunnels_per_slot;
    cfg.max_frame_bytes = args.max_frame_bytes;
    cfg.backpressure_queue_depth = args.backpressure_queue_depth;
    cfg.rate_limit_bytes_per_sec = args.rate_limit_bytes_per_sec;
    cfg.rate_limit_burst_bytes = args
        .rate_limit_burst_bytes
        .unwrap_or_else(|| default_burst_bytes(args.rate_limit_bytes_per_sec, args.max_frame_bytes));
    cfg.idle_timeout = Duration::from_secs(args.idle_timeout_secs);
    cfg.register_timeout = Duration::from_secs(args.register_timeout_secs);
    cfg.tunnel_attach_timeout = Duration::from_secs(args.tunnel_attach_timeout_secs);
    cfg.heartbeat_interval = Duration::from_secs(args.heartbeat_interval_secs);
    cfg.ready_file = args.ready_file;
    cfg.validate()?;
    Ok(cfg)
}

#[derive(Default)]
struct LinkCliArgs {
    url: Option<String>,
    relay_host: Option<String>,
    port: Option<u16>,
    path: Option<String>,
    plaintext_ws: bool,
    token: Option<String>,
    token_file: Option<PathBuf>,
    env_file: Option<PathBuf>,
    json: bool,
    show_help: bool,
}

fn parse_link_args<I>(iter: I) -> Result<LinkCliArgs, RelayError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = LinkCliArgs::default();
    let mut it = iter.into_iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "-h" | "--help" => {
                args.show_help = true;
                return Ok(args);
            }
            "--url" => args.url = Some(next_val(&mut it, "--url")?),
            "--relay-host" => args.relay_host = Some(next_val(&mut it, "--relay-host")?),
            "--port" => args.port = Some(parse_num(&mut it, "--port")?),
            "--path" => args.path = Some(next_val(&mut it, "--path")?),
            "--plaintext-ws" => args.plaintext_ws = true,
            "--token" => {
                args.token = Some(next_val(&mut it, "--token")?);
                args.token_file = None;
            }
            "--token-file" => {
                args.token_file = Some(PathBuf::from(next_val(&mut it, "--token-file")?));
                args.token = None;
            }
            "--env-file" => {
                args.env_file = Some(PathBuf::from(next_val(&mut it, "--env-file")?));
            }
            "--json" => args.json = true,
            other => {
                return Err(RelayError::Config(format!(
                    "unknown argument for 'link': '{other}' (use 'p4d-relay link --help')"
                )));
            }
        }
    }
    Ok(args)
}

fn parse_env_file_contents(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").map(str::trim).unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let val = v.trim();
        let unquoted = if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            &val[1..val.len() - 1]
        } else {
            val
        };
        map.insert(key.to_string(), unquoted.trim().to_string());
    }
    map
}

fn render_link_output<F>(args: LinkCliArgs, env_lookup: F) -> Result<String, RelayError>
where
    F: Fn(&str) -> Option<String>,
{
    let file_env = if let Some(ref path) = args.env_file {
        let content = std::fs::read_to_string(path).map_err(|err| {
            RelayError::Config(format!(
                "failed to read --env-file '{}': {err}",
                path.display()
            ))
        })?;
        parse_env_file_contents(&content)
    } else {
        BTreeMap::new()
    };

    let lookup_key = |key: &str| -> Option<String> {
        file_env
            .get(key)
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| env_lookup(key).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
    };
    let lookup = |suffix: &str| -> Option<String> {
        lookup_key(&format!("P4D_RELAY_{suffix}"))
            .or_else(|| lookup_key(&format!("SB_RELAY_{suffix}")))
    };

    let token = if let Some(tok) = args.token {
        tok
    } else if let Some(path) = args.token_file {
        std::fs::read_to_string(&path).map_err(|err| {
            RelayError::Config(format!(
                "failed to read --token-file '{}': {err}",
                path.display()
            ))
        })?
    } else if let Some(tok) = lookup("AUTH_TOKEN") {
        tok
    } else if let Some(path) = lookup("AUTH_TOKEN_FILE") {
        std::fs::read_to_string(&path).map_err(|err| {
            RelayError::Config(format!("failed to read P4D_RELAY_AUTH_TOKEN_FILE '{path}': {err}"))
        })?
    } else {
        return Err(RelayError::Config(
            "missing relay auth token: provide --token, --token-file, --env-file, or P4D_RELAY_AUTH_TOKEN".into(),
        ));
    };

    let has_explicit_endpoint_parts = args.relay_host.is_some()
        || args.port.is_some()
        || args.path.is_some()
        || args.plaintext_ws;
    if args.url.is_some() && has_explicit_endpoint_parts {
        return Err(RelayError::Config(
            "cannot combine --url with --relay-host/--port/--path/--plaintext-ws".into(),
        ));
    }

    let raw_url = if let Some(url) = args.url {
        url
    } else if !has_explicit_endpoint_parts
        && let Some(env_public_url) = lookup("PUBLIC_URL")
    {
        env_public_url
    } else {
        let host = args
            .relay_host
            .or_else(|| lookup("HOST"))
            .ok_or_else(|| {
                RelayError::Config(
                    "missing relay address: provide --url, --relay-host, --env-file, or P4D_RELAY_HOST".into(),
                )
            })?;
        let host = host.trim();
        let port = match args.port {
            Some(p) => Some(p),
            None => match lookup("PUBLIC_PORT") {
                Some(raw_port) => Some(parse_env_num("P4D_RELAY_PUBLIC_PORT", &raw_port)?),
                None => None,
            },
        };
        let path = args
            .path
            .or_else(|| lookup("PUBLIC_PATH"))
            .unwrap_or_default();
        let scheme = if args.plaintext_ws { "ws" } else { "wss" };
        let host_disp = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let port_disp = port.map(|p| format!(":{p}")).unwrap_or_default();
        let path_trimmed = path.trim();
        let path_disp = if path_trimmed.is_empty() {
            String::new()
        } else if path_trimmed.starts_with('/') {
            path_trimmed.to_string()
        } else {
            format!("/{path_trimmed}")
        };
        format!("{scheme}://{host_disp}{port_disp}{path_disp}")
    };

    let uri = format_relay_link(&raw_url, &token)
        .map_err(|err| RelayError::Config(err.to_string()))?;
    let parsed = parse_relay_link(&uri)
        .map_err(|err| RelayError::Config(err.to_string()))?;

    if args.json {
        serde_json::to_string(&serde_json::json!({
            "link": uri,
            "relay_url": parsed.relay_url,
            "token": parsed.token,
        }))
        .map_err(|err| RelayError::Config(format!("failed to serialize link JSON: {err}")))
    } else {
        Ok(uri)
    }
}

fn run_link_command(raw_args: &[String]) -> ExitCode {
    let args = match parse_link_args(raw_args.iter().cloned()) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    if args.show_help {
        println!("{}", link_usage_text());
        return ExitCode::SUCCESS;
    }
    match render_link_output(args, non_empty_env) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(2)
        }
    }
}

fn run_generate_token_command(raw_args: &[String]) -> ExitCode {
    if raw_args.iter().any(|a| a == "-h" || a == "--help") {
        println!("USAGE:\n    p4d-relay generate-token\n\nGenerates a 256-bit random URL-safe access token.");
        return ExitCode::SUCCESS;
    }
    if !raw_args.is_empty() {
        eprintln!("error: unexpected arguments for 'generate-token'");
        return ExitCode::from(2);
    }
    match generate_random_relay_token() {
        Ok(tok) => {
            println!("{tok}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn derive_loopback_probe_addr(listen: SocketAddr) -> SocketAddr {
    match listen {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            SocketAddr::from(([127, 0, 0, 1], v4.port()))
        }
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], v6.port()))
        }
        other => other,
    }
}

fn parse_healthcheck_args<I, F>(iter: I, env_lookup: F) -> Result<(SocketAddr, Duration, bool), RelayError>
where
    I: IntoIterator<Item = String>,
    F: Fn(&str) -> Option<String>,
{
    let mut addr: Option<SocketAddr> = None;
    let mut timeout_secs: u64 = 3;
    let mut it = iter.into_iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "-h" | "--help" => {
                return Ok((
                    SocketAddr::from(([127, 0, 0, 1], 443)),
                    Duration::from_secs(timeout_secs),
                    true,
                ));
            }
            "--addr" => {
                let raw = next_val(&mut it, "--addr")?;
                let parsed: SocketAddr = raw.parse().map_err(|err| {
                    RelayError::Config(format!("invalid --addr '{raw}': {err}"))
                })?;
                addr = Some(derive_loopback_probe_addr(parsed));
            }
            "--timeout-secs" => {
                timeout_secs = parse_num(&mut it, "--timeout-secs")?;
                if timeout_secs == 0 {
                    return Err(RelayError::Config("--timeout-secs must be >= 1".into()));
                }
            }
            other => {
                return Err(RelayError::Config(format!(
                    "unknown argument for 'healthcheck': '{other}'"
                )));
            }
        }
    }

    let resolved = match addr {
        Some(a) => a,
        None => {
            let env_raw = env_lookup("P4D_RELAY_HEALTHCHECK_ADDR")
                .or_else(|| env_lookup("SB_RELAY_HEALTHCHECK_ADDR"))
                .or_else(|| env_lookup("P4D_RELAY_LISTEN"))
                .or_else(|| env_lookup("SB_RELAY_LISTEN"));
            if let Some(raw) = env_raw {
                let parsed: SocketAddr = raw.parse().map_err(|err| {
                    RelayError::Config(format!("invalid relay listen/healthcheck addr '{raw}': {err}"))
                })?;
                derive_loopback_probe_addr(parsed)
            } else {
                SocketAddr::from(([127, 0, 0, 1], 443))
            }
        }
    };

    Ok((resolved, Duration::from_secs(timeout_secs), false))
}

fn run_healthcheck_command(raw_args: &[String]) -> ExitCode {
    let (addr, timeout, show_help) = match parse_healthcheck_args(raw_args.iter().cloned(), non_empty_env) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    if show_help {
        println!(
            "USAGE:\n    p4d-relay healthcheck [--addr <HOST:PORT>] [--timeout-secs <N>]\n\nChecks local TCP reachability of p4d-relay (defaults to loopback of P4D_RELAY_LISTEN or 127.0.0.1:443)."
        );
        return ExitCode::SUCCESS;
    }
    match TcpStream::connect_timeout(&addr, timeout) {
        Ok(_stream) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("healthcheck failed for {addr}: {err}");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = raw_args.first().map(String::as_str) {
        match first {
            "link" => return run_link_command(&raw_args[1..]),
            "generate-token" => return run_generate_token_command(&raw_args[1..]),
            "healthcheck" => return run_healthcheck_command(&raw_args[1..]),
            _ => {}
        }
    }

    let server_args = if raw_args.first().map(String::as_str) == Some("serve") {
        &raw_args[1..]
    } else {
        &raw_args[..]
    };

    if server_args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", usage_text());
        return ExitCode::SUCCESS;
    }

    let base = match CliArgs::from_env() {
        Ok(b) => b,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    let args = match parse_args_from_base(base, server_args.iter().cloned()) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    if args.show_help {
        println!("{}", usage_text());
        return ExitCode::SUCCESS;
    }

    let config = match build_config(args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    let mode_label = match config.tls {
        RelayTlsMode::Rustls(_) => "wss",
        RelayTlsMode::PlaintextForTest => "ws-plaintext-test",
    };
    let auth_label = if config.auth_token.is_some() {
        "enabled"
    } else {
        "disabled"
    };

    let handle = match RelayServer::spawn(config).await {
        Ok(h) => h,
        Err(err) => {
            eprintln!("error: failed to start p4d-relay: {err}");
            return ExitCode::FAILURE;
        }
    };

    eprintln!(
        "p4d-relay listening on {} (mode={}, relay_host={}, auth_token={})",
        handle.local_addr(),
        mode_label,
        handle.relay_host(),
        auth_label
    );

    if let Err(err) = tokio::signal::ctrl_c().await {
        eprintln!("warning: ctrl_c handler error: {err}");
    }
    handle.shutdown().await;
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args<I>(iter: I) -> Result<CliArgs, RelayError>
    where
        I: IntoIterator<Item = String>,
    {
        parse_args_from_base(CliArgs::default(), iter)
    }

    #[test]
    fn cli_requires_tls_unless_plaintext_test_flag_is_explicit() {
        let args = parse_args(vec!["--listen".into(), "127.0.0.1:0".into()]).unwrap();
        assert!(build_config(args).is_err());

        let args = parse_args(vec![
            "--listen".into(),
            "127.0.0.1:0".into(),
            "--relay-host".into(),
            "relay.local".into(),
            "--allow-plaintext-ws-for-test".into(),
            "--auth-token".into(),
            "tok_secret_123".into(),
            "--require-dial-auth".into(),
            "--max-global-conns".into(),
            "128".into(),
            "--max-tunnels-per-slot".into(),
            "8".into(),
            "--rate-limit-bytes-per-sec".into(),
            "524288".into(),
            "--idle-timeout-secs".into(),
            "30".into(),
        ])
        .unwrap();
        let cfg = build_config(args).unwrap();
        assert_eq!(cfg.relay_host, "relay.local");
        assert_eq!(cfg.auth_token.as_deref(), Some("tok_secret_123"));
        assert!(cfg.require_dial_auth);
        assert_eq!(cfg.max_global_conns, 128);
        assert_eq!(cfg.max_tunnels_per_slot, 8);
        assert_eq!(cfg.rate_limit_bytes_per_sec, 524_288);
        assert_eq!(cfg.idle_timeout, Duration::from_secs(30));
    }

    #[test]
    fn link_subcommand_formats_uri_json_and_reads_env_defaults() {
        let link_args = parse_link_args(vec![
            "--url".into(),
            "wss://Relay.Example.COM:8443/ws/".into(),
            "--token".into(),
            "tok_cli_123".into(),
        ])
        .unwrap();
        let out = render_link_output(link_args, |_| None).unwrap();
        assert_eq!(out, "p4d-relay://relay.example.com:8443/ws?token=tok_cli_123");

        // Build from --relay-host + --port + --path + --json.
        let json_args = parse_link_args(vec![
            "--relay-host".into(),
            "relay.example.com".into(),
            "--port".into(),
            "443".into(),
            "--path".into(),
            "edge".into(),
            "--token".into(),
            "tok_json_456".into(),
            "--json".into(),
        ])
        .unwrap();
        let json_out = render_link_output(json_args, |_| None).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(v["link"], "p4d-relay://relay.example.com/edge?token=tok_json_456");
        assert_eq!(v["relay_url"], "wss://relay.example.com/edge");
        assert_eq!(v["token"], "tok_json_456");

        // Reads P4D_RELAY_HOST + P4D_RELAY_AUTH_TOKEN (and falls back to legacy SB_RELAY_*).
        let env_args = parse_link_args(Vec::<String>::new()).unwrap();
        let env_out = render_link_output(env_args, |key| match key {
            "P4D_RELAY_HOST" => Some("relay.env.example".into()),
            "P4D_RELAY_AUTH_TOKEN" => Some("tok_from_env".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(env_out, "p4d-relay://relay.env.example?token=tok_from_env");

        let legacy_env_args = parse_link_args(Vec::<String>::new()).unwrap();
        let legacy_env_out = render_link_output(legacy_env_args, |key| match key {
            "SB_RELAY_HOST" => Some("relay.legacy.example".into()),
            "SB_RELAY_AUTH_TOKEN" => Some("tok_legacy".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(legacy_env_out, "p4d-relay://relay.legacy.example?token=tok_legacy");

        // Missing token or missing host fails clearly.
        let missing_tok = parse_link_args(vec!["--url".into(), "wss://relay.example.com".into()]).unwrap();
        assert!(render_link_output(missing_tok, |_| None).is_err());

        let missing_host = parse_link_args(vec!["--token".into(), "tok_only".into()]).unwrap();
        assert!(render_link_output(missing_host, |_| None).is_err());
    }

    #[test]
    fn env_file_parser_and_healthcheck_loopback_derivation() {
        let parsed = parse_env_file_contents(
            "# comment\n\
             P4D_RELAY_HOST=\"relay.vps.example\"\n\
             export P4D_RELAY_AUTH_TOKEN='tok_env_file_99'\n\
             P4D_RELAY_PUBLIC_PORT=8443\n",
        );
        assert_eq!(parsed.get("P4D_RELAY_HOST").map(String::as_str), Some("relay.vps.example"));
        assert_eq!(
            parsed.get("P4D_RELAY_AUTH_TOKEN").map(String::as_str),
            Some("tok_env_file_99")
        );
        assert_eq!(parsed.get("P4D_RELAY_PUBLIC_PORT").map(String::as_str), Some("8443"));

        let (addr, timeout, help) =
            parse_healthcheck_args(Vec::<String>::new(), |k| match k {
                "P4D_RELAY_LISTEN" => Some("0.0.0.0:8443".into()),
                _ => None,
            })
            .unwrap();
        assert!(!help);
        assert_eq!(addr, SocketAddr::from(([127, 0, 0, 1], 8443)));
        assert_eq!(timeout, Duration::from_secs(3));
    }

    #[test]
    fn explicit_link_flags_override_env_public_url_and_reverse_proxy_env_builds_cleanly() {
        // Explicit --relay-host/--port/--path must take precedence over P4D_RELAY_PUBLIC_URL.
        let override_args = parse_link_args(vec![
            "--relay-host".into(),
            "override.example.com".into(),
            "--port".into(),
            "9443".into(),
            "--path".into(),
            "/custom".into(),
        ])
        .unwrap();
        let out = render_link_output(override_args, |key| match key {
            "P4D_RELAY_PUBLIC_URL" => Some("wss://stale.example.com".into()),
            "P4D_RELAY_AUTH_TOKEN" => Some("tok_override_1".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            out,
            "p4d-relay://override.example.com:9443/custom?token=tok_override_1"
        );

        // Combining --url with --relay-host/--port must fail clearly.
        let conflicting = parse_link_args(vec![
            "--url".into(),
            "wss://a.example.com".into(),
            "--relay-host".into(),
            "b.example.com".into(),
            "--token".into(),
            "tok_conflict".into(),
        ])
        .unwrap();
        assert!(render_link_output(conflicting, |_| None).is_err());

        // Docker Compose Mode B (reverse proxy): empty P4D_RELAY_TLS_CERT/KEY + ALLOW_PLAINTEXT_WS=1
        // must build a valid config without hitting the TLS+plaintext conflict error.
        let env_lookup = |key: &str| -> Option<String> {
            let raw = match key {
                "P4D_RELAY_LISTEN" => "127.0.0.1:8443",
                "P4D_RELAY_HOST" => "relay.proxy.example",
                "P4D_RELAY_AUTH_TOKEN" => "tok_proxy_mode_b",
                "P4D_RELAY_TLS_CERT" => "",
                "P4D_RELAY_TLS_KEY" => "",
                "P4D_RELAY_ALLOW_PLAINTEXT_WS" => "1",
                _ => return None,
            };
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let args = CliArgs::from_env_with(env_lookup).unwrap();
        let cfg = build_config(args).unwrap();
        assert!(matches!(cfg.tls, RelayTlsMode::PlaintextForTest));
        assert_eq!(cfg.listen_addr, SocketAddr::from(([127, 0, 0, 1], 8443)));
        assert_eq!(cfg.relay_host, "relay.proxy.example");
        assert_eq!(cfg.auth_token.as_deref(), Some("tok_proxy_mode_b"));
    }
}
