# 202 | Stage 1 大模块 #2：`nsh-platform-windows` 精准补丁包（严格按 200 定案 §1）

- 创建：2026-12-25T01:16:00+08:00
- 任务类型：heavy
- 独立审查要求：必需（DeepSeek `R-*` + Stage 1 GPT 6.3 Astra Ultra `F-*`）
- 实际路由：agy / gemini-4-neon / high
- 合并目标分支：feat/nsh-migration
- Worktree 分支：wo/202-nsh-windows-patches（基准 `wo/201-nsh-scaffold` @ `e96e25f`）
- Worktree 路径：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__202-nsh-windows-patches`
- 执行会话（Neon high）：`thr-1a2a90cd5fa-46`（`del-1a2a90cd5fa-45` / `watch-1a2a90cd5fa-48`）
- 依赖单：200（已完成）、201（二审中，不碰 `third_party/nsh`）

## 允许范围
- `third_party/nsh/nsh-platform-windows/**`
- `third_party/nsh/PATCHES_WINDOWS.md`
