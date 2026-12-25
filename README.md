<div align="center">

<img src="./crates/app/assets/p4d-icon-512.png" width="88" height="88" alt="Pocket4D">

<h1>哆啦A梦的四次元口袋 · Pocket4D</h1>

<p><strong>四次元口袋里，总有刚好趁手的工具。</strong></p>

<p>原生 Rust + GPUI 开放式多 Harness 桌面平台（原 SchrodingerBox）。<br>在一个工作区里并行驱动不同 Coding Agent，统一委派、审批与结果回收。</p>

<p>
  <a href="https://github.com/biground/SchrodingerBox/releases/tag/v0.1.11"><img alt="Latest Release · v0.1.11" src="https://img.shields.io/badge/Release-v0.1.11-0D9488?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/blob/v0.1.11/rust-toolchain.toml"><img alt="Rust 1.100.0" src="https://img.shields.io/badge/Rust-1.100.0-B45309?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/tree/v0.1.11/third_party/gpui-pre"><img alt="GPUI 0.3.16" src="https://img.shields.io/badge/GPUI-0.3.16-635BDB?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/blob/v0.1.11/.github/workflows/release.yml"><img alt="Windows · Linux · macOS" src="https://img.shields.io/badge/Platform-Windows_%7C_Linux_%7C_macOS-334155?style=flat-square"></a>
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
  <img src="./docs/assets/hero-showcase.png" alt="Pocket4D 多引擎并行委派树、一体式磁吸输入坞与跨主机协同桌面界面预览" width="100%">
</p>

---

Pocket4D（哆啦A梦的四次元口袋，`p4d`）是多引擎桌面工作台，通过各引擎的官方 CLI 协议调度 Coding Agent，不拦截或改写 Harness 发往模型服务的请求。每条会话可独立选择引擎，共用会话树、子会话委派、人工审批与本地索引。

