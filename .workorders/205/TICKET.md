# 205 | Stage 1 大模块 #5：Core↔NSH 60 tok/s 响应式桥接、双窗共享 Signal Store、三栏光学骨架与 11 个 Stage 2 零冲突功能插槽

- 创建：2026-12-25T01:29:00+08:00
- 任务类型：heavy
- 独立审查要求：必需（DeepSeek `R-*` + Stage 1 里程碑 GPT 6.3 Astra Ultra `F-Stage1` 完整功能审核）
- 实际路由：agy / gemini-4-neon / high
- 合并目标分支：feat/nsh-migration
- Worktree 分支：wo/205-bridge-layout-shell（基准 `wo/204-theme-window-tray` @ `50b7673`）
- Worktree 路径：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205-bridge-layout-shell`
- 执行会话（Neon high）：`thr-1a2a91a185c-58`（`del-1a2a91a185c-57` / `watch-1a2a91a185c-60`）
- 依赖单：200（已完成）、201（已合入）、204（审查中流水线重叠放行）

## 允许范围
- `crates/app-nsh/src/bridge/**`
- `crates/app-nsh/src/store/**`
- `crates/app-nsh/src/contracts/**`
- `crates/app-nsh/src/shell/**`
- `crates/app-nsh/src/features/**`（仅 `features/mod.rs` 与 11 个子域空壳 `mod.rs`）
- `crates/app-nsh/src/lib.rs`
- `crates/app-nsh/src/main.rs`
- `crates/app-nsh/src/runtime.rs`
- `crates/app-nsh/Cargo.toml`
