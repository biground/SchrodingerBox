# Pocket4D 自建加密中继（`p4d-relay`）部署指南

> 许可证：MITNC-1.0 · 本文档及所有部署脚本、Docker 配置与代码均为 Pocket4D（哆啦A梦的四次元口袋）原创实现。

`p4d-relay` 是 Pocket4D 的轻量级不透明 WSS 中继服务端（独立二进制，无 GPUI/SQLite 依赖，常驻内存基线 `<= 25 MiB`），用于在对称 NAT / 跨运营商网络环境下安全转发设备间加密流量：

- **端到端加密不可见**：设备间业务通信始终由内层 TLS 1.3 mTLS（绑定对方证书 SHA-256 指纹）加密保护，中继服务器仅做有界二进制转发，看不到任何明文消息或工作区路径。
- **双重入站防护**：
  1. **Ed25519 挑战-签名注册**：主机连接 `/register` 时必须用本机 Ed25519 私钥签名包含规范域名（`--relay-host`）与一次性随机挑战的负载，防止跨中继重放与槽位抢占。
  2. **可选访问鉴权 Token（推荐）**：通过 `--auth-token` / `P4D_RELAY_AUTH_TOKEN`（向后兼容旧版 `SB_RELAY_AUTH_TOKEN`）保护自建中继不被陌生主机注册占用，配合 `p4d-relay link` 生成一键接入链接。

---

## 一、快速选择部署方式

| 部署方式 | 适用场景 | 推荐入口 |
| --- | --- | --- |
| **Linux VPS `systemd` 一键脚本** | Ubuntu / Debian / Rocky / CentOS 等常见 Linux 云服务器 | `scripts/install-relay.sh` |
| **Docker / Docker Compose** | 已有容器环境、希望镜像隔离与一键升级 | `crates/relay/Dockerfile` + `crates/relay/docker-compose.yml` |
| **手动编译运行** | 自定义架构（如 Linux ARM64）或高度定制 | `cargo build --release -p workbench-relay --bin p4d-relay` |

---

## 二、方案 1：Linux VPS `systemd` 一键安装 / 升级 / 卸载

`scripts/install-relay.sh` 会自动完成：安装 `/usr/local/bin/p4d-relay`、创建非 root 系统用户 `p4drelay`、生成 256-bit 随机鉴权 Token、写入 `/etc/p4d-relay/relay.env`（`0640 root:p4drelay`）、配置安全加固的 `p4d-relay.service` 并开启开机自启，最后自动打印 `p4d-relay://` 接入链接。

### 2.1 模式 A（推荐）：`p4d-relay` 直接终止 TLS（监听 443）

先将域名（例如 `relay.example.com`）解析到 VPS 公网 IP，并使用 `certbot` 或 `acme.sh` 申请证书，然后执行：

```bash
sudo bash scripts/install-relay.sh install \
  --domain relay.example.com \
  --tls-cert /etc/letsencrypt/live/relay.example.com/fullchain.pem \
  --tls-key  /etc/letsencrypt/live/relay.example.com/privkey.pem
```

> 若证书位于标准路径 `/etc/letsencrypt/live/<你的域名>/`，可省略 `--tls-cert` 与 `--tls-key`，脚本会自动探测。
> 注意：`p4d-relay` 以非 root 用户 `p4drelay` 运行，请确保该用户对证书与私钥具备只读权限（例如通过 certbot `--deploy-hook` 将续期后的证书复制到 `/etc/p4d-relay/certs/` 并 `chown root:p4drelay`、`chmod 0640` 后执行 `systemctl restart p4d-relay`）。

### 2.2 模式 B：前方由 Caddy / Nginx 终止 TLS（本机回环反代）

如果 443 端口已由 Caddy 或 Nginx 占用，可启用 `--reverse-proxy`（脚本强制仅绑定回环地址 `127.0.0.1:8443`，严禁向 `0.0.0.0` 暴露明文 WS）：

```bash
sudo bash scripts/install-relay.sh install \
  --domain relay.example.com \
  --reverse-proxy
```

**Caddy 示例配置**（自动申请与续期 HTTPS 证书）：

```caddyfile
relay.example.com {
    reverse_proxy 127.0.0.1:8443
}
```

**Nginx 示例配置**（务必保留 WebSocket 升级头与中继鉴权头并调大超时）：

```nginx
server {
    listen 443 ssl http2;
    server_name relay.example.com;

    ssl_certificate     /etc/letsencrypt/live/relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/relay.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8443;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header Authorization $http_authorization;
        proxy_set_header x-p4d-relay-token $http_x_p4d_relay_token;
        proxy_set_header x-sb-relay-token $http_x_sb_relay_token;
        proxy_set_header x-workbench-tunnel-token $http_x_workbench_tunnel_token;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }
}
```

### 2.3 常用运维命令（升级 / 查看链接 / 状态 / 卸载）