| Harness | 接入协议 | 适配器 | 状态 |
| --- | --- | --- | --- |
| **Codex** | `app-server` | [`codex.rs`](./crates/core/src/harness/codex.rs) | 首批内置 |
| **Antigravity**（`agy`） | `ACP` | [`agy.rs`](./crates/core/src/harness/agy.rs) | 首批内置 |
| **Pi** | `RPC` | [`pi.rs`](./crates/core/src/harness/pi.rs) | 首批内置 |
| **更多主流 Harness** | 开放适配层 | [`crates/core/src/harness`](./crates/core/src/harness) | 持续接入中（见[路线图](#路线图)） |

## 核心能力

- **并行委派与会话树** — 子会话可继续派发任务，侧栏展示完整的委派层级。Git worktree 可隔离并发改动。注册持久化 [Watch](./crates/core/src/watch) 后，子会话结束时会自动唤醒父会话汇总结果。
- **桌面布局** — 设置窗口默认大小为 1200×800，可拖动边缘调整。侧栏运行摘要限一行，悬停提示中的标题和摘要也各限一行。超长命令会截断，工具卡保留原文。
- **统一输入坞** — 切换模型、编辑排队消息，或拖入其他会话来引用上下文。只有批注时也可按 `Enter` 提交。按 `Ctrl+Enter`（macOS 用 `Cmd+Enter`）可跳过队列，立即发送草稿或向运行中的任务追加纠偏指令（Steer）。
- **[输入框智能预测](#输入框智能预测)** — 输入前缀后，输入框会在本地匹配常用历史短句和改动文件名，不消耗模型 Token。可另行开启主模型预测，在输入框为空时就看到建议的追问。
- **右栏与全局草稿纸** — 「审阅」「文件」「会话」「草稿纸」四个标签常驻右栏。草稿纸可跨会话保存和复用正文与附件。调入草稿时，若输入框已有内容，可先另存再替换。
- **聊天文件定位** — 点击聊天中的本地路径或 `file:///` 链接，右栏会展开「文件」并高亮目标，不再自动启动系统默认程序。即使 `dist/` 被 Git 忽略，也能定位其中的 `.apk` 等构建产物。工作区外的文件仅提供手动定位或打开操作。
- **引用、批注与侧栏解释** — 选中正文即可引用、批注，或用 `/btw` 在独立的只读会话中追问。侧栏对话不写入主会话历史，可按需将结论引用回主会话。
- **本地检索与用量账本** — 内置 SQLite FTS5 全文索引，覆盖用户消息与助手最终回复；本地用量账本按时间窗口汇总 Token 与估算费用，支持导出 CSV。
- **额度面板与消耗预测** — 480 px 图标化额度浮层统一展示 Antigravity 与 Codex 窗口卡片，带 2 px 时间基线刻度、按当前速率计算的耗尽倒计时或重置余量、本地费用反推，以及单行上下文、费用与输出速率遥测。
- **后台看门狗巡检** — 自动发现长时间停滞的会话，并可调用模型二次复核；正在等待人工审批的会话不会计入超时。
- **远程访问** — 在「设置 → 远程访问」中共享本机、连接远程主机或配置 MCP 网关。配对前可限定工作区、引擎、模型和操作权限，配对后可随时调整或撤销授权。
- **Android 客户端 v2** — 扫描桌面端二维码或粘贴 `p4dpair2:`（兼容旧版 `sbpair2:` / `wbpair2:`）配对码，即可查看流式输出、发送消息和处理审批。前台服务维持后台连接，点击完成或审批通知可直达会话。
- **Android 主题与会话列表** — 深色哑光石墨与浅色暖纸两套主题沿用桌面配色。首页默认只列主会话，在会话内展开「子会话」抽屉可查看委派层级、筛选「待处理」或查看当前工作区的「定时与自动」任务。
- **Android 文件预览与下载** — 经[桌面端授权](#远程访问)后，可在应用内预览并下载图片、PDF、文本（含代码和 Markdown）及 HTML 文件。HTML 在禁用脚本和网络访问的沙箱中显示。
- **外部 MCP 网关** — 通过 Streamable HTTP 接入 ChatGPT Dot、Claude Desktop、Cursor、n8n 等客户端。支持 MCP Events 的客户端可订阅消息、任务完成和待审批事件，无需轮询。
- **远端会话与文件** — 在侧栏点击远端工作区旁的 `+` 新建会话，实时查看输出、停止当前任务或调整该会话的模型与思考强度。右栏可在授权目录内只读浏览文件、预览内容并查看已确认的变更。
- **长会话自动保养** — 本地会话默认关闭保养。点击输入框底部用量条最右侧的「保养」即可为当前会话开启。按默认设置，上下文用量达到 75% 后，工作台会在安全点压缩上下文。累计压缩 3 次后，下一次保养会切换到新的引擎会话，保留原会话 ID、聊天记录和子会话监听。点击 `?` 可查看当前阈值并进入设置。
- **长运行资源治理** — 桌面端限制视口外 Markdown 实体缓存，并将已完工的工具大载荷卸载至匿名临时文件；空闲子委派会话可自动提前回收，Antigravity 后台任务、双队列出队与跨轮执行计划均结合原生状态校验，避免长时间运行下的内存滞留与假运行积压。
- **安全的应用内更新** — 启动时可自动检查新版本，下载安装包后强制对照发布清单校验 SHA-256。

## 架构

[GPUI 桌面端](./crates/app)与[核心运行时](./crates/core)运行在同一原生进程中。[Harness 适配层](./crates/core/src/harness)将各引擎的原生协议映射为统一的会话命令与事件流，接入新 Harness 时可直接复用现有的会话树、输入坞与审批界面。

```mermaid
flowchart LR
    subgraph Local["本地进程"]
        UI["p4d · GPUI"] <-->|"UiCommand / CoreEvent"| Core["CoreRuntime"]
    end

    CLI["p4d-cli"] <-->|"本地控制管道"| Core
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
        Relay["p4d-relay"]
    end
    Core <-->|"直连 · mTLS 1.3"| Peer
    Core <-->|"WSS 加密帧"| Relay
    Relay <--> Peer

    classDef core fill:#0f766e,stroke:#14b8a6,color:#ffffff,stroke-width:2px
    classDef future stroke-dasharray: 4 4
    class Core core
    class More future
```

托管会话通过 [`p4d-cli`](./crates/cli) 访问本地控制接口，完成子会话委派、状态读取与 Watch 注册。

配对设备可经局域网、Tailscale 或自定义公网地址直连，也可通过独立部署的 [`p4d-relay`](./crates/relay) 中转（详见[自建中继部署指南](./docs/selfhost-relay.md)）。首次配对使用 `sb-pair/1` 握手，后续通信使用双向认证的 TLS 1.3（mTLS）。中转服务仅通过 WSS 转发加密帧。

[Android 客户端](./mobile/android)使用 Jetpack Compose，通过 JNI 调用 Rust 通信库 [`p4d-mobile-peer-client`](./mobile/peer-client)，复用桌面端的配对与会话协议。流式对话以 60 fps 为渲染目标。

## 安装

> 从旧版 SchrodingerBox 原地升级到 Pocket4D（`p4d`）时，桌面端与 Android 端均会自动保留并迁移本地数据库、Ed25519 设备身份、配对主机与偏好设置。`v0.1.11` 为更名前的已发布版本；后续新版本将产出 `p4d-*` / `Pocket4D.app` 安装包。

| 平台 | [v0.1.11 历史发布包](https://github.com/biground/SchrodingerBox/releases/tag/v0.1.11) | 安装方式 |
| --- | --- | --- |
| Windows x64 | [安装程序](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-windows-x64-v0.1.11-setup.exe) · [便携包](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-windows-x64-v0.1.11.zip) | 运行安装程序，或完整解压便携包。 |
| Ubuntu / Debian x64 | [Debian 包](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb_0.1.11_amd64.deb) | `sudo apt install ./p4d_*_amd64.deb`（旧版为 `sb_*_amd64.deb`） |
| Linux x64 | [tar.gz](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-linux-x64-v0.1.11.tar.gz) | 解压后在目录内运行 `./install.sh`。 |
| macOS · Apple Silicon (arm64) | [App ZIP](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-macos-arm64-v0.1.11.zip) · [tar.gz](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-macos-arm64-v0.1.11.tar.gz) | 解压 ZIP，将 `Pocket4D.app`（旧版为 `SchrodingerBox.app`）拖入「应用程序」。命令行工具和便携版请下载 tar.gz。 |

下载后可用 [SHA256SUMS.txt](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/SHA256SUMS.txt) 校验文件完整性。

若 macOS 拦截未签名的应用，确认下载来源并校验文件后，可执行以下命令。

```sh
xattr -dr com.apple.quarantine /Applications/Pocket4D.app
```

### 快速开始

1. 在本机安装并登录至少一个受支持的引擎 CLI（`codex`、`agy` 或 `pi`）。
2. 启动 Pocket4D（`p4d`），点击 **添加工作区**，选择本地项目目录。
3. 在 **新建会话** 旁的菜单中选择目标 Harness，即可开始并行协作。

### 输入框智能预测

本地补全仅在输入前缀后显示灰字。在 **设置 → 外观与动效 → 输入框** 中可开启「主模型智能预测」（默认关闭）。主模型在用户发起的主会话中随回复生成追问建议，无需额外调用。启用预测的回合预计增加 **180–230 个输入 Token** 和 **50–90 个输出 Token**，实际用量取决于模型和候选长度。

- **切换** — 有多个候选时，点击 `1/3 ›` 切到下一条，或按 `Alt+[`、`Alt+]` 前后切换。模型候选按会话缓存，直到下一条消息发送成功。输入一半再全部删除，原来的灰字会立即恢复。
- **接受与撤回** — 按 `Tab` 接受灰字，按一次 `Ctrl+Z` 即可撤回整次补全。输入法正在组词或 `@`、`/` 菜单打开时，补全不会接管 `Tab`。按 `Esc` 仅隐藏当前提示，修改输入后可再次显示。

Codex、Pi 和 Agy 使用专用哨兵标记分隔预测内容。工作台在流式渲染前过滤预测内容，避免候选在正文中闪现。保存和回放会话时也会过滤。引擎原生 CLI 历史仍可能保留预测信息。

### 远程访问

在 **设置 → 远程访问** 中，按用途选择标签页。

- **共享本机** — 可选择自建加密中转、同一 Wi-Fi、Tailscale 或自定义公网地址。自建中转时可复制 AI 部署 Prompt。新配对默认开放所有已共享工作区、引擎、模型和基础操作。生成一次性配对码前可限制授权范围。设备访问总开关同时控制直连与中继。
- **读取文件原件** — 此权限（`allow_read_file_bytes`）独立授权，默认关闭。要在 Android 上读取原件，请在「共享本机」中启用「限制访问范围」，展开细粒度权限，勾选「读取文件原件」。传输仅限授权工作区，每块最多 192 KiB，单个文件上限 16 MiB，并校验 SHA-256。
- **远程主机** — 在另一台桌面设备上粘贴 `p4dpair2:` 配对码，核对权限摘要后确认连接。桌面端内置零依赖二维码生成器，供手机扫码。新版桌面端生成 `p4dpair2:` 和 `p4dpair1:`，仍完全兼容旧版 `sbpair2:`、`sbpair1:`、`wbpair2:` 和 `wbpair1:`。
- **MCP 网关** — 网关默认关闭。启用后，将本机地址（默认 `http://127.0.0.1:41235/mcp`）和 Bearer Token 填入客户端。页面提供通用 MCP 配置和 ChatGPT Dot 订阅 Prompt。云端客户端可通过 Tailscale Funnel 访问公开的 HTTPS 端点。

网关通过 MCP Events（SEP-3415）向订阅方推送事件。HTTPS 回调采用 Standard Webhooks 的 HMAC-SHA256 签名，并对目标地址执行 SSRF 检查。默认的 `external_reply` 模式将回复写回原会话，不会启动本地引擎或再次触发 `p4d.message.created`，避免循环回复。

## 从源码构建

构建环境需提前安装 Git 与 rustup，[工具链配置](./rust-toolchain.toml)固定为 Rust `1.100.0`。Windows 需安装 MSVC C++ 生成工具与 Windows SDK；Ubuntu 可在仓库根目录执行 [`bash scripts/build-ubuntu.sh --deps-only`](./scripts/build-ubuntu.sh) 检查系统依赖。

```sh
git clone https://github.com/biground/SchrodingerBox.git
cd SchrodingerBox

# 仅构建桌面端
cargo build --release --bin p4d

# 同时构建桌面端、CLI 与中继（产物位于 target/release/）
cargo build --release --workspace --bins --locked
```

macOS 在完成全量构建后，可运行 [`bash scripts/package-macos.sh --arch arm64`](./scripts/package-macos.sh) 生成 `Pocket4D.app` 应用包。

Android 客户端支持 Android 9 及以上的 ARM64 设备。在 Windows 上准备好 JDK 17、Android SDK 35、NDK 和 Rust 的 `aarch64-linux-android` 目标后，运行 [`./scripts/build-android.ps1`](./scripts/build-android.ps1) 可生成调试 APK。

### 命令与环境变量

- **可执行文件**：`p4d`、`p4d-cli`、`p4d-relay`（Windows 对应 `p4d.exe`、`p4d-cli.exe`、`p4d-relay.exe`）
- **会话控制变量**：`P4D_CLI_PATH`、`P4D_CONTROL_PIPE`、`P4D_SESSION_TOKEN`、`P4D_PARENT_PID`（读取时向后兼容旧版 `SB_*` 与 `WORKBENCH_*`）
- **用户数据目录**：`~/.p4d/` 与平台数据目录 `p4d/`（首次启动时自动从旧版平滑迁移，保留 `peer_identity/`、SQLite/WAL、附件与配置）

## 路线图

- **多 Harness 生态** — 在 Codex、Antigravity 与 Pi 之外，计划陆续接入更多主流 Coding Agent Harness，候选包括 Claude Code、Gemini CLI、OpenCode、Cursor 与 Aider。
- **Diff 审查与提交** — 在内置 Diff 视图中直接完成代码审阅与 Git 提交。
- **批量并行监听** — 提供 `watch-all`，统一追踪并汇总一组并行子任务。
- **跨 Harness 上下文交接** — 在不同引擎间无损传递最高 16 KiB 的结构化上下文。
- **原生通知与轻控通道** — 接入桌面系统原生通知与轻量 IM 控制通道。

---

详细版本记录见 [CHANGELOG.md](./CHANGELOG.md)。本项目采用 [MIT + NO CLAUDE License（MITNC-1.0）](./LICENSE)。除第 2 条定义的排除方外，个人和组织可依照许可条款使用、修改、分发和销售本项目。
