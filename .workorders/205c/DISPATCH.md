# 工单 `205c` 执行任务书：F-Stage1 Round 2 共享层串行收口（R2-01–R2-07 + Prep-A–E）

## 0. 身份、工作区与绝对铁律

- **工作目录（独立 Worktree）**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205c-stage1-r2-closure`
- **分支**：`wo/205c-stage1-r2-closure`（切自 `feat/nsh-migration @ 380d701e56cc284269599a8a8a1cf2755fa95322`）
- **绝对禁止运行 Cargo 命令**：**严禁执行 `cargo build` / `cargo check` / `cargo test` / `cargo clippy` / `cargo metadata` / `rustc`**！编译与测试由主监督 `S` 统一串行执行后回传。允许只读查看代码与 `git status` / `git diff` / `git commit`。
- **严禁触碰任何冻结基线外的路径**：
  - **允许修改白名单**：仅限 `crates/app-nsh/src/` 下共享层文件（`window/mod.rs`、`shell/{mod,layout,session_tabs,topbar,overlays}.rs`、`theme/preferences.rs`、`platform_open.rs`、`contracts/{intent,ports,viewport}.rs`、`store/{mod,rows}.rs`、`bridge/{dispatch,pump,reducer,recovery,stream,ingress,mod}.rs`）。
  - **绝对禁止修改**：`Cargo.toml`、`Cargo.lock`、`crates/app-nsh/Cargo.toml`、`crates/app-nsh/build.rs`、`third_party/**`、`crates/app/**`、`crates/core/**`、`crates/cli/**`、`crates/relay/**`、`crates/app-nsh/src/features/**`（205a 已由 GPT 签收，零改动！）。
- **权威依据必读**：请先通读 `.workorders/F-Stage1/AUDIT_REPORT_R2.md`（位于主仓 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R2.md`）第三、四、五、六节，以及涉改的 `crates/app-nsh/src/**`、`crates/core/src/**`、`third_party/nsh/nsh-core/src/**`、`crates/app/src/layout/mod.rs` 参考行，确保**逐条闭环、零遗漏、零告警、通过 `rustfmt --edition 2024 --check`**！

---

## 1. 必清 7 组 P1（严格按依赖顺序实现并补齐最小反例回归测试）

### 1.1 `R2-01`（F3）：最后一窗自动 Quit 抢先终止优雅退出
- **根因**：`window/mod.rs:63–75` 让 `DesktopCoupled` 使用 `QuitMode::Platform`。当 `shell/mod.rs:378–402` 或 `bridge/dispatch.rs:1265–1269` 先将窗口开关置 `false` 时，`nsh_core::core::windows::flush_windows`（`C/core/windows.rs:225–283`）在移除最后一窗时立刻压入 `DesktopCommand::Quit`，在 Windows 端直接 `PostQuitMessage` 强退进程，绕过 `on_quit_request` 并截断 250ms `DraftSaved` 等待与 1500ms 后台 `shutdown_core()`！
- **精确修复**：
  1. **启动即受控 `QuitMode::Explicit`**：无论 `DesktopCoupled` 还是 `BackgroundHost`，均保持 `QuitMode::Explicit`（由 App 根唯一掌控退出时机，绝不让框架在移除最后一窗时自动发 `DesktopCommand::Quit`）。
  2. **统一三类关闭语义**：
     - `DesktopCoupled` 普通点 X（最后主窗关闭，含与 Settings 共存时关闭主窗）→ 触发统一优雅退出；仅关闭 Settings 窗本身时**不退出**，保留主窗。
     - `BackgroundHost` 普通点 X（且 `!explicit_exit_requested`）→ 刷取全部脏草稿、隐藏主窗并关 Settings、保持泵与 Core 及托盘存活，**不发 Quit**。
     - 显式退出（托盘完全退出、`Ctrl/Cmd+Q`、`on_quit_request`、`UiIntent::ExplicitQuit`）→ 触发同一优雅退出入口。
  3. **优雅退出严格时序与唯一出口**：
     - 幂等防重入（重复触发退出只跑一次收尾、`shutdown_core` 最多执行一次、最终只发出 1 个 `Quit`）。
     - 封禁新业务命令入口 → 刷取全部脏草稿并记录待确认 `(draft_key, expected_version)` 列表 → **等待期间保持根、事件泵与回执接收存活（绝不提前拆掉泵或撤掉回执钩子，也不要靠立刻清掉窗口信号让框架提前退出）** → 逐键核对 `DraftSaved { key, version, applied }`（必须 `version >= expected_version && applied == true`，最多等 250ms）。
     - 明确区分 **无 DB/离线模式 (`core.is_none()`)** 与 **真实 Core worker**；对发送被拒、超时、`applied == false`、后台关停线程启动失败或超时，均落入结构化可观测的 `ShutdownReport` / 退出诊断（既记录到可查询状态也持久化/输出 stderr 诊断，而非只写入窗口已关后无人读取的 `transient.startup_error`）。
     - 确认全部草稿或记录显式失败后：先撤托盘 `set_tray(None)` → 后台线程执行 `shutdown_core()`（最多 1500ms）→ 释放动态行/钩子 → 通过**唯一可测试出口（`QuitExecutor` / `desktop::quit()`）**发出且仅发出 1 次 `Quit`。
     - 系统强制终止兜底 `on_app_quit`：做限时尽力清理，且若优雅退出已执行完关停则不重复关停。
- **最小反例回归测试（`bridge/mod.rs`）**：
  - 使用真实 NSH 根/退出调度与可记录 `DesktopCommand` / `Quit` 序列的测试探针，覆盖：
    1. `DesktopCoupled` 最后一窗 X（断言确认前 `Quit` 次数为 0，确认后恰为 1，`shutdown_core` 恰为 1）；
    2. `Settings` 与 `Workbench` 共存：关 Settings 不退出，关 Workbench 走受控退出；
    3. 菜单/快捷键 `on_quit_request`、托盘完全退出、重复退出（幂等，只关停 1 次、只发 1 次 Quit）；
    4. `DraftSaved` 延迟 150ms 成功（退出前等满回执）、超过 250ms 超时（产出显式失败诊断后再 Quit）、返回 `applied = false`（产出显式失败诊断后再 Quit）、草稿刷取被通道拒收（绝不当作已保存，产出显式失败诊断后再 Quit）。

### 1.2 `R2-02`（F3）：写 A 重试耗尽后，写 B 仍可越过 A 逆转最终状态
- **根因**：`bridge/dispatch.rs:237–290` 在写 A 第 8 次重试失败后把 A 移到 `exhausted`、把 B 留在 `pending`；`pump.rs:1152–1163` 下轮重试或 `dispatch.rs:116–149` 新写到达只查 `pending`，且 247–251 行 `continue` 甚至同轮发送 B；`dispatch.rs:382–393` 强刷草稿还绕开队列直接 `core.try_send`。
- **精确修复**：
  1. **单一有序写队列 + 队头阻断**：保留严格 FIFO 的单一写队列，当队头写 A 达到自动重试上限时将其标记为 `WaitingManual`（或保留在写序队头且标为耗尽），**阻断一切后续写命令（含队列中已有的 B 及新到达的 C）**，且阻断期间**立刻停止无效定时自动重试**。
  2. **手动处理语义**：
     - 仅允许对明确未受理的原载荷 A 执行手动重试；重试被 Core 受理后，立即按原 FIFO 顺序继续发送 B、C；
     - 用户手动取消 A 后，丢弃 A 并按原 FIFO 顺序释放 B、C；
     - 已受理（`Queued` / `Coalesced`）的命令绝不重放；`Disconnected` 停止自动投递并保留未决状态（给出断连失败诊断）。
  3. **强刷草稿纳入顺序规则**：`flush_dirty_drafts` 不得用裸 `core.try_send` 越过被阻断或排队的因果写命令；同键更新的 `SaveDraft` 只能在无跨因果屏障冲突时合并到队列中对应槽位，且退出封口后若被拒收绝不可记为已保存。
- **最小反例回归测试（`bridge/mod.rs`）**：
  - 容量 1 通道：`A = SetBackgroundHostMode(true)` 真实连续失败 8 次至耗尽，`B = SetBackgroundHostMode(false)` 排队；恢复通道容量后触发定时器、下轮泵、以及新写 `C`：
    1. 人工操作前断言 `B`、`C` 发送次数均为 **0**；
    2. 分支一（人工重试 A）：断言按精确顺序各发送一次 `A -> B -> C`；
    3. 分支二（人工取消 A）：断言 `A` 不重发，仅按序各发送一次 `B -> C`；
    4. 另覆盖 `Disconnected` 停止投递、批量重试、同键 `SaveDraft` 合并不得越过因果写、一次性审批 `ResolveApproval` 绝不重复发送。

### 1.3 `R2-03`（F2 / F4）：新建目标（本地与远端）未完成从草稿到真实会话的身份转换，且空串草稿键误写活动会话
- **根因**：
  1. `UiIntent::NewThread` 缺远端目标（`host_id` / `shared_workspace_id`），`dispatch.rs:744–767` 未同步恢复目标也未接入 `K/model/mod.rs:3535–3541,5858–5915` 远端新稿；
  2. `dispatch.rs:1584–1621` 发 `CreateRemoteThread` 时既未登记待创建身份（导致合法首个 `RemoteThreadOpened` 被 `reducer.rs:1194–1205` 当作旧包丢弃、但 `pump.rs:564–607` 仍绑定流），又静默丢弃了非空 `references`；
  3. 本地首次 `ThreadCreated` / `PromptSubmitted` 后，`reducer.rs:262–283,533–568` 未将 `latest_selection` 从 `NewThread` 转为真实线程 ID，导致后续合法回退尾页被当非活动页；
  4. `dispatch.rs:573–581` 把显式 `Some("")`（本地新稿草稿键，见 `K/model/composer.rs:581–584`）先过滤成 `None` 再取当前活动线程，切到同版本号 B 后迟到编辑会写脏 B！
- **精确修复**：
  1. **显式区分草稿目标**：在 `contracts/intent.rs` 中将草稿目标建模为显式类型（例如 `DraftTarget::{Current, LocalNewThread, Thread(String)}` 或在边界把显式 `Some("")` 严格映射为本地新稿 `None` 而**永不**回退成 `active_thread_id`；只有显式请求 `Current` 时才取当前活动 owner）。
  2. **补齐远端新建目标与待创建登记**：
     - 扩展 `UiIntent::NewThread` 与 `LatestSelectionTarget::NewThread` 支持可选 `host_id: Option<String>`、`shared_workspace_id: Option<String>`，进入远端新稿时同步 `WorkbenchModel` 远端草稿态（参照 `K/model/mod.rs:3535–3541,5858–5915`）并同步恢复目标；
     - 发送 `CreateRemoteThread` 前检查 `references`：若协议无法承载非空引用，**发送前明确阻止、保留完整草稿并给出清晰提示**（零静默丢失）；
     - 登记 `PendingThreadCreate { origin, selection_gen, host_id, shared_workspace_id, workspace_id, draft_key, draft_version }`；对同一目标的未决创建与远端打开按可区分程度**串行单飞**（绝不凭相同 `host_id` 认领任意 `RemoteThreadOpened`）。
  3. **严格转换与防抢焦**：
     - **远端创建成功**：`RemoteThreadOpened` 匹配未决创建时：若当前意图/选择代仍指向该次创建，同时更新 `latest_selection` 为真实 `Thread(host_id, thread_id)`、模型、远端流绑定、标签与恢复目标，并**仅当原草稿当前版本仍等于 `draft_version` 时清理原稿**（期间有新编辑则保留新稿）；若用户已切到 B，则只更新后台侧栏/列表数据，绝不抢占当前活动视图或强绑流覆盖 B，且绝不重发创建！
     - **本地创建成功**：`ThreadCreated` / 首次 `PromptSubmitted` 匹配未决本地创建且用户未切走时，将 `latest_selection` 从 `NewThread` 切换为真实本地 `Thread(thread_id)`（并同步恢复目标与标签），使该会话后续回退尾页正确作为活动会话接收；若用户已切至 B，绝不抢占 B。
     - 创建失败或结果不明确时，清除/标记未决态、保留完整草稿、向用户报错可核验、绝不自动重发创建。
- **最小反例回归测试（`bridge/mod.rs`）**：
  1. 空白本地新稿编辑 → 切到同版本号会话 B → 迟到本地新稿编辑到达：断言 B 草稿零篡改；
  2. 本地首发创建 → `ThreadCreated`/`PromptSubmitted` → 同 ID 回退尾页到达：断言被接受为活动会话；
  3. 远端新稿 → `CreateRemoteThread` → `RemoteThreadOpened` → 首个远端增量：断言非旧包、流绑定成功、版本匹配清稿；
  4. 创建在途切到 B（迟到结果不抢占 B）、创建失败（保稿）、创建在途有新编辑（版本不符保留新稿）、非空 `references` 远端首发（发送前阻止且保稿）。

### 1.4 `R2-04`（F4）：搜索与历史分页各自只有单个最后请求槽，跨域并发在途会串包
- **根因**：`store/mod.rs:127–141`、`dispatch.rs:768–834`、`reducer.rs:388–458` 每次请求覆盖前一槽，搜索不比较 `page_size` 且无 `generation`，关闭不作废旧代；分页只看最后一个 `PageConsumer`，且 `LoadTranscriptUntilSeq` 也返回 `OlderTranscriptPageLoaded`。
- **精确修复**：
  1. **搜索按消费域隔离 + 同型单飞队列**：为 `SearchConsumer::Sidebar` 与 `SearchConsumer::Palette` 各自维护独立 `generation`、取消态与最新待发请求；由于 `SearchPageLoaded` 无通用请求号，对实际受理的 `SearchThreads` 实施**同型单飞**（同一时刻最多 1 个已受理搜索在途，在途槽记录 `{ consumer, generation, query, inbox, page, page_size }`；有另一个域的请求到达时暂存为该域的待发项，待在途回包/失败/取消后再发）；回包先核对消费域、有效代与 `(query, inbox, page, page_size)`，**先验归属再写模型**（`Palette` 结果绝不调用侧栏 `apply_search_page`！）。关闭面板、改词或切目标立即递增该域 `generation` 使旧在途结果失效。
  2. **历史分页按消费域隔离 + 同型单飞队列**：为 `PageConsumer::Transcript` 与 `PageConsumer::LibraryInspector` 各自维护独立 `generation` 与待发队列；按回包类型（`OlderTranscriptPageLoaded` 含 `LoadOlderTranscript` 与 `LoadTranscriptUntilSeq`；`NewerTranscriptPageLoaded` 对应 `LoadNewerTranscript`）实施**同型单飞**，记录 `{ consumer, generation, host_id, thread_id, direction, cursor, limit, until_seq }`；先验归属与有效代再写入正文或检查器缓冲，失效或取消的回包直接丢弃并推进下一个有效待发项。
- **最小反例回归测试（`bridge/mod.rs`）**：
  1. `Palette`（page_size=20）与 `Sidebar`（默认 page_size）同词第 0 页同时发起、不同词同时发起、面板关闭再重开后旧回包到达：断言各收各的、旧面板结果绝不修改侧栏 `model`；
  2. `Transcript` 与 `LibraryInspector` 对同一线程以不同游标同时请求旧页、正反方向交替、失败后重试：断言检查器页绝不写正文、正文页绝不覆盖检查器。

### 1.5 `R2-05`（F4）：恢复代际过背压丢失、回包可错配、真实远端错误不匹配、运行期无超时出口
- **根因**：
  1. `pump.rs:1085–1095` 首次派发只传 `rcmd.command`，进背压队列（`store/mod.rs:237–241`、`dispatch.rs:152–160,219–272`）后丢掉恢复代/阶段/目标，旧代背压命令恢复后照发；幂等耗尽也不通知恢复协调器；
  2. `pump.rs:848–859` 启动恢复从已加载旧模型取目标而非最新用户意图，`pump.rs:961–964` 借用冲突时直接跳过目标更新，且 `pump.rs:570–641` 先 `reduce` 再把 `current_generation` 交给协调器，旧代同型快照会篡改模型并被新代误认；
  3. `recovery.rs:486–505` 硬编码错误串，与 `K/command/remote_views.rs:889–896,1039–1051` 真实发出的 `OpenRemoteThread(host/tid)` / `RemoteThreadStream(host/tid)` 不匹配；`RecoveryTimeout` 无任何运行期触发路径（`ingress.rs:19` 只是启动 6s 一次性检查）。
- **精确修复**：
  1. **恢复元数据贯通背压队列**：在待发/重试命令条目上保留 `recovery: Option<RecoveryCommandMeta { generation, phase, target }>` 直至真正被 Core 受理；每次重试前先核对 `generation`、当前阶段与最新目标，一旦过期（如新 `Lagged` 或用户切至 B / `NewThread`）立即丢弃（发送数为 0！）；若恢复幂等命令重试耗尽或通道断连，立刻向 `RecoveryCoordinator` 报告失败。
  2. **最新意图优先 + 先判归属再归约**：
     - 恢复目标始终以最新用户意图（含 `NewThread` 与远端目标）优先于旧已加载模型；若遇借用冲突先挂起 `pending_recovery_target` 并在下一安全点立即同步；切到空态/`NewThread` 立即撤销旧线程重载；
     - 按 `D:302–305` 对不可区分恢复请求实施单飞；收到快照/打开类事件时**先在协调器判定归属（代、预期类型、预期目标 `(host_id, thread_id)`）**，未通过则直接丢弃，**严禁先 `reduce` 或先绑流再校验**；存在疑义时排清并补取最新目标。
  3. **真实远端错误匹配 + 每阶段可取消有界超时**：
     - 解析并匹配真实 Core 远端错误格式（如 `OpenRemoteThread(host/tid)`、`RemoteThreadStream(host/tid)` 及基础操作名前缀），并核对当前恢复目标 `(host, tid)`——无关 host/thread 的错误绝不解除当前隔离；
     - 为每个运行期恢复等待阶段（以及启动重取阶段）设置可取消的有界 deadline，超时真实产出 `RecoveryTimeout`；遇到断连、重试耗尽、目标失败或超时时，立即解除永久隔离、切入可重试错误提示态、将未对齐页保持为 `NeedsPageReload`；同时保留“先处理 Lag 前缀、真实 Lagged 才 ack、普通业务副作用不被清空”的既有修复。
- **最小反例回归测试（`bridge/mod.rs`，容量 1/2 通道，断言实际发送序列）**：
  - 同批快照后再 Lagged；跨批背压 `SelectThread(A)` → 用户选 B 或代 3 Lagged（断言旧 A 发送次数 == **0**）；A→B 与 A→NewThread；两次同型快照（旧代不得推进新代也不得先改模型）；同 `thread_id` 不同 `host_id`；真实格式 `OpenRemoteThread(host/tid)` / `RemoteThreadStream(host/tid)`（加一条无关 host 错误不得误解除隔离）；运行期无回复触发真实 `RecoveryTimeout` 与启动重取无回复超时（无永久隔离、给出可重试错误、不重发已受理写操作）。

### 1.6 `R2-06`（F6）：标签顺序/容量双轨分歧、二次恢复丢标签、归档未清标签、启动无正文
- **根因**：`preferences.rs:30,1174–1188,1214–1222` 尾插 + 满 64 拒绝，`session_tabs.rs:50–56,93–104` 头插 + 截尾；`reducer.rs` 分别改两边导致重启顺序翻转、65 号标签集不一致；`recovery.rs:375–390` 二次恢复未重设 `pending_initial_hydration` 保护；归档未同步删标签；`ingress.rs:61–78` 启动未按有效活动标签拉取正文（须对照 `crates/app/src/layout/mod.rs:1561–1594`）。
- **精确修复**：
  1. **单一权威标签变更源**：在 `preferences.rs` / `session_tabs.rs` 收敛为**一套**权威规则（统一开、关、撤销、激活与最大 64 容量规则——保持 `preferences.rs` 规则与 `session_tabs.rs` 完全同构，推荐统一为明确顺序与满 64 一致策略，例如统一尾插或统一头插并严格同口径处理第 65 个标签与 active key，确保内存 `SessionTabs`、持久化 `UiPreferences` 与模型 `retained_threads` 始终由同一次权威变更的返回值同步派生！独立关闭撤销栈继续保留，但撤销恢复也走同一个权威变更入口）。
  2. **每轮恢复重设 hydrate 保护**：每次恢复周期安排 `hydrate` 计划时重设保护标记（如 `hydration_guard_gen`），在 hydrate 全部完成前绝不因缺页快照裁剪偏好中尚未驻留的合法标签，完成后统一校准。
  3. **归档/撤权同步清理**：线程确定归档或远端访问撤销时，通过同一权威入口移除该标签、切换有效 active key 并持久化。
  4. **启动活动标签正文拉取（对照 `crates/app/src/layout/mod.rs:1561–1594`）**：首快照完成且存在有效活动标签、且启动并非显式新稿模式（如新建启动参数）时，自动发起该活动标签的正文加载，避免出现“高亮标签但正文空白”；启动新稿模式时保持空白新稿不误覆盖；并明确启动阶段引擎默认值、归档列表与首次内存采样的触发归属。
- **最小反例回归测试（`bridge/mod.rs`）**：
  - `A -> B -> close -> undo -> reload/restart`（逐步断言内存顺序、偏好顺序、active key、retention 完全一致）；
  - `64 -> 65` 边界（内存、偏好、active key、retention 完全一致）；
  - 第二次恢复首屏缺某未驻留标签 → hydrate 补回后标签完整保留；
  - 归档当前活动标签（标签被删、active key 切换、持久化一致）；
  - 设置偏好编辑与主窗开标签交错（互不覆盖）；
  - 启动有效活动标签触发正文拉取 vs 显式新稿启动保持空白新稿。

### 1.7 `R2-07`（F8 应用侧）：满 128 帧不必然让出、合流切段沿用旧时刻、延迟样本盲目回填隐藏内容
- **根因**：
  1. `pump.rs:1022–1118` 仅在本地 `overflow` 非空时让出，若订阅中还有帧而恰好满 128 帧在 2ms 内处理完（或第 128 帧刚好超时），`overflow` 为空，下轮 `recv_async` 立刻就绪导致无让出点；
  2. `pump.rs:137,357–372,653–669` 在归约循环才打接收时刻，且 `stream.rs:151–183` A/B 切段时未重置 `watermark`，B 沿用 A 的时刻；`pump.rs:690–735` 把未知 `enqueued_at` 伪造为 `received_at`；
  3. `contracts/viewport.rs:287–316` 仅按 `window_id` 与 `seq <= through_seq` 回填，把同窗隐藏会话、未挂载/不可见行也一并签收为已呈现。
- **精确修复**：
  1. **显式预算命中让出**：批处理返回显式 `hit_budget: bool`（命中 128 帧上限 **或** 2ms 预算时为 `true`）；生产泵循环中只要 `hit_budget` 为 `true`（即使本地 `overflow` FIFO 为空，只要可能仍有待收事件），就显式向 NSH engine 让出一次（`yield_now` / 下一微任务帧），同时保持隐藏窗可运行与空闲纯阻塞零轮询。
  2. **入队接收打点与切段重置**：
     - 从订阅通道刚取出每帧时立即记录 `received_at: Instant` 并随本地 FIFO 携带；
     - `StreamCoalescer` 按每个合流段的 `min_seq` 记录该段首个 `received_at`，一旦切段（例如 A 刷出、B 起新段），立即用 B 自己的 `received_at` 替换，绝不沿用 A 的时刻；
     - `RenderLatencySample::enqueued_at` 改为 **`Option<Instant>`**（正常运行时未知填 `None`，仅回放生产者按 `seq` 显式提供真实入队时刻时填 `Some(...)`，绝不伪造 `enqueued_at = received_at`！）。
  3. **内容绑定可见帧归属**：
     - 在 `RenderLatencySample` 上冻结内容归属键（如 `host_id` / `thread_id` / `row_key` 或 `VisibleContentScope`）与呈现状态（区分 `Unshown` / `Skipped` / `Failed` / `Presented`），新增按可见内容范围签收的 API（如 `mark_render_latency_presented_for_scope(window_id, visible_scope, through_seq, presented_at)`），确保一次窗口帧只为本帧真正可见/绘出的会话与行签收，绝不用一帧替隐藏会话或未绘行背书！（同时清晰注释真实 compositor Present 生产者留在 208/216/217 验证。）
- **最小反例回归测试（`bridge/mod.rs`）**：
  - 生产泵循环连续注入 `128 × 3` 个快速事件（断言在 128 边界发生显式让出、零丢帧零乱序）；
  - 慢归约中途命中 2ms 预算让出；
  - `A`/`B` 交替 delta（断言 `B` 的 `received_at` 是 `B` 的真实出队时刻而非 `A` 的）；
  - 单 token 静默 16ms 尾刷与 final upsert；
  - 同一 `"workbench"` 窗口中可见会话 `A` 与隐藏会话 `B`：仅签收 `A` 的可见帧时，断言 `A` 标记为 `Presented`、`B` 仍未签收（`enqueued_at` 默认 `None`，显式传入真实入队时刻时才为 `Some`）。

---

## 2. 顺手清零的 5 项共享契约与 P2 前置交接（来自 R2 报告第四、五节，确保 Wave 2A/2B 永不回改父文件）

### 2.1 `Prep-A`（队列逐事件前态，防 `208` 丢同批状态迁移）
- `bridge/reducer.rs:955–961,1681–1682,1741–1742` 目前只保留单个 `last_thread_transition`，整批归约后才通知导致同批 A 结束 + B 启动时前态被覆盖。
- **修复**：在 `store` / `reducer` / `pump` 中按线程**逐事件**保留并交付 `ThreadTransitionRecord { host_id, thread_id, prior_state, new_state, user_stopped }`（例如在每条事件触发观察者时提供当条事件的精确转换，或保留按序排空的 `Vec<ThreadTransitionRecord>`），并在单测验证“同批 A 正常结束、B 运行、C 用户手动停止”三条转换全部完整可区分，不互相覆盖！

### 2.2 `Prep-B`（可组合多槽位发前复查器，防 `210`/`211` 互覆盖）
- `contracts/ports.rs:131–204,635–638` 当前 `set_preflight_reviewer` 单槽覆盖，`210`（消息批注复查）与 `211`（Diff 批注复查）同时安装会互相覆盖；且 `dispatch.rs:1352–1392` 对 `NeedPage` / `Loading` 缺少与 `208` 约定好的续验回调通道。
- **修复**：
  - 在 `contracts/ports.rs` 中将复查器升级为**具名多槽位组合注册**（如 `register_preflight_reviewer(slot: &'static str, reviewer: Rc<dyn PreflightReviewPort>)` + `CompositePreflightReviewPort`：空批注直接 `Ready`；非空批注时若所需类别复查器缺席则 fail-closed 返回 `Blocked`；多槽位确定性合并优先级：`Blocked > StaleLocked > NeedPage > Loading > Ready`，其中 `StaleLocked` 合并全部 stale IDs），保留原有 `set_preflight_reviewer` 兼容转发到默认槽或明确迁移；
  - 增加 `PreflightRevalidateNotice` / `PreflightRevalidateRegistry` 回调挂点，让 `210`（补页完成后）与 `211`（后台磁盘核验完成后）按 `{ request_id, draft_key, draft_version }` 通知 `208` 的待发快照单次重验（绝不把 `Loading` 当成功，重验前必须核对 `request_id`/`owner`/`draft_key`/`draft_version`/`annotations`）。
  - 用 **2 个独立替身复查器** 写单测验证：`210` 替身与 `211` 替身同时注册互不覆盖，组合裁决正确，缺失复查器对非空批注 fail-closed，通知通道无须改父文件即可回调 `208` 替身！

### 2.3 `Prep-C`（父壳宿主 4 处细节：`TableScrollContext`、Rail `host_id`、右抽屉缩放同步、窄屏 56 DIP 侧栏浮层挂点）
1. **`contracts/ports.rs:503–507`**：`wrap_table_scroll_with_viewport_hook` 不再静默丢弃 `TableScrollContext`！在 `contracts/viewport.rs` 保留带 `TableScrollContext`（或透传表格身份/横滚句柄的 hook，如 `TableViewportHookWithContext` 并兼容现有 `set_table_viewport_hook`），确保 `207 -> 210 -> 216` 链路在委派前完整保留表格身份与横滚句柄。
2. **`contracts/ports.rs:527–533` & `shell/layout.rs:244–255`**：`PromptRailHostContext::scroll_to_anchor` 改为接收真实目标上下文（`CardTargetContext` 或 `(Option<String>, Option<String>, String, Option<i64>)`，即含 `host_id`、`shared_workspace_id`、`thread_id`、`target_seq`），彻底消除 `host_id: None` 硬编码，确保 `210` 远端锚点跳转直达正确远端主机！
3. **`shell/layout.rs:58–65` + `store/mod.rs` + `shell/mod.rs:414–420`**：修复右抽屉跨断点缩放不同步（`680 → 760 → 1280` 及反向 `1280 → 760 → 680`）：保留显式用户打开意图，并在视口尺寸变化时同步 `signals.right_panel_open` 为真实可见态，确保 `F6` 与 `Esc` 绝不读旧标志；补齐 `680 → 760 → 1280` 与反向缩放回归单测！
4. **`shell/layout.rs:567–585` & `shell/overlays.rs`（206 窄屏挂点）**：因为 640–759 DIP 窄屏下左栏容器固定 56 DIP 且 `overflow_hidden`，在父壳 `overlays.rs` / `contracts/ports.rs` 为 `206` 预留一个不裁剪的全窗窄屏侧栏浮层插槽（如 `NarrowSidebarOverlayPort` 或 `SidebarSlotPort` 扩展 + `signals.narrow_sidebar_drawer_open` 信号受 `Esc` 栈控制），让 `206` 在 640/759 DIP 下无须修改父文件即可越过 56 DIP 裁剪完整呈现会话、搜索与 Peer 入口！补一个独立替身单测验证白名单内可接入。

### 2.4 `Prep-D`（`platform_open.rs` Unix `libc::localtime_r`）
- 将 `crates/app-nsh/src/platform_open.rs:834–873` 中手写的 `RawTm` 与 `i64` `extern "C"` 替换为真实 `libc::tm`、`libc::time_t`、`libc::localtime_r`（`205a` 已在 `crates/app-nsh/Cargo.toml` 声明 `[target.'cfg(unix)'.dependencies] libc = "0.2"`），加入 `libc::time_t::try_from(secs).ok()?` 边界检查，彻底消除 ABI 假设。

### 2.5 `Prep-E`（`GhostPresentTracker` 校验 `window_id` + `frame_id` + 失焦/跳帧失效）
- 增强 `contracts/viewport.rs` 中的 `GhostPresentTracker`：记录期望工作窗 `window_id` 与有效单调帧代/窗口活跃态，校验 `confirm_presented` 与 `is_presented` 时必须同时匹配 `key`、`window_id`、有效 `frame_id`（严禁旧帧、失焦、遮挡、跳帧或失败帧通过校验），提供 `invalidate_on_window_blur` / `record_frame_skipped_or_failed` 等方法。保持清晰注释说明真实 compositor Present 生产者留在 `208`/`202`/`216` 验证，绝不声称已接通真 Present。

---

## 3. 交付与自检纪律

1. **严禁运行任何 `cargo` / `rustc` 命令！** 但请在写完后自行逐行静态复查：
   - 全部新增/修改代码的 Rust 2024 语法、借用生命周期、`RefCell` 跨调用借用安全（绝不在 `borrow()`/`borrow_mut()` 持有期间回调观察者或触发信号写）、`#[cfg(unix)]` 与 `#[cfg(windows)]` 导入和无未使用变量/死代码告警；
   - 保持 `rustfmt --edition 2024` 规范格式（4 空格缩进、导入排序、标准折行）；
   - 确认 `git status` / `git diff --name-only` 仅包含白名单内的 `crates/app-nsh/src/` 共享文件（0 处改动 `Cargo.toml`/`Cargo.lock`/`build.rs`/`third_party/**`/`features/**`/`crates/app/**`/`crates/core/**`）。
2. 在 worktree 分支 `wo/205c-stage1-r2-closure` 提交清晰 commit（严禁推送远程）。
3. 完成后向主监督汇报：
   - 精确 Commit SHA 与修改文件清单；
   - `R2-01`–`R2-07` 与 `Prep-A`–`Prep-E` 逐项映射与新增回归测试清单；
   - 标注任何需要主监督同步到 `206`–`209` 任务书的新增/变更公共符号签名。