```bash
# 重新打印一键接入链接
sudo bash scripts/install-relay.sh link
# 或直接调用二进制：
sudo p4d-relay link --env-file /etc/p4d-relay/relay.env

# 查看服务状态与本地 healthcheck
sudo bash scripts/install-relay.sh status

# 升级二进制（保留现有 Token 与配置；可用 --token 指定新值或 --rotate-token 轮换）
sudo bash scripts/install-relay.sh upgrade
sudo bash scripts/install-relay.sh upgrade --rotate-token

# 卸载服务（默认保留 /etc/p4d-relay 配置；追加 --purge 将连同配置与用户彻底删除）
sudo bash scripts/install-relay.sh uninstall
sudo bash scripts/install-relay.sh uninstall --purge
```

防火墙放行：

```bash
sudo ufw allow 443/tcp
```

---

## 三、方案 2：Docker / Docker Compose 部署

`crates/relay/Dockerfile` 采用多阶段构建（仅编译 `crates/relay`，无需拉取桌面端 GPUI 依赖）、非 root 用户 `p4drelay`（UID/GID `10001`）运行，并内置零外部依赖的 `HEALTHCHECK`（`/usr/local/bin/p4d-relay healthcheck`）。

### 3.1 方案 A（推荐 · 容器直接终止 TLS）：准备真实证书副本并配置 `.env`

> **重要提示**：Certbot 的 `/etc/letsencrypt/live/<域名>/fullchain.pem` 与 `privkey.pem` 是指向 `../../archive/<域名>/...` 的相对符号链接，且私钥默认权限为 `0600 root:root`。**切勿**只将 `/etc/letsencrypt/live/<域名>` 单独挂载到 `/certs`，否则容器内（以非 root `p4drelay` UID/GID `10001` 运行）会因符号链接目标缺失或权限不足导致 TLS 读取失败。

推荐先通过 `cp -L`（解引用符号链接）将真实证书复制到 `crates/relay/certs` 并授权给 UID/GID `10001`（该目录已在 `.dockerignore` 中排除，不会进入 Docker 构建上下文）：

```bash
# 1. 生成 256-bit URL-safe 随机鉴权 Token
TOKEN="$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')"

# 2. 复制真实证书副本并赋予容器用户 p4drelay (10001:10001) 最小读权限
mkdir -p crates/relay/certs
sudo cp -L /etc/letsencrypt/live/relay.example.com/fullchain.pem crates/relay/certs/fullchain.pem
sudo cp -L /etc/letsencrypt/live/relay.example.com/privkey.pem crates/relay/certs/privkey.pem
sudo chown 10001:10001 crates/relay/certs/fullchain.pem crates/relay/certs/privkey.pem
sudo chmod 0644 crates/relay/certs/fullchain.pem
sudo chmod 0600 crates/relay/certs/privkey.pem

# 3. 写入 crates/relay/.env（已在 .dockerignore 中排除）
cat > crates/relay/.env <<EOF
P4D_RELAY_HOST=relay.example.com
P4D_RELAY_AUTH_TOKEN=${TOKEN}
P4D_RELAY_CERT_DIR=./certs
P4D_RELAY_PORT_BINDING=443:8443
EOF
chmod 600 crates/relay/.env
```

配合 Certbot 自动续期，可添加 deploy-hook（`/etc/letsencrypt/renewal-hooks/deploy/p4d-relay-docker.sh`，`chmod +x`）：

```bash
#!/usr/bin/env bash
set -euo pipefail
REPO_DIR="/opt/pocket4d"
DOMAIN="relay.example.com"
cp -L "/etc/letsencrypt/live/${DOMAIN}/fullchain.pem" "${REPO_DIR}/crates/relay/certs/fullchain.pem"
cp -L "/etc/letsencrypt/live/${DOMAIN}/privkey.pem" "${REPO_DIR}/crates/relay/certs/privkey.pem"
chown 10001:10001 "${REPO_DIR}/crates/relay/certs/fullchain.pem" "${REPO_DIR}/crates/relay/certs/privkey.pem"
chmod 0644 "${REPO_DIR}/crates/relay/certs/fullchain.pem"
chmod 0600 "${REPO_DIR}/crates/relay/certs/privkey.pem"
docker compose -f "${REPO_DIR}/crates/relay/docker-compose.yml" restart p4d-relay
```

### 3.2 方案 B（前方由 Caddy / Nginx 终止 TLS）

`crates/relay/docker-compose.yml` 对 TLS 路径使用 `${VAR-default}` 语法：在 `.env` 中显式将 `P4D_RELAY_TLS_CERT=` 与 `P4D_RELAY_TLS_KEY=` 置空即可干净关闭容器内 TLS，同时仅将端口绑定到宿主机回环 `127.0.0.1:8443`：

```bash
mkdir -p crates/relay/certs
TOKEN="$(openssl rand -base64 32 | tr '+/' '-_' | tr -d '=')"

cat > crates/relay/.env <<EOF
P4D_RELAY_HOST=relay.example.com
P4D_RELAY_AUTH_TOKEN=${TOKEN}
P4D_RELAY_PORT_BINDING=127.0.0.1:8443:8443
P4D_RELAY_TLS_CERT=
P4D_RELAY_TLS_KEY=
P4D_RELAY_ALLOW_PLAINTEXT_WS=1
EOF
chmod 600 crates/relay/.env
```

