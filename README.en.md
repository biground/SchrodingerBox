<div align="center">

<img src="./crates/app/assets/p4d-icon-512.png" width="88" height="88" alt="Pocket4D">

<h1>Pocket4D · 哆啦A梦的四次元口袋</h1>

<p><strong>Every tool you need, right inside a four-dimensional pocket.</strong></p>

<p>An open, native Rust &amp; GPUI platform for coding agent harnesses (formerly SchrodingerBox).<br>Run different agents side by side in one workspace with unified delegation, approvals, and result collection.</p>

<p>
  <a href="https://github.com/biground/SchrodingerBox/releases/tag/v0.1.11"><img alt="Latest Release · v0.1.11" src="https://img.shields.io/badge/Release-v0.1.11-0D9488?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/blob/v0.1.11/rust-toolchain.toml"><img alt="Rust 1.100.0" src="https://img.shields.io/badge/Rust-1.100.0-B45309?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/tree/v0.1.11/third_party/gpui-pre"><img alt="GPUI 0.3.16" src="https://img.shields.io/badge/GPUI-0.3.16-635BDB?style=flat-square"></a>
  <a href="https://github.com/biground/SchrodingerBox/blob/v0.1.11/.github/workflows/release.yml"><img alt="Windows · Linux · macOS" src="https://img.shields.io/badge/Platform-Windows_%7C_Linux_%7C_macOS-334155?style=flat-square"></a>
  <a href="./LICENSE"><img alt="License · MITNC-1.0" src="https://img.shields.io/badge/License-MITNC--1.0-0F766E?style=flat-square"></a>
</p>

<p>
  <a href="./README.md">简体中文</a> · <strong>English</strong> · <a href="./CHANGELOG.md">Changelog</a>
</p>

<p>
  <a href="#features">Features</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#install">Install</a> ·
  <a href="#build-from-source">Build from source</a> ·
  <a href="#roadmap">Roadmap</a>
</p>

</div>

<p align="center">
  <img src="./docs/assets/hero-showcase.png" alt="Pocket4D desktop preview showing multi-harness parallel delegation tree, unified composer dock, and cross-host collaboration" width="100%">
</p>

---

Pocket4D (`p4d`) is a desktop workbench that schedules coding agents through each harness’s official CLI protocol. It leaves requests from the harness to the model provider untouched. Choose a harness for each session and share one session tree, delegation workflow, approval flow, and local search index.

