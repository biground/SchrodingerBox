#!/usr/bin/env bash
# Pocket4D 自建中继 (p4d-relay) Linux VPS systemd 一键安装 / 升级 / 卸载脚本
# License: MITNC-1.0 (Original implementation for Pocket4D)
#
# 用法示例：
#   安装（直接终止 TLS，监听 443）：
#     sudo bash scripts/install-relay.sh install \
#       --domain relay.example.com \
#       --tls-cert /etc/letsencrypt/live/relay.example.com/fullchain.pem \
#       --tls-key  /etc/letsencrypt/live/relay.example.com/privkey.pem
#
#   安装（前方由 Caddy / Nginx 终止 TLS，本机回环 127.0.0.1:8443）：
#     sudo bash scripts/install-relay.sh install --domain relay.example.com --reverse-proxy
#
#   升级（默认保留现有 Token 与配置；可用 --token 指定或 --rotate-token 轮换）：
#     sudo bash scripts/install-relay.sh upgrade [--token <TOKEN> | --rotate-token]
#
#   打印当前接入链接：
#     sudo bash scripts/install-relay.sh link
#
#   卸载（默认保留 /etc/p4d-relay 配置，加 --purge 彻底清理）：
#     sudo bash scripts/install-relay.sh uninstall [--purge]

set -euo pipefail

SERVICE_NAME="p4d-relay"
SERVICE_USER="p4drelay"
SERVICE_GROUP="p4drelay"
BIN_PATH="/usr/local/bin/p4d-relay"
CONFIG_DIR="/etc/p4d-relay"
ENV_FILE="${CONFIG_DIR}/relay.env"
DATA_DIR="/var/lib/p4d-relay"
UNIT_FILE="/etc/systemd/system/${SERVICE_NAME}.service"
DEFAULT_REPO="biground/SchrodingerBox"

# Runtime options
ACTION=""
DOMAIN=""
PUBLIC_URL=""
LISTEN_ADDR=""
TLS_CERT=""
TLS_KEY=""
REVERSE_PROXY=0
AUTH_TOKEN=""
ROTATE_TOKEN=0
REQUIRE_DIAL_AUTH=0
LOCAL_BINARY=""
FROM_SOURCE=0
RELEASE_VERSION="latest"
GITHUB_REPO="${P4D_RELAY_REPO:-${SB_RELAY_REPO:-${DEFAULT_REPO}}}"
NO_START=0
PURGE=0
ASSUME_YES=0

# Global EXIT cleanup registry (avoids Bash RETURN trap clobbering across nested functions).
CLEANUP_PATHS=()

register_cleanup() {
    CLEANUP_PATHS+=("$1")
}