### 3.3 启动并获取接入链接

```bash
# 构建并后台启动（如需严格供应链 digest 锁定，可配合 docker build --build-arg RUST_IMAGE=...@sha256:...）
docker compose -f crates/relay/docker-compose.yml up -d --build

# 检查健康状态（应显示 healthy）
docker compose -f crates/relay/docker-compose.yml ps

# 一键输出 p4d-relay:// 接入链接
docker compose -f crates/relay/docker-compose.yml exec p4d-relay p4d-relay link
```

---

## 四、`p4d-relay link` 子命令与链接规范

### 4.1 标准链接格式

`p4d-relay link` 输出紧凑、可一键复制的标准 `p4d-relay://` URI（客户端解析器同时兼容旧版 `sb-relay://` 与 `sbrelay://`）：

```text
# 生产 WSS（默认 443 端口自动省略）
p4d-relay://relay.example.com?token=<percent_encoded_token>

# 自定义端口与反代前缀路径
p4d-relay://relay.example.com:8443/ws?token=<percent_encoded_token>

# 仅限本地回环测试的明文 WS
p4d-relay://127.0.0.1:18443?token=<percent_encoded_token>&tls=0
```

同时客户端解析器也兼容显式查询形式：`p4d-relay://v1?url=wss%3A%2F%2Frelay.example.com&token=<token>`。

### 4.2 常用子命令参数

```bash
# 从环境变量文件读取（systemd 部署推荐）
p4d-relay link --env-file /etc/p4d-relay/relay.env

# 显式传入 URL 与 Token
p4d-relay link --url wss://relay.example.com --token "$TOKEN"

# 显式传入主机、端口、路径并输出紧凑 JSON
p4d-relay link --relay-host relay.example.com --port 8443 --path /ws --token "$TOKEN" --json

# 生成新的 256-bit 随机 Token
p4d-relay generate-token

# 执行本地 TCP 健康检查（Docker HEALTHCHECK / 监控探针）
p4d-relay healthcheck --addr 127.0.0.1:8443 --timeout-secs 3
```

---

## 五、桌面端设置页一键粘贴导入

1. 在 VPS 上复制 `p4d-relay link`（或安装脚本结束时）打印的 `p4d-relay://...` 链接。
2. 打开 Pocket4D（哆啦A梦的四次元口袋）桌面端：**设置 → 远程访问 → 共享本机 → 自建加密中转 → 点击「配置」**。
3. 在 **「一键粘贴导入中继链接」** 输入框中粘贴链接并点击 **「一键粘贴导入」**（或直接按回车；若输入框为空，点击按钮也会自动读取系统剪贴板）。
4. 桌面端会自动完成：
   - 裁剪前后空白并校验 `p4d-relay://`（兼容 `sb-relay://` / `sbrelay://`）协议、主机地址与 Token 完整性；
   - 自动回填「中继 URL」与「鉴权 Token」（默认掩码保护，可点击「显示 / 隐藏」切换）并持久化保存；
   - 立即发起 `/register` 连接测试，并在下方连通性反馈栏实时展示状态（`正在连接并验证…` → `连通性正常` 或具体错误原因）。

---

## 六、常见问题排查

| 现象 | 可能原因与解决办法 |
| --- | --- |
| 桌面端提示 `HTTP 401：请检查 Relay Token` | 服务端 `--auth-token` / `P4D_RELAY_AUTH_TOKEN` 与桌面端填写不一致，或反代未透传 `Authorization` / `x-p4d-relay-token` 请求头。请重新运行 `p4d-relay link` 导入并核对反代配置。 |
| 桌面端提示 `relay_host mismatch` | 服务端 `--relay-host`（`P4D_RELAY_HOST`）与客户端连接的域名不一致。请确保两者完全相同（不含协议与端口）。 |
| TLS 握手失败 / 证书不受信任 | 证书链不完整（应使用 `fullchain.pem` 而非单张 `cert.pem`）、证书过期，或域名与证书 SAN 不匹配。 |
| `systemd` 启动报权限错误 | 非 root 用户 `p4drelay` 无法读取私钥文件或缺少低端口绑定能力。检查私钥路径权限与单元文件中的 `AmbientCapabilities=CAP_NET_BIND_SERVICE`。 |
| 移动端 `p4dpair2:` 扫码无法通过中继连入 | 确认服务端未误开启 `--require-dial-auth`（`P4D_RELAY_REQUIRE_DIAL_AUTH=0` 为默认值，允许已持有配对码的客户端拨入已认证主机槽位，同时内层 mTLS 仍强制校验双向证书指纹）。若仅用于桌面端互连并开启了 `P4D_RELAY_REQUIRE_DIAL_AUTH=1`，两端桌面导入同一 `p4d-relay://` 链接后，`/dial` 会自动携带已保存的 Token。 |
