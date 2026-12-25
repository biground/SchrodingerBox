# 208 | Wave 2A #3：底部悬浮输入坞（多行灰字预测 / 原子撤销 / `/` 斜杠与模板 / `@` 提及 / 排队模式 / 执行计划 / 用量上下文栏）

- 创建：2026-12-25T03:43:00+08:00
- 任务类型：heavy
- 独立审查要求：必需（DeepSeek `R-208` + Wave 2A GPT 6.3 Astra Ultra `F-Wave2A`）
- 实际路由：agy / gemini-4-neon / high
- 合并目标分支：feat/nsh-migration（基准待 `F-Stage1` R2 放行 SHA `380d701e56cc284269599a8a8a1cf2755fa95322`）
- Worktree 分支：wo/208-feature-composer

## 独占可写白名单（绝对零越界）
- `crates/app-nsh/src/features/composer/**`
