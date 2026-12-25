# R-214 独立代码审查任务（Round 1）

## 1. 审查对象与基线
- **工单**：`214` — Wave 2C 独立设置窗口主壳与 5 核心设置页（`features/settings_shell/**`）
- **Worktree 路径**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__214-feature-settings-shell`
- **分支**：`wo/214-feature-settings-shell`
- **冻结基线 SHA**：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- **被审提交 SHA**：`65acc71eda9fb1884081f3d430000424b7731b71`
- **完整 Diff 文件**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\214\REVIEW_DIFF_R1.patch`
- **派工书**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\214\DISPATCH.md`

## 2. 主监督 S 已完成的串行编译测试事实
- `git diff --name-status 209552c5..65acc71e` 仅包含 `crates/app-nsh/src/features/settings_shell/**` 下 10 个文件，42 份冻结父文件零改动；
- `rustfmt --edition 2024 --check` 全部 10 文件退出码 `0`；
- `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（0 告警）；
- 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked` 全部 `111 passed; 0 failed`（净增 8 组设置壳单测）。

## 3. 对抗性审查重点
1. **三组 8 页导航 & `SettingsExtraPort` 委派**：核查设置窗口外壳三组 8 页签切换，对 `215` 负责的 3 个额外页签是否通过 `SettingsExtraPort` 解耦委派，不越界耦合；
2. **字段级 Patch 偏好写入（零全量覆写）**：核查所有外观/字体/偏好变更是否严格派发字段级 patch 意图，绝不全量覆写 `UiPreferences` 导致冲掉其他页签配置；
3. **关闭拦截链 & Toast 复用**：核查关闭设置窗时对子浮层、脏表单、提示 Toast 的拦截顺序与二次确认放行逻辑，复用 `cx.store.toast`；
4. **核心 5 页 1:1 完整度**：Appearance、Engines（含按 Harness 默认模型/思考档位 + 斜杠模板增删改与 CoreEvent 双向同步）、Workspaces（过滤/排序/sidecar harness/二次确认移除）、Archived（已归档会话恢复/清理）、Background & Updater（`SB_APP_VERSION` 状态机与顶栏 pill）；
5. **15px 最小字号铁律 & 单次挂载细粒度响应 & 零原始 token 订阅**。

## 4. 输出要求
- 只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`；
- 报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\214\REVIEW_R1.md`，开头明确给出 `Verdict: approve` / `approve_with_notes` / `request_changes` 与按 P0/P1/P2 分级的带行号证据。
