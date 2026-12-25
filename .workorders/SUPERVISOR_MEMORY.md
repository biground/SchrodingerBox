# Supervisor Memory (`gpui-harness-workbench` — NSH Full Migration)

- **Supervisor Thread**: `thr-1a2a8ed212e-1091`（`agy / gemini-4-neon / xhigh`，接管 NSH 全量迁移任务；历史 GPUI 主监督记录为 `thr-1a28868c426-1` / `thr-1a283ed25b2-22`）
- **Role Redline**: 主监督 `S` 仅负责规划拆单、派工调度、只读核查、统一串行编译验证、台账维护与合入，**严禁直改任何业务源码**（哪怕 1 行代码）。
- **Permission Verification**: 当前主监督进程实证运行于 `agy.EXE acp --stdio --dangerously-skip-permissions`；全链路通过 `$env:SB_CLI_PATH` 派发并保留全部 `SB_*` / `WORKBENCH_*` 环境变量（严禁打印任何 TOKEN）。
- **Branch & Ticket Protection**:
  - 既有 GPUI 工单 `001`~`149` 与 `main`（`45f594a`）保持完整无损。
  - 本次 NSH 全量迁移使用独立集成分支 **`feat/nsh-migration`** 与 **`200+` 工单号段**。
  - 核心复用边界：`crates/core`、`crates/cli`、`crates/relay`、`mobile/peer-client` 零 GPUI 依赖直接复用；UI 层先在 `crates/app-nsh`（纯 Rust NSH 模式，零 QuickJS）按模块 1:1 迁完并保留 `crates/app` 作为同仓对照基线，最终在收官单切换主二进制 `sb` 并清退 GPUI / `third_party/gpui-pre`。
  - NSH 受控补丁管理：锁定 `longbridge/nsh` v0.11.0（`ab16019f626539bd27e533b70adfb9a36e132335`），参照 `third_party/gpui-pre` 模式将需补丁 crate（`nsh-base`、`nsh-platform-windows` 及按需 `nsh-core`/`nsh-platform-linux`）受控 vendor 至 `third_party/nsh/` 并通过 `[patch."https://github.com/longbridge/nsh.git"]` 接管。
- **Model Routing (User Explicit Mandate — 绝不擅自降档/换模)**:
  - **Supervisor (`S`)**: `agy / gemini-4-neon / xhigh`
  - **Builder (施工/修 Bug)**: `agy / gemini-4-neon / high`
  - **Single-Feature Reviewer (`R-*`)**: `pi / magpie/group/deepseek-flash / high`（仅在不可用时回退 `agy / gemini-4-hydrogen / xhigh`）
  - **GPT Seat (绝对红线)**: 全流程仅允许 `codex / gpt-6.3-astra / ultra`（负责完整功能审核 `F-*` 与所有疑难 GPUI 特性替代/降级前置讨论）
- **Hard Operational Rules**:
  - **严禁子代理运行 `cargo build/check/test`**；由主监督 `S` 统一串行设置 `$env:CARGO_BUILD_JOBS = "2"` 编译测试并回传。
  - **本地委派 Watch 铁律（2026-12-25 07:54 人工固化）**：后续所有本地 `delegate start` / `thread watch` 统一仅使用 `--watch true`，**严禁主动添加 `--watch-timeout-ms`**，让 Watch 自动绑定子会话完整生命周期防提前过期。
  - **双层审核铁律**：单功能点过 DeepSeek `R-*`，完整功能点再过 GPT 6.3 Astra Ultra `F-*`。
  - **降级审批铁律**：任何难以 1:1 实现的 GPUI 特性，严禁自行降级，必须先与 GPT 6.3 Astra Ultra 讨论落盘方案后再派 Neon high 执行。
  - **人工唯一结单门禁**：AI 双审与编译单测通过一律进 `human_check`，仅人工确认后方可 `done`。
  - **夜间自主推进与 80/20 拍板授权（2026-12-25 00:48）**：用户已休息并授权持续推进至大结果；技术与产品选项按 80/20 法则自主决策，拿不定主意或涉及 GPUI 疑难特性取舍时先与 GPT 6.3 Astra Ultra 讨论定案再执行；已注册与会话无关的 Windows 计划任务 `SB-NSH-Wake-6h` 于 `2026-12-25 06:50:02` 外部唤醒本会话防 5h 额度耗尽中断。
  - **发版 README 维护铁律**：每次发版打 tag 时，派 GPT（本次按新红线使用 `gpt-6.3-astra / ultra`）维护中英双语 README。
