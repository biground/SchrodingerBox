# 205c | F-Stage1 Round 2 共享层串行收口单（R2-01–R2-07 + Wave 2A/2B 5 项前置契约对齐）

- 创建：2026-12-25T04:01:00+08:00
- 任务类型：heavy
- 独立审查要求：必需（DeepSeek `R-205c` + GPT 6.3 Astra Ultra `F-Stage1` Round 3）
- 实际路由：agy / gemini-4-neon / high
- 合并目标分支：feat/nsh-migration（基线 `380d701e56cc284269599a8a8a1cf2755fa95322`）
- Worktree 分支：wo/205c-stage1-r2-closure

## 允许范围（严格白名单，保持 `205a` 全量冻结）
- 仅限 `crates/app-nsh/src/` 下现有共享层文件（`window/`、`shell/`、`theme/`、`platform_open.rs`、`contracts/`、`store/`、`bridge/`）
- **绝对禁止修改**：根 `Cargo.toml`、`Cargo.lock`、`crates/app-nsh/Cargo.toml`、`crates/app-nsh/build.rs`、`third_party/**`、`crates/app/**`、`crates/core/**`、`crates/cli/**`、`crates/relay/**`、`crates/app-nsh/src/features/**`
