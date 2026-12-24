<div align="center">

<img src="./crates/app/assets/sb-icon-512.png" width="88" height="88" alt="SchrodingerBox">

<h1>薛定谔的魔盒 · SchrodingerBox</h1>

<p><strong>打开魔盒之前，所有 Agent 已在并行演进。</strong></p>

<p>原生 Rust + GPUI 开放式多 Harness 桌面平台。<br>在一个工作区里并行驱动不同 Coding Agent，统一委派、审批与结果回收。</p>

<p>
  <a href="https://github.com/biground/SchrodingerBox/releases/tag/v0.1.9"><img alt="Latest Release · v0.1.9" src="https://img.shields.io/badge/Release-v0.1.9-0D9488?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/blob/v0.1.9/rust-toolchain.toml"><img alt="Rust 1.100.0" src="https://img.shields.io/badge/Rust-1.100.0-B45309?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/tree/v0.1.9/third_party/gpui-pre"><img alt="GPUI 0.3.16" src="https://img.shields.io/badge/GPUI-0.3.16-635BDB?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/blob/v0.1.9/.github/workflows/release.yml"><img alt="Windows · Linux · macOS" src="https://img.shields.io/badge/Platform-Windows_%7C_Linux_%7C_macOS-334155?style=flat-square"></a>
  <a href="./LICENSE"><img alt="License · MITNC-1.0" src="https://img.shields.io/badge/License-MITNC--1.0-0F766E?style=flat-square"></a>
</p>

<p>
  <strong>简体中文</strong> · <a href="./README.en.md">English</a> · <a href="./CHANGELOG.md">更新日志</a>
</p>

<p>
  <a href="#核心能力">核心能力</a> ·
  <a href="#架构">架构</a> ·
  <a href="#安装">安装</a> ·
  <a href="#从源码构建">从源码构建</a> ·
  <a href="#路线图">路线图</a>
</p>

</div>

<p align="center">
  <img src="./docs/assets/hero-showcase.png" alt="SchrodingerBox 多引擎并行委派树、一体式磁吸输入坞与跨主机协同桌面界面预览" width="100%">
</p>

---

SchrodingerBox（`sb`）是多引擎桌面工作台，通过各引擎的官方 CLI 协议调度 Coding Agent，不拦截或改写 Harness 发往模型服务的请求。每条会话可独立选择引擎，共用会话树、子会话委派、人工审批与本地索引。

