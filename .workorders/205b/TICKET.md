# 205b | F-Stage1 预备单 B（F1–F7 + F8 应用侧 + 30 分钟微调）：共享层彻底清零以放行 Stage 2 扇出

- 创建：2026-12-25T03:06:00+08:00
- 任务类型：heavy
- 独立审查要求：必需（DeepSeek `R-205b` + GPT 6.3 Astra Ultra `F-Stage1` Round 2）
- 实际路由：agy / gemini-4-neon / high
- 合并目标分支：feat/nsh-migration（基线 `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`）
- Worktree 分支：wo/205b-f1-f7-shared-prep

## 允许范围（严格白名单，与 `205a` 零重叠）
- `crates/app-nsh/src/**`（严禁修改 `Cargo.toml`、`Cargo.lock`、`build.rs`、`third_party/**`、`crates/app/**`、`crates/core/**`）
