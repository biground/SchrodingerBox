# 205d | F-Stage1 Round 3 共享层最终收口单（R2-03/04/05/06 四组 P1 + Prep-B/E 与退出/零行守卫）

- 创建：2026-12-25T08:52:00+08:00
- 任务类型：heavy
- 独立审查要求：必需（DeepSeek `R-205d` + GPT 6.3 Astra Ultra `F-Stage1` Round 4）
- 实际路由：agy / gemini-4-neon / high
- 合并目标分支：feat/nsh-migration（基线 `06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2`）
- Worktree 分支：wo/205d-stage1-r3-closure

## 允许范围（严格白名单，仅限 42 份冻结父文件中的 `crates/app-nsh/src/` 共享源文件）
- 仅限 `crates/app-nsh/src/` 既有共享层父文件（`bridge/**`、`store/**`、`contracts/**`、`shell/**`、`theme/**`、`window/**`）
- **绝对禁止修改**：`Cargo.toml`、`Cargo.lock`、`crates/app-nsh/Cargo.toml`、`crates/app-nsh/build.rs`、`third_party/**`、`crates/app/**`、`crates/core/**`、`crates/cli/**`、`crates/relay/**`、`crates/app-nsh/src/features/**`（`205a` 已签收零改动！）
