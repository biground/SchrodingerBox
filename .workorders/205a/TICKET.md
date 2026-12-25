# 205a | F-Stage1 预备单 A（F8）：补齐同源 NSH 三端 Vendor、Patch、直接依赖与 `build.rs`

- 创建：2026-12-25T03:06:00+08:00
- 任务类型：heavy
- 独立审查要求：必需（DeepSeek `R-205a` + GPT 6.3 Astra Ultra `F-Stage1` Round 2）
- 实际路由：agy / gemini-4-neon / high
- 合并目标分支：feat/nsh-migration（基线 `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`）
- Worktree 分支：wo/205a-f8-vendor-platform-prep

## 允许范围（严格白名单，与 `205b` 零重叠）
- `third_party/nsh/nsh-core/**`
- `third_party/nsh/nsh-platform-linux/**`
- `third_party/nsh/nsh-platform-macos/**`
- `third_party/nsh/README.md`
- `Cargo.toml`（仅 `[patch."https://github.com/longbridge/nsh.git"]` 段）
- `crates/app-nsh/Cargo.toml`
- `crates/app-nsh/build.rs`