| Harness | 接入协议 | 适配器 | 状态 |
| --- | --- | --- | --- |
| **Codex** | `app-server` | [`codex.rs`](./crates/core/src/harness/codex.rs) | 首批内置 |
| **Antigravity**（`agy`） | `ACP` | [`agy.rs`](./crates/core/src/harness/agy.rs) | 首批内置 |
| **Pi** | `RPC` | [`pi.rs`](./crates/core/src/harness/pi.rs) | 首批内置 |
| **更多主流 Harness** | 开放适配层 | [`crates/core/src/harness`](./crates/core/src/harness) | 持续接入中（见[路线图](#路线图)） |

## 核心能力

- **并行委派与会话树** — 子会话可继续向下派发任务，侧栏完整呈现父子委派层级，并配合 Git worktree 隔离并发改动。悬停本地或远端会话时，侧栏会将标题和状态摘要分别压成单行，过长的内容以省略号结尾。注册持久化 [Watch](./crates/core/src/watch) 后，子会话结束时会自动唤醒父会话汇总结果。
- **统一输入坞** — 切换模型、编辑排队消息，或拖入其他会话来引用上下文。只有批注时也可按 `Enter` 提交。按 `Ctrl+Enter`（macOS 用 `Cmd+Enter`）可跳过队列，立即发送草稿或向运行中的任务追加纠偏指令（Steer）。
- **引用、批注与侧栏解释** — 选中正文即可引用、批注，或用 `/btw` 在独立的只读会话中追问。侧栏对话不写入主会话历史，可按需将结论引用回主会话。
- **本地检索与用量账本** — 内置 SQLite FTS5 全文索引，覆盖用户消息与助手最终回复；本地用量账本按时间窗口汇总 Token 与估算费用，支持导出 CSV。
- **后台看门狗巡检** — 自动发现长时间停滞的会话，并可调用模型二次复核；正在等待人工审批的会话不会计入超时。
- **远程访问** — 在「设置 → 远程访问」中共享本机、连接远程主机或配置 MCP 网关。配对前可限定工作区、引擎、模型和操作权限，配对后可随时调整或撤销授权。
- **Android 客户端** — 扫描桌面端二维码或粘贴 `sbpair2:` 配对码，即可在手机上查看流式输出、发送消息和处理审批。前台服务在应用退到后台时维持连接，点击任务完成或待审批的系统通知可直达对应会话。
- **外部 MCP 网关** — 通过 Streamable HTTP 接入 ChatGPT Dot、Claude Desktop、Cursor、n8n 等客户端。支持 MCP Events 的客户端可订阅消息、任务完成和待审批事件，无需轮询。
- **远端会话与文件** — 在侧栏点击远端工作区旁的 `+` 新建会话，实时查看输出、停止当前任务或调整该会话的模型与思考强度。右栏可在授权目录内只读浏览文件、预览内容并查看已确认的变更。
- **长会话自动保养** — 本地会话默认关闭保养。点击输入框底部用量条最右侧的「保养」即可为当前会话开启。按默认设置，上下文用量达到 75% 后，工作台会在安全点压缩上下文。累计压缩 3 次后，下一次保养会切换到新的引擎会话，保留原会话 ID、聊天记录和子会话监听。点击 `?` 可查看当前阈值并进入设置。
- **安全的应用内更新** — 启动时可自动检查新版本，下载安装包后强制对照发布清单校验 SHA-256。

## 架构

[GPUI 桌面端](./crates/app)与[核心运行时](./crates/core)运行在同一原生进程中。[Harness 适配层](./crates/core/src/harness)将各引擎的原生协议映射为统一的会话命令与事件流，接入新 Harness 时可直接复用现有的会话树、输入坞与审批界面。

```mermaid
flowchart LR
    subgraph Local["本地进程"]
        UI["sb · GPUI"] <-->|"UiCommand / CoreEvent"| Core["CoreRuntime"]
    end

    CLI["sb-cli"] <-->|"本地控制管道"| Core
    MCP["MCP 客户端"] <-->|"Streamable HTTP"| Core
    Core <--> DB[("SQLite · FTS5")]

    subgraph Adapters["Harness 适配层"]
        A["统一适配层"]
        A <-->|"app-server"| Codex["Codex"]
        A <-->|"ACP"| Agy["Antigravity"]
        A <-->|"RPC"| Pi["Pi"]
        A -.-> More["更多 Harness"]
    end
    Core <--> A

    subgraph Mesh["多主机协同"]
        Peer["对端主机或 Android 设备"]
        Relay["sb-relay"]
    end
    Core <-->|"直连 · mTLS 1.3"| Peer
    Core <-->|"WSS 加密帧"| Relay
    Relay <--> Peer

    classDef core fill:#0f766e,stroke:#14b8a6,color:#ffffff,stroke-width:2px
    classDef future stroke-dasharray: 4 4
    class Core core
    class More future
```

托管会话通过 [`sb-cli`](./crates/cli) 访问本地控制接口，完成子会话委派、状态读取与 Watch 注册。

配对设备可经局域网、Tailscale 或自定义公网地址直连，也可通过独立部署的 [`sb-relay`](./crates/relay) 中转。首次配对使用 `sb-pair/1` 握手，后续通信使用双向认证的 TLS 1.3（mTLS）。中转服务仅通过 WSS 转发加密帧。

[Android 客户端](./mobile/android)使用 Jetpack Compose，通过 JNI 调用 Rust 通信库 [`sb-mobile-peer-client`](./mobile/peer-client)，复用桌面端的配对与会话协议。流式对话以 60 fps 为渲染目标。

## 安装

| 平台 | [v0.1.9 预构建包](https://github.com/biground/SchrodingerBox/releases/tag/v0.1.9) | 安装方式 |
| --- | --- | --- |
| Windows x64 | [安装程序](https://github.com/biground/SchrodingerBox/releases/download/v0.1.9/sb-windows-x64-v0.1.9-setup.exe) · [便携包](https://github.com/biground/SchrodingerBox/releases/download/v0.1.9/sb-windows-x64-v0.1.9.zip) | 运行安装程序，或完整解压便携包。 |
| Ubuntu / Debian x64 | [Debian 包](https://github.com/biground/SchrodingerBox/releases/download/v0.1.9/sb_0.1.9_amd64.deb) | `sudo apt install ./sb_0.1.9_amd64.deb` |
| Linux x64 | [tar.gz](https://github.com/biground/SchrodingerBox/releases/download/v0.1.9/sb-linux-x64-v0.1.9.tar.gz) | 解压后在目录内运行 `./install.sh`。 |
| macOS · Apple Silicon (arm64) | [App ZIP](https://github.com/biground/SchrodingerBox/releases/download/v0.1.9/sb-macos-arm64-v0.1.9.zip) · [tar.gz](https://github.com/biground/SchrodingerBox/releases/download/v0.1.9/sb-macos-arm64-v0.1.9.tar.gz) | 解压 ZIP，将 `SchrodingerBox.app` 拖入「应用程序」。命令行工具和便携版请下载 tar.gz。 |

下载后可用 [SHA256SUMS.txt](https://github.com/biground/SchrodingerBox/releases/download/v0.1.9/SHA256SUMS.txt) 校验文件完整性。

若 macOS 拦截未签名的应用，确认下载来源并校验文件后，可执行以下命令。

```sh
xattr -dr com.apple.quarantine /Applications/SchrodingerBox.app
```

### 快速开始

1. 在本机安装并登录至少一个受支持的引擎 CLI（`codex`、`agy` 或 `pi`）。
2. 启动 SchrodingerBox，点击 **添加工作区**，选择本地项目目录。
3. 在 **新建会话** 旁的菜单中选择目标 Harness，即可开始并行协作。

### 远程访问

在 **设置 → 远程访问** 中，按用途选择标签页。

- **共享本机** — 从四张通道卡片中选择自建加密中转、同一 Wi-Fi、Tailscale 或自定义公网地址。自建中转时可复制 AI 部署 Prompt。新配对默认对所有已共享工作区开放全部引擎、模型和操作权限。可展开选项逐项收紧权限，再生成一次性配对码。设备访问总开关同时控制直连与中继。
- **远程主机** — 在另一台桌面设备上粘贴 `sbpair2:` 配对码，核对权限摘要后确认连接。桌面端内置零依赖二维码生成器，供手机扫码。新版桌面端使用 `sbpair2:` 和 `sbpair1:`，仍可读取旧版 `wbpair2:` 和 `wbpair1:`。
- **MCP 网关** — 网关默认关闭。启用后，将本机地址（默认 `http://127.0.0.1:41235/mcp`）和 Bearer Token 填入客户端。页面提供通用 MCP 配置和 ChatGPT Dot 订阅 Prompt。云端客户端可通过 Tailscale Funnel 访问公开的 HTTPS 端点。

网关通过 MCP Events（SEP-3415）向订阅方推送事件。HTTPS 回调采用 Standard Webhooks 的 HMAC-SHA256 签名，并对目标地址执行 SSRF 检查。默认的 `external_reply` 模式将回复写回原会话，不会启动本地引擎或再次触发 `sb.message.created`，避免循环回复。

## 从源码构建

构建环境需提前安装 Git 与 rustup，[工具链配置](./rust-toolchain.toml)固定为 Rust `1.100.0`。Windows 需安装 MSVC C++ 生成工具与 Windows SDK；Ubuntu 可在仓库根目录执行 [`bash scripts/build-ubuntu.sh --deps-only`](./scripts/build-ubuntu.sh) 检查系统依赖。

```sh
git clone https://github.com/biground/SchrodingerBox.git
cd SchrodingerBox

# 仅构建桌面端
cargo build --release --bin sb

# 同时构建桌面端、CLI 与中继（产物位于 target/release/）
cargo build --release --workspace --bins --locked
```

macOS 在完成全量构建后，可运行 [`bash scripts/package-macos.sh --arch arm64`](./scripts/package-macos.sh) 生成 `.app` 应用包。

Android 首版支持 Android 9 及以上的 ARM64 设备。在 Windows 上准备好 JDK 17、Android SDK 35、NDK 和 Rust 的 `aarch64-linux-android` 目标后，运行 [`./scripts/build-android.ps1`](./scripts/build-android.ps1) 可生成调试 APK。

### 命令与环境变量

- **可执行文件**：`sb`、`sb-cli`、`sb-relay`（Windows 对应 `sb.exe`、`sb-cli.exe`、`sb-relay.exe`）
- **会话控制变量**：`SB_CLI_PATH`、`SB_CONTROL_PIPE`、`SB_SESSION_TOKEN`、`SB_PARENT_PID`

## 路线图

- **多 Harness 生态** — 在 Codex、Antigravity 与 Pi 之外，计划陆续接入更多主流 Coding Agent Harness，候选包括 Claude Code、Gemini CLI、OpenCode、Cursor 与 Aider。
- **Diff 审查与提交** — 在内置 Diff 视图中直接完成代码审阅与 Git 提交。
- **批量并行监听** — 提供 `watch-all`，统一追踪并汇总一组并行子任务。
- **跨 Harness 上下文交接** — 在不同引擎间无损传递最高 16 KiB 的结构化上下文。
- **原生通知与轻控通道** — 接入桌面系统原生通知与轻量 IM 控制通道。

---

详细版本记录见 [CHANGELOG.md](./CHANGELOG.md)。本项目采用 [MIT + NO CLAUDE License（MITNC-1.0）](./LICENSE)。除第 2 条定义的排除方外，个人和组织可依照许可条款使用、修改、分发和销售本项目。