| Harness | Protocol | Adapter | Status |
| --- | --- | --- | --- |
| **Codex** | `app-server` | [`codex.rs`](./crates/core/src/harness/codex.rs) | Built-in |
| **Antigravity** (`agy`) | `ACP` | [`agy.rs`](./crates/core/src/harness/agy.rs) | Built-in |
| **Pi** | `RPC` | [`pi.rs`](./crates/core/src/harness/pi.rs) | Built-in |
| **More harnesses** | Open adapter layer | [`crates/core/src/harness`](./crates/core/src/harness) | Planned (see [Roadmap](#roadmap)) |

## Features

- **Parallel delegation & session tree** — Child sessions can delegate further. The sidebar shows the full hierarchy, and Git worktrees isolate concurrent edits. Register a persistent [Watch](./crates/core/src/watch) to wake the parent automatically when a child finishes.
- **Desktop layout** — The resizable settings window opens at 1200×800 by default. The sidebar limits running summaries and each title or summary in a hover tooltip to one line. Tool cards retain the full command.
- **Unified composer** — Switch models, edit queued messages, or drag in another session to reference its context. Press `Enter` to submit a draft containing only annotations. Use `Ctrl+Enter` (`Cmd+Enter` on macOS) to bypass the queue and send the draft immediately or steer a running turn.
- **[Composer predictions](#composer-predictions)** — Type a prefix to match frequent phrases from your history or the names of changed files. Local completions use no model tokens. Opt into predictions from the main model to see suggested follow-ups even when the composer is empty.
- **Right panel & global scratchpad** — Four tabs stay visible in the right panel. **Review**, **Files**, and **Session** follow the current session. **Scratchpad** saves text and attachments for reuse across sessions. If the composer already contains a draft, you can save it before replacing it.
- **File links in chat** — Click a local path or `file:///` link to reveal and highlight the target in **Files** without launching the system’s default app. This also works for build artifacts such as `.apk` files in Git-ignored directories like `dist/`. Files outside the workspace require an explicit action to locate or open.
- **Quotes, annotations & side conversations** — Select text to quote it, annotate it, or ask follow-up questions in a separate read-only `/btw` session. The exchange stays out of the main session history. You can quote the conclusion back in the main session.
- **Local search & usage ledger** — SQLite FTS5 indexes user prompts and final assistant replies locally. Track token counts and estimated spend across custom date ranges, then export to CSV.
- **Quota panel & pace forecast** — The 480 px icon-first quota popover displays unified Antigravity and Codex window cards with a 2 px remaining-time baseline tick, pace-based depletion ETA or headroom estimates, local spend back-calculation, and a single-row context, cost, and speed telemetry strip.
- **Background watchdog** — Detects stalled sessions and can ask a model for a second opinion. Sessions waiting on human approval are exempt from timeouts.
- **Remote access** — Open **Settings → Remote access** to share this computer, connect to a remote host, or configure the MCP gateway. Limit workspaces, harnesses, models, and actions before pairing. Edit or revoke access at any time.
- **Android client v2** — Scan the desktop QR code or paste a `p4dpair2:` code (legacy `sbpair2:` / `wbpair2:` codes remain supported) to follow streaming output, send messages, and handle approvals. A foreground service keeps the connection open in the background. Tap a completion or approval notification to open the session.
- **Android themes & sessions** — The dark matte graphite and light warm paper themes match the desktop palette. Home shows only main sessions by default. Open the **Subsessions** drawer inside a session to browse the delegation tree, filter by **Pending**, or view **Scheduled & automated** tasks for the workspace.
- **Android file previews & downloads** — With [desktop permission](#remote-access), the native viewer lets you preview and download images, PDFs, text (including code and Markdown), and HTML. The HTML sandbox disables scripts and network access.
- **External MCP gateway** — Connect clients such as ChatGPT Dot, Claude Desktop, Cursor, and n8n over Streamable HTTP. Clients that support MCP Events can subscribe to new messages, task completions, and approval requests without polling.
- **Remote sessions & files** — Click `+` next to a remote workspace in the sidebar to start a session. Follow streaming output, stop a running turn, or change the model and reasoning effort for that session. The right panel offers read-only browsing, file previews, and a list of confirmed changes within authorized directories.
- **Long-session maintenance** — Off by default. Turn on **Maintenance** (`保养`) at the far right of the usage bar below the composer for an individual local session. By default, compaction runs at a safe point once context usage reaches 75%. After three compactions, the next maintenance cycle starts a fresh native session while keeping the same session ID, history, and child watches. Click `?` to see the current thresholds and open settings.
- **Long-run resource control** — The desktop app bounds off-screen Markdown entity caches and offloads large completed tool payloads to anonymous temp files. Safely idle delegated sessions reclaim early, and Antigravity background task tracking, dual-queue dequeuing, and cross-turn plans verify against native state to prevent memory growth and stuck runs over long sessions.
- **Verified in-app updates** — Checks for new releases on startup and verifies downloaded installers against published SHA-256 checksums.

## Architecture

The [GPUI desktop app](./crates/app) and [core runtime](./crates/core) run inside a single native process. The [harness adapter layer](./crates/core/src/harness) translates each engine's native wire protocol into a shared set of session commands and events, letting new integrations reuse the session tree, composer, and approval UI.

```mermaid
flowchart LR
    subgraph Local["Local Process"]
        UI["p4d · GPUI"] <-->|"UiCommand / CoreEvent"| Core["CoreRuntime"]
    end

    CLI["p4d-cli"] <-->|"Control Pipe"| Core
    MCP["MCP Client"] <-->|"Streamable HTTP"| Core
    Core <--> DB[("SQLite · FTS5")]

    subgraph Adapters["Harness Adapter Layer"]
        A["Unified Adapters"]
        A <-->|"app-server"| Codex["Codex"]
        A <-->|"ACP"| Agy["Antigravity"]
        A <-->|"RPC"| Pi["Pi"]
        A -.-> More["More Harnesses"]
    end
    Core <--> A

    subgraph Mesh["Multi-Host Mesh"]
        Peer["Paired Host or Android Device"]
        Relay["p4d-relay"]
    end
    Core <-->|"Direct · mTLS 1.3"| Peer
    Core <-->|"WSS · Encrypted Frames"| Relay
    Relay <--> Peer

    classDef core fill:#0f766e,stroke:#14b8a6,color:#ffffff,stroke-width:2px
    classDef future stroke-dasharray: 4 4
    class Core core
    class More future
```

Managed sessions talk to the local control pipe through [`p4d-cli`](./crates/cli) to delegate child sessions, read state, and register watches.

Paired devices can connect directly over a LAN, Tailscale, or a custom public address, or use a self-hosted [`p4d-relay`](./crates/relay) (see [Self-Hosted Relay Guide](./docs/selfhost-relay.md)). Initial pairing uses the `sb-pair/1` handshake. Subsequent connections use mutual TLS 1.3 (mTLS). The relay forwards only encrypted frames over WSS.

The [Android client](./mobile/android) uses Jetpack Compose and calls the Rust [`p4d-mobile-peer-client`](./mobile/peer-client) library through JNI to share the desktop pairing and session protocols. The conversation view targets 60 fps while streaming.

## Install

> Upgrading in place from legacy SchrodingerBox to Pocket4D (`p4d`) automatically preserves and migrates your local SQLite database, Ed25519 peer identity, paired hosts, and preferences on both desktop and Android. `v0.1.11` is the last pre-rebrand release; subsequent releases ship `p4d-*` packages and `Pocket4D.app`.

| Platform | [v0.1.11 historical downloads](https://github.com/biground/SchrodingerBox/releases/tag/v0.1.11) | Installation |
| --- | --- | --- |
| Windows x64 | [Installer](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-windows-x64-v0.1.11-setup.exe) · [Portable ZIP](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-windows-x64-v0.1.11.zip) | Run the installer, or extract the full archive. |
| Ubuntu / Debian x64 | [Debian package](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb_0.1.11_amd64.deb) | `sudo apt install ./p4d_*_amd64.deb` (or `sb_*_amd64.deb` for legacy releases) |
| Linux x64 | [tar.gz](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-linux-x64-v0.1.11.tar.gz) | Extract the archive and run `./install.sh`. |
| macOS · Apple Silicon (arm64) | [App ZIP](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-macos-arm64-v0.1.11.zip) · [tar.gz](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/sb-macos-arm64-v0.1.11.tar.gz) | Extract the ZIP and drag `Pocket4D.app` (formerly `SchrodingerBox.app`) to Applications. Use the tar.gz archive for the CLI and portable binaries. |

Verify downloads against [SHA256SUMS.txt](https://github.com/biground/SchrodingerBox/releases/download/v0.1.11/SHA256SUMS.txt).

If macOS blocks the unsigned app, verify the download source and checksum before running this command.

```sh
xattr -dr com.apple.quarantine /Applications/Pocket4D.app
```

### Quick start

1. Install and sign in to at least one supported agent CLI locally (`codex`, `agy`, or `pi`).
2. Launch Pocket4D (`p4d`), click **Add workspace** (`添加工作区`), and select a project directory.
3. Choose a harness from the menu next to **New session** (`新建会话`) to start working.

### Composer predictions

Local suggestions appear as gray text once you type a prefix. To get follow-up suggestions, enable **Main model predictions** (`主模型智能预测`) under **Settings → Appearance & motion → Composer**. This option is off by default. In main sessions you start, the model generates suggestions alongside its reply without an extra call. Expect about **180–230 additional input tokens** and **50–90 additional output tokens** per eligible turn, depending on the model and suggestion length.

- **Cycle** — Click `1/3 ›` to see the next suggestion, or use `Alt+[` and `Alt+]` to move backward and forward. Each session keeps its model suggestions until you send another message. Clear a partially typed draft to restore the previous suggestion immediately.
- **Accept or undo** — Press `Tab` to accept the gray text. One `Ctrl+Z` undoes the entire completion. IME composition and open `@` or `/` menus take priority over completion. Press `Esc` to hide the suggestion until you edit the draft.

For Codex, Pi, and Agy, dedicated sentinel markers separate predictions from the reply. Pocket4D filters predictions before rendering streamed text to prevent them from flashing in the reply. It also filters them when saving and replaying conversations. The underlying CLI may retain prediction data in its own history.

### Remote access

Open **Settings → Remote access** (`远程访问`) and choose a tab.

- **Share this computer** (`共享本机`) — Choose a self-hosted encrypted relay, the same Wi-Fi network, Tailscale, or a custom public address. For a self-hosted relay, you can copy an AI deployment prompt. New grants include all shared workspaces, harnesses, models, and basic actions by default. Narrow the scope before generating a single-use code. The device access switch controls both direct and relayed connections.
- **Read original files** (`读取文件原件`) — This separate permission (`allow_read_file_bytes`) is off by default. To let Android read original files, open **Share this computer**, enable **Restrict access** (`限制访问范围`), expand the individual permissions, and select **Read original files**. Transfers stay within authorized workspaces and use SHA-256 verification, with a maximum of 192 KiB per chunk and 16 MiB per file.
- **Remote hosts** (`远程主机`) — On another desktop, paste the `p4dpair2:` code and review the permissions before connecting. The desktop app includes a dependency-free QR code generator for mobile pairing. It issues `p4dpair2:` and `p4dpair1:` codes and still accepts legacy `sbpair2:`, `sbpair1:`, `wbpair2:`, and `wbpair1:` codes.
- **MCP gateway** (`MCP 网关`) — The gateway is off by default. Enable it and enter the local endpoint (default `http://127.0.0.1:41235/mcp`) and Bearer token in your client. The tab includes a generic MCP configuration and a ChatGPT Dot subscription prompt. For cloud clients, use Tailscale Funnel to expose a public HTTPS endpoint.

The gateway pushes events to subscribers via MCP Events (SEP-3415). It signs HTTPS callbacks with HMAC-SHA256 using Standard Webhooks and checks callback destinations for SSRF. The default `external_reply` mode writes back to the original session without starting the local harness or emitting another `p4d.message.created` event, preventing reply loops.

## Build from source

Install Git and rustup; the [toolchain file](./rust-toolchain.toml) pins Rust `1.100.0`. Windows requires the MSVC C++ build tools and Windows SDK. On Ubuntu, run [`bash scripts/build-ubuntu.sh --deps-only`](./scripts/build-ubuntu.sh) from the repository root to verify system dependencies.

```sh
git clone https://github.com/biground/SchrodingerBox.git
cd SchrodingerBox

# Build the desktop app only
cargo build --release --bin p4d

# Build the desktop app, CLI, and relay (outputs in target/release/)
cargo build --release --workspace --bins --locked
```

On macOS, run [`bash scripts/package-macos.sh --arch arm64`](./scripts/package-macos.sh) after a full workspace build to produce a `Pocket4D.app` bundle.

The Android client supports ARM64 devices running Android 9 or later. On Windows, install JDK 17, Android SDK 35, the NDK, and the `aarch64-linux-android` Rust target, then run [`./scripts/build-android.ps1`](./scripts/build-android.ps1) to build a debug APK.

### Binaries & environment

- **Executables:** `p4d`, `p4d-cli`, `p4d-relay` (`p4d.exe`, `p4d-cli.exe`, `p4d-relay.exe` on Windows)
- **Session control variables:** `P4D_CLI_PATH`, `P4D_CONTROL_PIPE`, `P4D_SESSION_TOKEN`, `P4D_PARENT_PID` (reads fall back to legacy `SB_*` and `WORKBENCH_*`)
- **User data directories:** `~/.p4d/` and platform data directory `p4d/` (automatically migrated from legacy installs on startup, preserving `peer_identity/`, SQLite/WAL, attachments, and preferences)

## Roadmap

- **Broader harness support** — Expand beyond Codex, Antigravity, and Pi; candidates include Claude Code, Gemini CLI, OpenCode, Cursor, and Aider.
- **In-app diff review & commits** — Review changes and commit to Git directly from the diff view.
- **Batch task tracking** — Coordinate groups of parallel child tasks with `watch-all`.
- **Cross-harness context handoff** — Transfer up to 16 KiB of structured context between harnesses without loss.
- **Native notifications & lightweight control** — Add native desktop notifications and a lightweight messaging control channel.

---

See [CHANGELOG.md](./CHANGELOG.md) for release history. Pocket4D is licensed under the [MIT + NO CLAUDE License (MITNC-1.0)](./LICENSE). Anyone except the Excluded Parties defined in Section 2 may use, modify, distribute, and sell the work under the terms of the license.