cleanup_temp_paths() {
    if (( ${#CLEANUP_PATHS[@]} > 0 )); then
        local path
        for path in "${CLEANUP_PATHS[@]}"; do
            if [[ -n "${path}" && -e "${path}" ]]; then
                rm -rf -- "${path}"
            fi
        done
    fi
}

trap cleanup_temp_paths EXIT

log_info() {
    printf '[p4d-relay] %s\n' "$*"
}

log_warn() {
    printf '[p4d-relay] WARNING: %s\n' "$*" >&2
}

log_err() {
    printf '[p4d-relay] ERROR: %s\n' "$*" >&2
}

die() {
    log_err "$*"
    exit 1
}

usage() {
    cat <<'EOF'
Pocket4D p4d-relay Linux systemd 一键安装/升级/卸载脚本

用法:
  install-relay.sh [install|upgrade|uninstall|link|status] [选项]

子命令:
  install             安装 p4d-relay、生成随机鉴权 Token、配置 systemd 服务并打印 p4d-relay:// 链接（默认）
  upgrade             保留 /etc/p4d-relay/relay.env，仅更新二进制并重启服务，结束后打印链接
  uninstall           停止并禁用 systemd 服务、删除单元文件与二进制（加 --purge 同时删除配置与用户）
  link                直接打印当前服务器对应的 p4d-relay:// 接入链接
  status              查看 systemd 服务状态并执行本地 healthcheck

安装/升级选项:
  --domain <DOMAIN>        中继对外域名（必填，与客户端 wss://<DOMAIN> 一致）
  --public-url <WSS_URL>   覆盖公开接入地址（例如非 443 端口 wss://relay.example.com:8443）
  --listen <ADDR:PORT>     监听地址（直接 TLS 默认 0.0.0.0:443；--reverse-proxy 默认 127.0.0.1:8443）
  --tls-cert <PEM_PATH>    TLS 证书链路径（未指定时自动探测 /etc/letsencrypt/live/<DOMAIN>/fullchain.pem）
  --tls-key <PEM_PATH>     TLS 私钥路径（未指定时自动探测 /etc/letsencrypt/live/<DOMAIN>/privkey.pem）
  --reverse-proxy          前方使用 Caddy/Nginx 终止 TLS，本机仅绑定回环明文 WS（严禁暴露 0.0.0.0）
  --token <TOKEN>          指定鉴权 Token（安装省略时自动生成 256-bit 随机值；升级传入时替换为指定值）
  --rotate-token           强制重新生成新的随机鉴权 Token（不可与 --token 同时使用）
  --require-dial-auth      同时要求 /dial 请求携带 Token（默认关闭以兼容移动端 p4dpair2 扫码）
  --binary <PATH>          使用本地已编译的 p4d-relay 二进制，不从 GitHub 下载
  --from-source            在当前仓库目录通过 cargo 编译 p4d-relay
  --version <TAG>          指定 GitHub Release 版本标签（默认 latest）
  --repo <OWNER/REPO>      自定义 GitHub 仓库（默认 biground/SchrodingerBox）
  --no-start               仅写入配置与 systemd 单元，暂不启动服务
  --purge                  仅用于 uninstall：连同 /etc/p4d-relay、/var/lib/p4d-relay 与系统用户一起删除
  -y, --yes                非交互模式，不弹出终端输入提示
  -h, --help               显示帮助信息
EOF
}

require_root() {
    if [[ "$(id -u)" -ne 0 ]]; then
        die "请使用 root 或 sudo 运行此脚本（例如：sudo bash $0 $*）"
    fi
}

require_linux_systemd() {
    if [[ "$(uname -s)" != "Linux" ]]; then
        die "此安装脚本仅支持 Linux（当前系统：$(uname -s)）"
    fi
    if ! command -v systemctl >/dev/null 2>&1; then
        die "未检测到 systemctl，请确认系统已启用 systemd（或改用 Docker 部署：crates/relay/docker-compose.yml）"
    fi
}

parse_args() {
    if (( $# > 0 )); then
        case "$1" in
            install|upgrade|uninstall|link|status)
                ACTION="$1"
                shift
                ;;
            -h|--help)
                usage
                exit 0
                ;;
        esac
    fi
    ACTION="${ACTION:-install}"

    while (( $# > 0 )); do
        case "$1" in
            --domain)
                [[ $# -ge 2 ]] || die "--domain 需要参数"
                DOMAIN="$2"
                shift 2
                ;;
            --public-url)
                [[ $# -ge 2 ]] || die "--public-url 需要参数"
                PUBLIC_URL="$2"
                shift 2
                ;;
            --listen)
                [[ $# -ge 2 ]] || die "--listen 需要参数"
                LISTEN_ADDR="$2"
                shift 2
                ;;
            --tls-cert)
                [[ $# -ge 2 ]] || die "--tls-cert 需要参数"
                TLS_CERT="$2"
                shift 2
                ;;
            --tls-key)
                [[ $# -ge 2 ]] || die "--tls-key 需要参数"
                TLS_KEY="$2"
                shift 2
                ;;
            --reverse-proxy)
                REVERSE_PROXY=1
                shift
                ;;
            --token)
                [[ $# -ge 2 ]] || die "--token 需要参数"
                AUTH_TOKEN="$2"
                shift 2
                ;;
            --rotate-token)
                ROTATE_TOKEN=1
                shift
                ;;
            --require-dial-auth)
                REQUIRE_DIAL_AUTH=1
                shift
                ;;
            --binary)
                [[ $# -ge 2 ]] || die "--binary 需要参数"
                LOCAL_BINARY="$2"
                shift 2
                ;;
            --from-source)
                FROM_SOURCE=1
                shift
                ;;
            --version)
                [[ $# -ge 2 ]] || die "--version 需要参数"
                RELEASE_VERSION="$2"
                shift 2
                ;;
            --repo)
                [[ $# -ge 2 ]] || die "--repo 需要参数"
                GITHUB_REPO="$2"
                shift 2
                ;;
            --no-start)
                NO_START=1
                shift
                ;;
            --purge)
                PURGE=1
                shift
                ;;
            -y|--yes)
                ASSUME_YES=1
                shift
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                die "未知参数：$1（使用 --help 查看用法）"
                ;;
        esac
    done
}

read_env_value() {
    local file="$1"
    local key="$2"
    if [[ ! -f "$file" ]]; then
        return 0
    fi
    awk -F= -v k="$key" '
        $0 ~ /^[[:space:]]*#/ { next }
        {
            lhs = $1
            gsub(/^[[:space:]]+|export[[:space:]]+|[[:space:]]+$/, "", lhs)
            if (lhs == k) {
                val = substr($0, index($0, "=") + 1)
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", val)
                if ((val ~ /^".*"$/) || (val ~ /^'\''.*'\''$/)) {
                    val = substr(val, 2, length(val) - 2)
                }
                print val
                exit
            }
        }
    ' "$file"
}

read_relay_env_value() {
    local file="$1"
    local suffix="$2"
    local val
    val="$(read_env_value "$file" "P4D_RELAY_${suffix}")"
    if [[ -n "$val" ]]; then
        printf '%s\n' "$val"
        return 0
    fi
    read_env_value "$file" "SB_RELAY_${suffix}"
}

validate_no_newlines_or_ctrl() {
    local label="$1"
    local val="$2"
    if [[ "$val" == *$'\n'* || "$val" == *$'\r'* ]]; then
        die "${label} 不能包含换行符"
    fi
    if [[ "$val" =~ [[:cntrl:]] ]]; then
        die "${label} 不能包含控制字符"
    fi
}

validate_env_safe_value() {
    local label="$1"
    local val="$2"
    validate_no_newlines_or_ctrl "$label" "$val"
    if [[ "$val" =~ [[:space:]] ]] || [[ "$val" == *'#'* || "$val" == *'"'* || "$val" == *"'"* || "$val" == *'\'* || "$val" == *'$'* ]]; then
        die "${label} 包含不安全字符（禁止空白、#、引号、反斜杠或 \$）"
    fi
}

validate_path_value() {
    local label="$1"
    local val="$2"
    validate_no_newlines_or_ctrl "$label" "$val"
    if [[ "$val" == *'#'* || "$val" == *'"'* || "$val" == *"'"* || "$val" == *'$'* || "$val" == *'`'* ]]; then
        die "${label} 路径包含不安全字符（禁止 #、引号、\$ 或反引号）"
    fi
}

validate_repo() {
    local repo="$1"
    validate_no_newlines_or_ctrl "--repo" "$repo"
    if [[ ! "$repo" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]; then
        die "无效的 GitHub 仓库格式 '${repo}'（应为 owner/repo）"
    fi
}

validate_release_version() {
    local ver="$1"
    validate_no_newlines_or_ctrl "--version" "$ver"
    if [[ "$ver" != "latest" ]] && [[ ! "$ver" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ || "$ver" == *".."* ]]; then
        die "无效的版本标签 '${ver}'"
    fi
}

validate_domain() {
    local d="$1"
    validate_no_newlines_or_ctrl "--domain" "$d"
    d="${d%.}"
    if [[ -z "$d" || ${#d} -gt 253 ]]; then
        die "域名不能为空且长度不能超过 253 字符，请通过 --domain <你的域名> 指定"
    fi
    if [[ "$d" == *".."* || ! "$d" =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]]; then
        die "无效域名 '${d}'：仅允许 ASCII 字母、数字、连字符和点（例如 relay.example.com），不要包含协议、端口或路径"
    fi
}

validate_token_value() {
    local tok="$1"
    validate_env_safe_value "--token" "$tok"
    if [[ -z "$tok" || ${#tok} -gt 512 ]]; then
        die "--token 长度必须在 1..512 字节之间"
    fi
    if [[ ! "$tok" =~ ^[!-~]+$ ]]; then
        die "--token 只能包含不含空白与控制字符的可打印 ASCII 字符"
    fi
}

validate_listen_addr() {
    local addr="$1"
    validate_env_safe_value "--listen" "$addr"
    if [[ ! "$addr" =~ ^([0-9]{1,3}(\.[0-9]{1,3}){3}|\[[0-9A-Fa-f:]+\]):[0-9]{1,5}$ ]]; then
        die "无效的监听地址 '${addr}'（例如 0.0.0.0:443 或 127.0.0.1:8443）"
    fi
    local port="${addr##*:}"
    if (( port < 1 || port > 65535 )); then
        die "无效的监听端口 '${port}'（范围 1..65535）"
    fi
}

validate_loopback_listen() {
    local addr="$1"
    validate_listen_addr "$addr"
    case "$addr" in
        127.*:*|\[::1\]:*)
            return 0
            ;;
        *)
            die "--reverse-proxy 模式出于安全原因仅允许绑定本机回环地址（如 127.0.0.1:8443 或 [::1]:8443），禁止使用 '${addr}'"
            ;;
    esac
}

validate_public_url() {
    local url="$1"
    validate_env_safe_value "--public-url" "$url"
    if [[ ! "$url" =~ ^wss://[A-Za-z0-9._:\[\]-]+(/[A-Za-z0-9._~/-]*)?$ ]]; then
        die "无效的 --public-url '${url}'（应为 wss://<主机>[:端口][/路径]，不含查询参数）"
    fi
}

generate_token() {
    if [[ -x "${BIN_PATH}" ]]; then
        local tok
        if tok="$("${BIN_PATH}" generate-token 2>/dev/null)" && [[ -n "$tok" ]]; then
            printf '%s\n' "$tok"
            return 0
        fi
    fi
    if command -v openssl >/dev/null 2>&1; then
        openssl rand -base64 32 | tr '+/' '-_' | tr -d '=\n'
        printf '\n'
        return 0
    fi
    if [[ -r /dev/urandom ]]; then
        od -An -tx1 -N32 /dev/urandom | tr -d ' \n'
        printf '\n'
        return 0
    fi
    die "无法生成随机鉴权 Token（缺少 p4d-relay / openssl / /dev/urandom）"
}

download_file() {
    local url="$1"
    local dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 --connect-timeout 15 -o "$dest" "$url"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        die "缺少 curl 或 wget，无法下载发布包（可使用 --binary 或 --from-source）"
    fi
}

resolve_release_tag() {
    if [[ "${RELEASE_VERSION}" != "latest" ]]; then
        printf '%s\n' "${RELEASE_VERSION}"
        return 0
    fi
    local api_url="https://api.github.com/repos/${GITHUB_REPO}/releases/latest"
    local tmp_json
    tmp_json="$(mktemp)"
    register_cleanup "${tmp_json}"
    download_file "$api_url" "$tmp_json"
    local tag
    tag="$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$tmp_json" | head -n 1)"
    rm -f -- "${tmp_json}"
    if [[ -z "$tag" ]]; then
        die "无法从 GitHub API 解析最新 Release 标签，请使用 --version <TAG> 或 --binary <PATH> 指定"
    fi
    printf '%s\n' "$tag"
}

# Atomically swaps BIN_PATH on the same filesystem so upgrading a running service
# never triggers ETXTBSY or leaves a half-written binary.
install_binary_atomic() {
    local src_bin="$1"
    local bin_dir
    bin_dir="$(dirname -- "${BIN_PATH}")"
    mkdir -p -- "${bin_dir}"
    local staged_bin
    staged_bin="$(mktemp "${bin_dir}/.p4d-relay.new.XXXXXX")"
    register_cleanup "${staged_bin}"
    install -m 0755 -- "${src_bin}" "${staged_bin}"
    mv -f -- "${staged_bin}" "${BIN_PATH}"
}

install_binary() {
    validate_repo "${GITHUB_REPO}"
    validate_release_version "${RELEASE_VERSION}"

    if [[ -n "${LOCAL_BINARY}" ]]; then
        [[ -f "${LOCAL_BINARY}" ]] || die "指定的本地二进制不存在：${LOCAL_BINARY}"
        log_info "原子安装本地二进制：${LOCAL_BINARY} -> ${BIN_PATH}"
        install_binary_atomic "${LOCAL_BINARY}"
        return 0
    fi

    if [[ "${FROM_SOURCE}" -eq 1 ]]; then
        command -v cargo >/dev/null 2>&1 || die "--from-source 需要已安装 Rust/Cargo 工具链"
        local repo_root
        repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
        [[ -f "${repo_root}/crates/relay/Cargo.toml" ]] || die "未在 ${repo_root} 找到 crates/relay/Cargo.toml"
        log_info "从源码编译 p4d-relay（release）..."
        (cd "${repo_root}" && cargo build --release -p workbench-relay --bin p4d-relay)
        install_binary_atomic "${repo_root}/target/release/p4d-relay"
        return 0
    fi

    local arch
    arch="$(uname -m)"
    case "$arch" in
        x86_64|amd64)
            ;;
        *)
            die "当前官方 Linux Release 预编译包仅提供 x86_64（当前架构：${arch}）；请先在本地编译或使用 --from-source / --binary / Docker 部署"
            ;;
    esac

    local tmp_dir
    tmp_dir="$(mktemp -d)"
    register_cleanup "${tmp_dir}"

    local tag
    tag="$(resolve_release_tag)"
    local asset="p4d-linux-x64-${tag}.tar.gz"
    local base_url="https://github.com/${GITHUB_REPO}/releases/download/${tag}"
    log_info "下载 ${asset} (${GITHUB_REPO} ${tag})..."
    download_file "${base_url}/${asset}" "${tmp_dir}/${asset}"

    # 如发布附带 SHA256SUMS.txt 则自动校验完整性
    if download_file "${base_url}/SHA256SUMS.txt" "${tmp_dir}/SHA256SUMS.txt" 2>/dev/null; then
        if command -v sha256sum >/dev/null 2>&1; then
            local expected
            expected="$(awk -v f="${asset}" '$2 == f || $2 == "*" f { print $1; exit }' "${tmp_dir}/SHA256SUMS.txt")"
            if [[ -n "$expected" ]]; then
                local actual
                actual="$(sha256sum "${tmp_dir}/${asset}" | awk '{print $1}')"
                if [[ "$actual" != "$expected" ]]; then
                    die "SHA256 校验失败：期望 ${expected}，实际 ${actual}"
                fi
                log_info "SHA256 校验通过：${actual:0:16}..."
            fi
        fi
    else
        log_warn "未获取到 SHA256SUMS.txt，跳过校验和核对"
    fi

    tar -xzf "${tmp_dir}/${asset}" -C "${tmp_dir}"
    local extracted
    extracted="$(find "${tmp_dir}" -maxdepth 3 -type f -name p4d-relay | head -n 1)"
    [[ -n "$extracted" ]] || die "压缩包 ${asset} 中未找到 p4d-relay 二进制"

    install_binary_atomic "${extracted}"
    rm -rf -- "${tmp_dir}"
    log_info "已原子安装 ${BIN_PATH}"
}

ensure_system_user_and_dirs() {
    if ! getent group "${SERVICE_GROUP}" >/dev/null 2>&1; then
        groupadd --system "${SERVICE_GROUP}"
    fi
    if ! id -u "${SERVICE_USER}" >/dev/null 2>&1; then
        useradd --system --gid "${SERVICE_GROUP}" --no-create-home --shell /usr/sbin/nologin "${SERVICE_USER}"
        log_info "已创建非 root 系统用户 ${SERVICE_USER}"
    fi
    install -d -m 0750 -o root -g "${SERVICE_GROUP}" "${CONFIG_DIR}"
    install -d -m 0750 -o "${SERVICE_USER}" -g "${SERVICE_GROUP}" "${DATA_DIR}"
}

write_env_file() {
    local domain="$1"
    local listen="$2"
    local token="$3"
    local public_url="$4"
    local tls_cert="$5"
    local tls_key="$6"
    local allow_plain="$7"
    local req_dial_auth="$8"

    local tmp_env
    tmp_env="$(mktemp "${CONFIG_DIR}/.relay.env.XXXXXX")"
    register_cleanup "${tmp_env}"
    chmod 0640 "${tmp_env}"
    cat > "${tmp_env}" <<EOF
# Pocket4D p4d-relay runtime configuration
# Managed by scripts/install-relay.sh (permissions: 0640 root:${SERVICE_GROUP})
P4D_RELAY_HOST=${domain}
P4D_RELAY_LISTEN=${listen}
P4D_RELAY_PUBLIC_URL=${public_url}
P4D_RELAY_AUTH_TOKEN=${token}
P4D_RELAY_TLS_CERT=${tls_cert}
P4D_RELAY_TLS_KEY=${tls_key}
P4D_RELAY_ALLOW_PLAINTEXT_WS=${allow_plain}
P4D_RELAY_REQUIRE_DIAL_AUTH=${req_dial_auth}
P4D_RELAY_MAX_GLOBAL_CONNS=1024
P4D_RELAY_MAX_TUNNELS_PER_SLOT=32
P4D_RELAY_RATE_LIMIT_BYTES_PER_SEC=10485760
P4D_RELAY_IDLE_TIMEOUT_SECS=120
P4D_RELAY_HEARTBEAT_INTERVAL_SECS=25
EOF
    chown "root:${SERVICE_GROUP}" "${tmp_env}"
    mv -f -- "${tmp_env}" "${ENV_FILE}"
    log_info "已写入配置文件 ${ENV_FILE}（权限 0640 root:${SERVICE_GROUP}）"
}

update_env_token_atomic() {
    local new_token="$1"
    local tmp_env
    tmp_env="$(mktemp "${CONFIG_DIR}/.relay.env.XXXXXX")"
    register_cleanup "${tmp_env}"
    awk -v tok="${new_token}" '
        BEGIN { replaced = 0 }
        /^(P4D_RELAY_AUTH_TOKEN|SB_RELAY_AUTH_TOKEN)=/ {
            if (!replaced) { print "P4D_RELAY_AUTH_TOKEN=" tok; replaced = 1 }
            next
        }
        { print }
        END { if (!replaced) print "P4D_RELAY_AUTH_TOKEN=" tok }
    ' "${ENV_FILE}" > "${tmp_env}"
    chmod 0640 "${tmp_env}"
    chown "root:${SERVICE_GROUP}" "${tmp_env}"
    mv -f -- "${tmp_env}" "${ENV_FILE}"
    log_info "已更新 ${ENV_FILE} 中的鉴权 Token"
}

write_systemd_unit() {
    local bind_low_port="$1"
    local cap_block=""
    if [[ "${bind_low_port}" -eq 1 ]]; then
        cap_block=$'AmbientCapabilities=CAP_NET_BIND_SERVICE\nCapabilityBoundingSet=CAP_NET_BIND_SERVICE'
    else
        cap_block=$'CapabilityBoundingSet='
    fi

    cat > "${UNIT_FILE}" <<EOF
[Unit]
Description=Pocket4D Self-Hosted Opaque WSS Relay (p4d-relay)
Documentation=https://github.com/${GITHUB_REPO}
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${SERVICE_USER}
Group=${SERVICE_GROUP}
EnvironmentFile=${ENV_FILE}
ExecStart=${BIN_PATH}
Restart=always
RestartSec=3
LimitNOFILE=65536
${cap_block}
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadWritePaths=${DATA_DIR}

[Install]
WantedBy=multi-user.target
EOF
    chmod 0644 "${UNIT_FILE}"
    log_info "已写入 systemd 单元文件 ${UNIT_FILE}"
}

print_connection_link() {
    [[ -x "${BIN_PATH}" ]] || die "未找到 ${BIN_PATH}"
    [[ -f "${ENV_FILE}" ]] || die "未找到配置文件 ${ENV_FILE}"

    local link_uri
    link_uri="$("${BIN_PATH}" link --env-file "${ENV_FILE}")"
    local relay_url
    relay_url="$(read_relay_env_value "${ENV_FILE}" "PUBLIC_URL")"
    if [[ -z "${relay_url}" ]]; then
        local host
        host="$(read_relay_env_value "${ENV_FILE}" "HOST")"
        relay_url="wss://${host}"
    fi

    printf '\n====================================================================\n'
    printf '  Pocket4D 自建中继接入链接（一键复制到桌面设置页导入）\n'
    printf '====================================================================\n'
    printf '  接入链接: %s\n' "${link_uri}"
    printf '  中继地址: %s\n' "${relay_url}"
    printf '  配置文件: %s\n' "${ENV_FILE}"
    printf '--------------------------------------------------------------------\n'
    printf '  在桌面端打开：设置 -> 远程访问 -> 自建加密中转 -> 一键粘贴导入中继链接\n'
    printf '  随时重新打印链接：sudo p4d-relay link --env-file %s\n' "${ENV_FILE}"
    printf '====================================================================\n\n'
}

wait_for_service_ready() {
    local listen="$1"
    local tries=10
    local i
    for (( i = 1; i <= tries; i++ )); do
        if systemctl is-active --quiet "${SERVICE_NAME}.service" \
            && P4D_RELAY_LISTEN="${listen}" "${BIN_PATH}" healthcheck --timeout-secs 2 >/dev/null 2>&1; then
            log_info "服务健康检查通过（${listen}）"
            return 0
        fi
        sleep 0.5
    done
    log_warn "服务已启动但尚未通过本地 healthcheck，请检查日志：journalctl -u ${SERVICE_NAME} -n 30 --no-pager"
}

check_tls_files_readable_by_service_user() {
    local cert="$1"
    local key="$2"
    local readable=0
    if command -v runuser >/dev/null 2>&1; then
        if runuser -u "${SERVICE_USER}" -- test -r "${cert}" 2>/dev/null \
            && runuser -u "${SERVICE_USER}" -- test -r "${key}" 2>/dev/null; then
            readable=1
        fi
    elif su -s /bin/sh -c 'test -r "$1" && test -r "$2"' -- "${SERVICE_USER}" _ "${cert}" "${key}" 2>/dev/null; then
        readable=1
    fi
    if [[ "${readable}" -eq 0 ]]; then
        log_warn "系统用户 ${SERVICE_USER} 当前无法读取证书/私钥（${cert}, ${key}），请通过 certbot deploy-hook 复制证书到 ${CONFIG_DIR}/certs 并赋权 root:${SERVICE_GROUP} 0640 后重启服务"
    fi
}

cmd_install() {
    require_root "$@"
    require_linux_systemd
    validate_repo "${GITHUB_REPO}"
    if [[ -n "${AUTH_TOKEN}" && "${ROTATE_TOKEN}" -eq 1 ]]; then
        die "不能同时指定 --token 与 --rotate-token"
    fi

    # 若已有配置则读取旧值作为默认，避免重复安装误丢配置
    local existing_domain existing_token existing_public_url
    existing_domain="$(read_relay_env_value "${ENV_FILE}" "HOST")"
    existing_token="$(read_relay_env_value "${ENV_FILE}" "AUTH_TOKEN")"
    existing_public_url="$(read_relay_env_value "${ENV_FILE}" "PUBLIC_URL")"

    if [[ -z "${DOMAIN}" ]]; then
        if [[ -n "${existing_domain}" ]]; then
            DOMAIN="${existing_domain}"
        elif [[ "${ASSUME_YES}" -eq 0 && -t 0 ]]; then
            read -r -p "请输入中继服务器域名（例如 relay.example.com）: " DOMAIN
        fi
    fi
    validate_domain "${DOMAIN}"
    DOMAIN="${DOMAIN%.}"

    if [[ "${REVERSE_PROXY}" -eq 1 ]]; then
        LISTEN_ADDR="${LISTEN_ADDR:-127.0.0.1:8443}"
        validate_loopback_listen "${LISTEN_ADDR}"
        TLS_CERT=""
        TLS_KEY=""
    else
        LISTEN_ADDR="${LISTEN_ADDR:-0.0.0.0:443}"
        validate_listen_addr "${LISTEN_ADDR}"
        if [[ -z "${TLS_CERT}" && -z "${TLS_KEY}" ]]; then
            local le_dir="/etc/letsencrypt/live/${DOMAIN}"
            if [[ -f "${le_dir}/fullchain.pem" && -f "${le_dir}/privkey.pem" ]]; then
                TLS_CERT="${le_dir}/fullchain.pem"
                TLS_KEY="${le_dir}/privkey.pem"
                log_info "已自动探测 Let's Encrypt 证书：${le_dir}"
            else
                die "未指定 --tls-cert / --tls-key 且未检测到 ${le_dir}。请先用 certbot/acme.sh 申请证书，或使用 --reverse-proxy 搭配 Caddy/Nginx 反代"
            fi
        fi
        [[ -n "${TLS_CERT}" && -n "${TLS_KEY}" ]] || die "--tls-cert 与 --tls-key 必须同时提供"
        validate_path_value "--tls-cert" "${TLS_CERT}"
        validate_path_value "--tls-key" "${TLS_KEY}"
        [[ -f "${TLS_CERT}" ]] || die "TLS 证书文件不存在：${TLS_CERT}"
        [[ -f "${TLS_KEY}" ]] || die "TLS 私钥文件不存在：${TLS_KEY}"
    fi

    if [[ -z "${PUBLIC_URL}" ]]; then
        if [[ -n "${existing_public_url}" && "${DOMAIN}" == "${existing_domain}" ]]; then
            PUBLIC_URL="${existing_public_url}"
        else
            local listen_port="${LISTEN_ADDR##*:}"
            if [[ "${REVERSE_PROXY}" -eq 0 && "${listen_port}" != "443" ]]; then
                PUBLIC_URL="wss://${DOMAIN}:${listen_port}"
            else
                PUBLIC_URL="wss://${DOMAIN}"
            fi
        fi
    fi
    validate_public_url "${PUBLIC_URL}"

    if [[ -n "${AUTH_TOKEN}" ]]; then
        validate_token_value "${AUTH_TOKEN}"
    fi

    install_binary
    ensure_system_user_and_dirs

    if [[ -n "${AUTH_TOKEN}" ]]; then
        :
    elif [[ "${ROTATE_TOKEN}" -eq 0 && -n "${existing_token}" ]]; then
        AUTH_TOKEN="${existing_token}"
        log_info "保留现有随机鉴权 Token（如需轮换请追加 --rotate-token）"
    else
        AUTH_TOKEN="$(generate_token)"
        log_info "已自动生成 256-bit 随机鉴权 Token"
    fi
    validate_token_value "${AUTH_TOKEN}"

    local allow_plain=0
    if [[ "${REVERSE_PROXY}" -eq 1 ]]; then
        allow_plain=1
    fi

    write_env_file \
        "${DOMAIN}" \
        "${LISTEN_ADDR}" \
        "${AUTH_TOKEN}" \
        "${PUBLIC_URL}" \
        "${TLS_CERT}" \
        "${TLS_KEY}" \
        "${allow_plain}" \
        "${REQUIRE_DIAL_AUTH}"

    local port_num="${LISTEN_ADDR##*:}"
    local bind_low_port=0
    if [[ "${port_num}" =~ ^[0-9]+$ ]] && (( port_num < 1024 )); then
        bind_low_port=1
    fi
    write_systemd_unit "${bind_low_port}"

    if [[ "${REVERSE_PROXY}" -eq 0 && -n "${TLS_KEY}" ]]; then
        check_tls_files_readable_by_service_user "${TLS_CERT}" "${TLS_KEY}"
    fi

    systemctl daemon-reload
    systemctl enable "${SERVICE_NAME}.service"

    if [[ "${NO_START}" -eq 0 ]]; then
        systemctl restart "${SERVICE_NAME}.service"
        wait_for_service_ready "${LISTEN_ADDR}"
    else
        log_info "已按 --no-start 配置开机自启，未立即启动服务"
    fi

    if [[ "${REVERSE_PROXY}" -eq 1 ]]; then
        cat <<EOF
[p4d-relay] 反代提示：请在 Caddy 或 Nginx 中将 wss://${DOMAIN} 的 /register、/dial*、/tunnel* 转发到 http://${LISTEN_ADDR}，
            并保留 Upgrade / Connection / Authorization / x-p4d-relay-token / x-sb-relay-token / x-workbench-tunnel-token 请求头。
EOF
    fi

    print_connection_link
}

cmd_upgrade() {
    require_root "$@"
    require_linux_systemd
    [[ -f "${ENV_FILE}" ]] || die "未检测到现有配置 ${ENV_FILE}，请先运行 install 子命令"

    if [[ -n "${AUTH_TOKEN}" && "${ROTATE_TOKEN}" -eq 1 ]]; then
        die "不能同时指定 --token 与 --rotate-token"
    fi
    if [[ -n "${AUTH_TOKEN}" ]]; then
        validate_token_value "${AUTH_TOKEN}"
    fi

    install_binary

    if [[ -n "${AUTH_TOKEN}" ]]; then
        update_env_token_atomic "${AUTH_TOKEN}"
    elif [[ "${ROTATE_TOKEN}" -eq 1 ]]; then
        log_info "轮换鉴权 Token..."
        local new_token
        new_token="$(generate_token)"
        validate_token_value "${new_token}"
        update_env_token_atomic "${new_token}"
    fi

    systemctl daemon-reload
    if [[ "${NO_START}" -eq 0 ]]; then
        systemctl restart "${SERVICE_NAME}.service"
        local listen
        listen="$(read_relay_env_value "${ENV_FILE}" "LISTEN")"
        wait_for_service_ready "${listen:-0.0.0.0:443}"
    fi

    log_info "升级完成"
    print_connection_link
}

cmd_uninstall() {
    require_root "$@"
    require_linux_systemd

    if systemctl list-unit-files "${SERVICE_NAME}.service" >/dev/null 2>&1; then
        systemctl disable --now "${SERVICE_NAME}.service" 2>/dev/null || true
    fi
    if [[ -f "${UNIT_FILE}" ]]; then
        rm -f -- "${UNIT_FILE}"
        log_info "已删除 ${UNIT_FILE}"
    fi
    systemctl daemon-reload

    if [[ -f "${BIN_PATH}" ]]; then
        rm -f -- "${BIN_PATH}"
        log_info "已删除 ${BIN_PATH}"
    fi

    if [[ "${PURGE}" -eq 1 ]]; then
        rm -rf -- "${CONFIG_DIR}" "${DATA_DIR}"
        if id -u "${SERVICE_USER}" >/dev/null 2>&1; then
            userdel "${SERVICE_USER}" 2>/dev/null || true
        fi
        if getent group "${SERVICE_GROUP}" >/dev/null 2>&1; then
            groupdel "${SERVICE_GROUP}" 2>/dev/null || true
        fi
        log_info "已彻底清理 ${CONFIG_DIR}、${DATA_DIR} 与系统用户 ${SERVICE_USER}"
    else
        log_info "已卸载服务与二进制；配置目录 ${CONFIG_DIR} 已保留（如需彻底清理请追加 --purge）"
    fi
}

cmd_link() {
    print_connection_link
}

cmd_status() {
    require_linux_systemd
    systemctl status "${SERVICE_NAME}.service" --no-pager || true
    if [[ -x "${BIN_PATH}" && -f "${ENV_FILE}" ]]; then
        local listen
        listen="$(read_relay_env_value "${ENV_FILE}" "LISTEN")"
        if P4D_RELAY_LISTEN="${listen:-0.0.0.0:443}" "${BIN_PATH}" healthcheck --timeout-secs 3; then
            log_info "healthcheck: OK (${listen:-0.0.0.0:443})"
        else
            log_err "healthcheck: FAILED (${listen:-0.0.0.0:443})"
            exit 1
        fi
    fi
}

main() {
    parse_args "$@"
    case "${ACTION}" in
        install)   cmd_install "$@" ;;
        upgrade)   cmd_upgrade "$@" ;;
        uninstall) cmd_uninstall "$@" ;;
        link)      cmd_link ;;
        status)    cmd_status ;;
        *)         die "未知子命令：${ACTION}" ;;
    esac
}

main "$@"