- **NSH Migration Roadmap**: 详见 `.workorders/NSH_MIGRATION_ROADMAP.md`
- **Legacy GPUI Tickets (`001`~`149`)**: 原样保留在 `BOARD.json` 与 `.workorders/001`~`142*`，已合入 `main` 待人工验收。
- **NSH Completed Research (`200`)**: `DECISION-MEMO.md`（GPT 6.3 Astra Ultra 74.8 KiB 六大议题定案）+ `DEEPSEEK-50FILE-AUDIT.md`（DeepSeek 28.8 KiB 50 文件审计）
- **NSH Merged to `feat/nsh-migration` (HEAD `a96ff8887b911b8b4d9ca744979c87f78a140f1a`)**: Stage 1 全量 + F1–F8 + R2/R3 全部 7 组 P1 + 5 项 Prep + 退出/零行守卫与延迟遥测测试互斥锁收口已合入并全量通过 `--locked` 验证：`201`、`204`、`202`（8/8 Win32）、`203`（273/273 `text_view`）、`205`、`205a`（GPT 签收）、`205b`、`205c`（DeepSeek `R-205c` R3 `approve`）、`205d`（DeepSeek `R-205d` R3 纯 `approve` / 0 P0 / 0 P1 / 0 P2，合入前连续 3 轮多线程 **87/87 `--locked` 单测** + bins 检查 0 告警 + `rustfmt` 退出码 0）。
- **NSH Cross-Machine Handoff Checkpoint (2026-12-25 11:08)**:
  - **已推送远端 `origin`（`https://github.com/biground/SchrodingerBox.git`）两条分支**：
    1. `feat/nsh-migration`：包含完整已验证的 Stage 1 基座（`201`~`205d` 合入代码 `@ a96ff88`，87/87 × 5 多线程 `--locked` 单测全绿，0 告警，42/42 三口径冻结散列一致）+ NSH 全量工单台账 `.workorders/`（已提交，零遗漏、无大文件、无敏感信息）；
    2. `wo/205e-stage1-r4-closure @ 9c960e2e959ba0fbe670caffba2af4eef7eee115`：`205e` 已完成 99%（92/92 × 3 多线程 `--locked` 单测全绿、0 告警、`rustfmt=0`，7 文件白名单严格合规，DeepSeek `R-205e` R2 已核验 R2-04/05/06/Prep-E 与 P2 收口），**仅余最后 1 条小 P1**（见 `.workorders/205e/REVIEW_R2.md` §2.1 & `.workorders/HANDOFF_20261225.md`：`RemoteThreadOpened` 认领路径补检 `p.observed_tainted_remote_ids.is_empty()`、快照 drain 排除在途 pending 新线程与已消费 ID、以及 `CoreEvent::Error` 未命中槽时按 `(H,W)` 弹未决队列）。
  - **新电脑接棒首步**：直接从 `origin/wo/205e-stage1-r4-closure` 开 worktree 派 Neon high 修完上述 1 条 P1（~30 行 + 回归断言）→ 串行 `92/92` 单测 → DeepSeek `R-205e` R3 `approve` → `--no-ff` 合入 `feat/nsh-migration` + `--verify-merge` + 重生成 42 文件散列 → GPT 6.3 Astra Ultra `F-Stage1` Round 5 `go` → 立即四路 `--worktree` 超级并发扇出 Wave 2A（`206`/`207`/`208`/`209`）！详见 `.workorders/HANDOFF_20261225.md`。

## 3. 自动态势快照（由 wo.mjs 自动刷新）
<!-- AUTO_STATUS_START -->
- 更新时间：2026-12-25T10:54:03+08:00
- 项目根：`C:/Users/cyt4b/Documents/WorkSpace/AAABiground/gpui-harness-workbench`（普通工程）
- 主监督：thr-1a2a8ed212e-1091
- 泳道统计：施工 0 ｜ 审查 1 ｜ 待办 0 ｜ 待人工验收 60 ｜ 总计 75
- 下一步由谁动：等待子会话交卷（施工 0 / 审查 1）
- 活跃工单：#001[human_check] 新会话选定 Harness 自动同步模型 + 新会话默认模型配置；#002[human_check] 新会话 agy 执行模式支持 `--dangerously-skip-permissions`；#003[human_check] 全局最小字体字号不小于 15px（含 35 文件静态扫描防回退守护）；#004[human_check] 侧栏父子 / 孙 / 曾孙多层级代理委派树视觉关系优化（后由 020 AC-1 升级）；#005[human_check] 对话流相邻工具调用合并折叠显示与展开新样式；#006[human_check] 思考/执行过程与最终回复隔离显示（生成最终回复时自动折叠本 turn 过程）；#007[human_check] 会话重命名 + 二次确认级联归档（复用 Harness）+ 设置页「已归档」；#009[human_check] 新会话支持 `/` 斜杠命令调用当前已有 Skill 及可用指令；#011[human_check] 修复 agy 伪 Diff 全量变更（Myers 多 Hunk）与右栏大 Diff 渲染保护；#012[human_check] 按 Harness 配置默认模型与默认思考档位（打通新会话与子会话派发继承）；#013[human_check] 修复聊天框输入换行后发送出的用户消息丢失单换行与多空行；#014[human_check] 任务执行中会话排队模式（编辑 / 删除 / 立即 Steer / 自动出队）
<!-- AUTO_STATUS_END -->
