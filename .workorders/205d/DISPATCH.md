# 工单 `205d` 执行任务书：F-Stage1 Round 3 最终共享层收口（仅 4 组 P1 + 3 处 Prep/守卫）

## 0. 工作区、白名单与绝对红线
- **工作目录（独立 Worktree）**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205d-stage1-r3-closure`
- **分支**：`wo/205d-stage1-r3-closure`（切自 `feat/nsh-migration @ 06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2`）
- **绝对禁止运行 Cargo 命令**：**严禁执行 `cargo build` / `cargo check` / `cargo test` / `cargo clippy` / `cargo metadata` / `rustc`**！编译与测试由主监督 `S` 统一串行执行后回传。允许 `rustfmt --edition 2024 --check` 校验修改文件与 `git status` / `git diff` / `git commit`。
- **严格白名单**：仅允许修改 42 份冻结基线内的 `crates/app-nsh/src/` 既有共享层父文件（`bridge/**`、`store/**`、`contracts/**`、`shell/**`、`theme/**`、`window/**`）；**绝对禁止修改** `Cargo.toml`、`Cargo.lock`、`crates/app-nsh/Cargo.toml`、`crates/app-nsh/build.rs`、`third_party/**`、`crates/app-nsh/src/features/**`、`crates/{app,core,cli,relay}/**`！
- **保留全部既有通过回归**：`R2-01`（受控退出）、`R2-02`（写命令因果序）、`R2-07`（预算与采样）及 `Prep-A/C/D` 已获 GPT 6.3 Astra Ultra 解除阻断，修改时绝不破坏原有 81 项单测与既有语义！
- **权威依据必读**：先完整阅读主仓 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R3.md` 全文，并对照查看文中引用的 `crates/core/src/` 行号（只读核对协议行为，严禁改 `crates/core`）。

---

## 1. 必清 4 组 P1（严格对齐 `AUDIT_REPORT_R3.md` 第三节每一条反例与验收断言）

### 1.1 `R2-03`：隔离后台创建来源、切走不驱逐 B 正文、创建等待与写队列受理状态严格同步
- **反例一（Delegation 后台创建错认本地新稿）**：
  - `K/command/peer_rpc.rs:610–655` 会以 `SubmitOrigin::Delegation` 发布 `CoreEvent::PromptSubmitted { created_new_thread: true, .. }`；`K/model/composer.rs:305–311` 与 `K/model/mod.rs:7027–7044` 明确后台来源不应主动切换本机视图。
  - `N/bridge/reducer.rs:726–764` 当前只看 `created_new_thread` 与本地 pending，导致 Delegation 创建 `X` 消耗用户待创建 `Y`、把 `latest_selection`/恢复目标/活动标签切到 `X`，后续真创建 `Y` 反被当切走！
  - **修复**：在 `reducer.rs` 处理 `PromptSubmitted` 时严格核对 `origin`（只允许用户主动提交来源如 `SubmitOrigin::User`，先读 `K/model/composer.rs:305–311` 确认精确枚举变体！）、原草稿键、版本及 `selection_gen`；`SubmitOrigin::Delegation`（及一切非用户来源）**绝不**消费本地 `pending_thread_create`、**绝不**改 `latest_selection`/恢复目标/活动标签，仅按非激活后台摘要更新模型与侧栏！
- **反例二（切走到已加载会话 B 后收到 A 的创建回包，`apply_prompt_submitted` 驱逐 B 的正文！）**：
  - `N/bridge/reducer.rs:767–783` 在切走分支先调用了完整 `apply_prompt_submitted`，而 `K/model/mod.rs:7101–7135`（及 `4613–4648`）会驱逐其他会话正文、重建活动 item 序号、修改输入模型和过滤态；事后仅还原 `active_thread_id` **无法恢复**已被驱逐的 B 正文和序号！
  - **修复**：先只读核对 `K/model/mod.rs:7027–7135` 与 `4613–4648`：在切走分支（`!still_on_new_thread`，即当前活动线程已是 B 且 `B != created_tid`）**绝不能**调用会驱逐 B 正文的激活路径！只安全更新新线程 `A` 的侧栏摘要/列表元数据（或采用 `WorkbenchStore` 中非激活/非驱逐路径，确保 B 的 `transcript` 全部条目、活动 item 序号、草稿、搜索/过滤状态与焦点 **100% 原样保留**！），并按匹配版本清理 `A` 的原草稿。
- **反例三（受理前 15s 超时清掉身份，导致原创建与新提交双重创建；单槽跨 host/本地远端覆盖）**：
  - `N/bridge/dispatch.rs:2187–2236` 在发送前就记 `created_at` 并占单槽，且仅同远端 host 防重；若前序写正在人工阻断中，`CreateRemoteThread` 停在写队列未受理，15s 后超时清掉 `pending_thread_create`，用户再次提交并释放旧队头后会把**两次**创建都发出！
  - **修复**：
    1. 将 `PendingThreadCreate` 明确分为 3 态（例如 `PendingCreateLifecycle::QueuedUnaccepted { command_id: u64 }` → Core 真正受理后转为 `AcceptedAwaitingReply { accepted_at: Instant }` → 异常/超时转为明确终止态）；
    2. **仅在 Core 真正受理后才开始计 15s 回复时限！** 在写队列排队未受理期间绝不超时清除身份；
    3. 当该创建命令在人工背压中被**取消**、或遇 `Disconnected` 未受理被移除时，**同步清理**关联的 `PendingThreadCreate`（队列与 pending 严格原子一致）；
    4. 保留单槽时，只要当前已有任一未决创建（无论本地还是远端、无论同 host 还是跨 host），一律串行保护（阻止并发覆盖单槽），绝不允许旧排队创建与用户重试在写队列中共存！
- **必须补齐的 3 条最小回归断言（`bridge/mod.rs`）**：
  1. 本地 `Y` 首发前后交错 `SubmitOrigin::Delegation` 创建 `X`：断言 `X` 不消耗 `Y`、不改 `latest_selection`/恢复目标/标签，`Y` 成功后正文、标签、尾页完全一致；
  2. 切至已加载正文与筛选状态的 `B` 后再收到 `A` 的迟到 `PromptSubmitted { created_new_thread: true }`：断言 `B` 的全部 transcript 正文条目、活动序号、草稿、过滤态与焦点 100% 保持原值（零驱逐！）；
  3. 人工阻断队头超过 15s 后再释放：断言期间身份不被提前清除、不产生第二次创建、最终实际发送 `CreateRemoteThread` 次数严格为 **1** 且目标准确；另测取消同步清理队列与 pending、跨 host 串行保护、旧版本晚到不误清稿。

### 1.2 `R2-04`：被拒收/耗尽/断连/Lagged 丢失回包的搜索与历史页必须释放单飞槽并推进后继
- **根因**：`dispatch.rs:2332–2429` 在 Core 受理前就占住 `in_flight` 槽；当 `SearchThreads` / `LoadOlderTranscriptPage` / `LoadNewerTranscriptPage` / `LoadTranscriptUntilSeq` 连续 5 次自动重试全部被通道拒收（耗尽）、或通道 `Disconnected` 时，幂等命令被静默丢弃且**没有任何回调释放单飞槽**，导致 `206` 与 `213`（或 `207` 与 `211`）永久死锁！此外，若已受理请求回包丢在 `Lagged` 区间，`pump.rs:189–233` 也未结束其等待；且 `UiIntent::DispatchCore(SearchThreads)` 仍可旁路直发！
- **精确修复**：
  1. **区分“等待容量（queued）”与“确认在途（accepted in_flight）”**：在 `BackpressuredCommand` 上附带类型化读请求元数据（如 `ReadTrackMeta::Search(SearchTrackMeta)` / `ReadTrackMeta::Page(PageTrackMeta)`，与 `RecoveryCommandMeta` 同模式）；
  2. **真正受理后才置为 `in_flight` 等回包**；若仍在等待容量期间被新请求取代或取消（如换词/关面板/切线程/关抽屉），直接取消排队条目并立即可派发新请求；
  3. **拒收耗尽与断连必须精准释放槽并推进后继**：在 `dispatch.rs` 中，当带 `ReadTrackMeta` 的幂等读命令连续 5 次重试失败耗尽或遇 `Disconnected` 时，按具体请求标识释放对应协调器的待发/在途槽、记录可观测错误状态，并在通道恢复容量时自动推进下一个有效待发后继（`reducer` 推进的后继命令在 `pump.rs:1338–1339` 也必须走同一受控受理入口！）；
  4. **Lagged 恢复边界清理不明回包**：当 `Lagged` 发生时，对所有已受理在途但可能丢在缺口中的搜索/分页槽递增有效代并标记释放（或记为待排清过期代），防止永不返回的丢包锁死后续请求，同时丢弃随后迟到的异域/旧代晚包，并在恢复后重新派发仍有效的最新待发请求；
  5. **`DispatchCore(UiCommand::SearchThreads { .. })` 统一纳入 `SearchCoordinatorState`**（不再落入默认分支旁路直发！）。
- **必须补齐的最小回归断言（`bridge/mod.rs`）**：
  - 容量 1 通道：`Search A` 初发及全部 5 次自动重试均失败耗尽，其间排入 `Search B`；恢复容量后（**严禁伪造 A 的回包！**）断言 `B` 实际发送 **1 次**并正确归域写入；
  - 分别对 **`LoadOlderTranscript`、`LoadNewerTranscript`、`LoadTranscriptUntilSeq`** 执行同款“5 次拒收耗尽 → 恢复容量后继真实发出”验证；
  - 覆盖在途搜索/分页回包被 `Lagged` 吞掉、关闭重开与异域晚包：断言两个消费域均能持续发送且绝不串包；覆盖 `DispatchCore(SearchThreads)` 受控单飞。

### 1.3 `R2-05`：连续溢出时旧回包真实丢失不得误丢唯一新快照；背压期间与 Idle 晚包绝不污染模型
- **根因**：
  1. 代 1 `LoadInitialState` 已受理后，通道容量 1 在代 1 快照处触发第二次 `Lagged`（`K/control/subscription.rs:196–218` 真实跳过并丢弃了代 1 快照！）。`recovery.rs:357–375,584–616` 盲目递增 `stale_initial_to_drain=1`，导致代 2 唯一有效快照到达时被 `DropStale` 丢弃、6s 后假超时！(`HydratePinnedThreads` 同理)；
  2. 恢复超时/失败退回 `Idle` 后（`recovery.rs:829–844,433–436`），迟到的旧 `InitialStateLoaded` / `PinnedThreadsHydrated` 会被 `Idle` 直接 `Accept` 覆盖模型；
  3. 恢复期内即使当前代命令仍在背压未受理，未严格拦截先到的同型旧包（`pump.rs:715–729` 在归约后才推进）。
- **精确修复（四场景 100% 确定性闭环）**：
  1. **严格区分当前代命令“未受理”与“已受理”**：追踪 `current_stage_command_accepted: bool`（针对 `InitialSnapshot` 与 `HydratePinnedThreads` 以及活动线程重载）；只要当前代命令**尚未被 Core 受理**（仍在背压队列），任何先到的 `InitialStateLoaded` / `PinnedThreadsHydrated` **100% 确定为旧包**，先于 `reduce()` 直接 `DropStale`（并顺手扣减在途疑义计数，不发额外命令）！
  2. **Idle 绝不无条件放行未期盼的快照/补页**：在 `Idle` 状态下，仅当启动期确实在等待首快照（`awaiting_initial_snapshot`）或存在显式已受理的补页请求时才允许归约 `InitialStateLoaded` / `PinnedThreadsHydrated`；一旦恢复超时或失败退回 `Idle`，后续迟到的旧 `InitialStateLoaded` / `PinnedThreadsHydrated` **一律先于 `reduce()` 拦截丢弃**，绝不覆盖模型！
  3. **连续溢出疑义包后的有界确认补取（解决“旧+新各一份”与“旧包丢失仅新包到达”双场景！）**：
     - 当上一次 `Lagged` 时已有同型已受理命令（`ambiguous_prior_initial > 0` / `ambiguous_prior_hydrate > 0`），且当前代命令已被 Core 受理：
     - 收到首份疑义回包时：绝不拿未证实归属的疑义包直接改模型、解除隔离或清错误！将 `ambiguous_prior_*` 减 1 丢弃该疑义包，同时保留明确待核验状态并**立即触发 1 次有界确认补取**（发送 1 条同阶段 `LoadInitialState` / `HydratePinnedThreads`，每代有界上限防无限循环；若随后“真新包”已先于确认命令到达且 `ambiguous_prior == 0`，则真新包立即可证明 `>= 当前代` 并推进阶段/清隔离，未发的确认命令取消，已发的确认回包落入后续阶段/Idle 后由规则 2 安全丢弃；而若“旧包确实在二次溢出中丢失、首份回包就是唯一新包”，则这条有界确认补取会取回一份 100% 证明新鲜的快照，使当前代恢复**成功完成**而非 6s 假超时！）。
  4. **保留全部既有修复**：先刷 Lag 前缀再 ack、背压代校验、真实远端错误串匹配、`RecoveryTimeout` 超时出口与业务副作用保留全部维持不变。
- **必须补齐的 4 条最小回归断言（`bridge/mod.rs`，真实容量 1/2 订阅通道，断言实际派发命令序列、模型内容与成败状态）**：
  1. **旧、新各到一份**：旧包绝不污染模型、新包使代 2 成功；
  2. **旧包在第二次溢出中真实丢失，仅新包到达**：收到疑义包后发出有界确认补取，确认快照到达后代 2 **成功恢复**且模型对齐（不 6s 假超时！）；
  3. **恢复失败/超时转 Idle 后迟到旧 `InitialStateLoaded` / `PinnedThreadsHydrated`**：先于 `reduce()` 丢弃，模型零覆写；
  4. **代 2 重取仍在背压未受理时到达同型旧包**：直接丢弃、不推进代、不改模型，代 2 受理后新包正常成功。

### 1.4 `R2-06`：归档、撤权、满 64 容量与远端受阻时收敛唯一活动目标（标签/正文/选择/恢复零三分）
- **根因**：
  1. `[A, B, C]`（A 活动，B 相邻，C 同工作区更新更近）收到 `ThreadArchived(A)` 时：`model.apply_thread_archived` 选 C、`remove_session_tabs_authoritative` 选 B、`latest_selection` 和恢复目标仍停在 A → 界面高亮 B、正文 C、Lagged 恢复重取 A！
  2. 满 64 标签时 `reducer.rs:398–421` 先切模型再忽略 `open_and_activate_session_tab` 返回 `false` → 界面高亮第 64 号标签却展示第 65 号正文！
  3. `dispatch.rs:2579–2583,2609–2618` 在远端创建守卫拒绝切换之前就已持久化 `activate_session_tab`！
  4. `PairedPeerRevocationUpdated` / `PairedPeerRemoved` 撤权当前活动远端主机时，未同步切走 `latest_selection` 与恢复目标，导致后续 `Lagged` 仍尝试恢复已撤销主机！
- **精确修复**：
  1. **归档活动会话唯一目标收敛**：在 `reducer.rs` 处理 `ThreadArchived(archived_id)` 时：
     - 先判断被归档会话是否正是当前活动会话或当前活动标签；
     - 从模型归档并从权威标签移除后，**选定唯一可用后继目标**（规则：优先取移除后剩余的活动标签对应的真实存在线程；若无剩余合法标签则统一落回本地空白新稿 `None` / `LatestSelectionTarget::NewThread`）；
     - 用这**同一个**后继目标一次性同步：权威 `UiPreferences` + 内存 `SessionTabs` + `model` 活动线程与保留集 + `latest_selection` + 恢复目标 `notify_recovery_target`；若该后继目标正文尚未驻留，仅派发**一次**加载命令（`SelectThread` / `OpenRemoteThread`）；若无可用目标则清空活动选中、转入空白新稿！
  2. **撤权/移除对等主机唯一目标收敛**：`PairedPeerRevocationUpdated` / `PairedPeerRemoved` 命中当前活动远端主机（或 `latest_selection` 指向该被撤主机）时，按完全相同的单一后继目标收敛规则同步标签、模型、活动选择与恢复目标，确保 `Lagged` 绝不再向已撤销主机发起恢复！
  3. **满 64 容量诚实呈现无活动标签**：当 `ThreadSelected` / `RemoteThreadOpened` 激活的会话不在现有 64 标签内且满容被拒时，将 `session_tab_active`（持久化与内存同步）明确设为 **`None`**（诚实呈现“无高亮标签”），绝不在别的标签高亮下展示第 65 个会话的正文！
  4. **远端标签切换先过守卫再激活持久化**：在 `switch_to_session_tab_key`（`dispatch.rs:2579`）中，将 `check_pending_thread_create_timeout` 与 `is_remote_open_blocked_by_pending_create` 移到 `activate_session_tab` **之前**；被拦时直接提示并返回，绝不提前改高亮或落盘偏好！
- **必须补齐的 4 条最小回归断言（`bridge/mod.rs`）**：
  1. `[A, B, C]` 中相邻标签为 `B`、同工作区最近更新为 `C`：`ThreadArchived(A)` 后立即注入尾页与 `Lagged`，断言活动标签高亮、模型 `active_thread_id`、`latest_selection`、恢复重取目标、持久化偏好与重启后的 `UiStore` **六处 100% 指向同一目标**！
  2. 真实 `SelectThread -> ThreadSelected` 切入第 65 个会话：断言 `session_tab_active == None`（绝不高亮 `t-63` 展示第 65 号正文），偏好与内存完全一致；
  3. 撤权当前活动远端主机后立即触发 `Lagged`：断言 `latest_selection`、标签、模型与恢复命令全部切离被撤主机（零重取被撤主机！）；
  4. 远端待创建期间通过 `SwitchSessionTab` 切到同共享工作区远端标签：断言被拦截且 `session_tab_active` 与持久化偏好均保持原样未篡改。

---

## 2. 顺手清零的 3 处 Section 4 交接与守卫收口（共 ~60 行）

### 2.1 `Prep-B`：真实 `SendDraft` 绑定 `request_id` 与待复查快照（闭合端到端续验）
- 在 `store/mod.rs` / `contracts/ports.rs` 中将发前复查触发时生成的 `{ request_id, draft_key, draft_version, host_id, thread_id, annotations, outcome }` 暴露到 `store.transient.pending_preflight_review`（并在 `Ready`/实际发送/编辑该草稿/切走时自动清理或使旧版本失效）；
- 补齐端到端单测（使用真实 `handle_intent(&ui, UiIntent::SendDraft { .. })` + `message_annotations` 与 `diff_annotations` 两个替身）：
  1. 真实 `SendDraft` 返回 `Loading { request_id }`，从 `store.pending_preflight_review()` 取到真实 `request_id`；
  2. 期间编辑草稿（版本递增）后再发旧 `request_id` 通知 → 绝不发送；
  3. 未编辑时连续收到两次相同 `request_id` 的 `PreflightRevalidateNotice` → 只触发一次重验与发送，且 `Loading` 绝不被视作 `Ready`！

### 2.2 `Prep-E`：`GhostPresentTracker` 失焦/遮挡/切窗作废待确认键并推进帧下界
- 在 `contracts/viewport.rs:135–195`：`invalidate_on_window_blur`、`set_window_active(false)`、`set_window_occluded(true)`、`set_expected_window_id` 必须**同时清空 `pending_by_owner` 与 `presented_by_owner`**，并递增单调状态代/提升有效帧下界，确保失焦/遮挡前发出的旧回执在重新聚焦后**绝对无法**通过 `confirm_presented` 或启用 `Tab`！
- 补齐精确回归断言：“候选 `K` 登记为 pending → 失焦 → 重新聚焦 → 失焦前旧回执先到（断言被拒、`is_presented_for == false`）→ 推进 `layout_rev` 重新登记新键并收到更新帧号回执（断言通过）”；遮挡解除同样验证！

### 2.3 退出封口拦截迟到业务编辑 + 零可见行不签收整条会话
- **退出封口拦截（`dispatch.rs`）**：在 `*ui.shutdown_closing.borrow() == true` 时，直接拦截新的 `UiIntent::MutateDraft`（以及所有新业务写意图），同时完整保留内部 `flush_all_dirty_drafts` 的 `SaveDraft` 与 `DraftSaved` 回执接收！补一条“封口后迟到 `MutateDraft` 被拒且不污染等待集合”断言。
- **零可见行守卫（`contracts/viewport.rs:362–372`）**：`VisibleContentScope::matches` 当 `visible_item_ids.is_empty()` 时**返回 `false`**（零可见行绝不匹配并签收整条会话！调用方必须传入本帧实际绘出的非空行 ID 集合；若需针对无 `item_id` 的线程级事件签收，仅匹配明确标明空 `item_id` 的显式标记或非空可见行集，检查既有 `r2_07` 测试确保与新语义完全一致！）。补一条 `visible_item_ids: vec![]` 签收返回 `0` 且样本保持 `Unshown` 的断言。

---

## 3. 交付与自检纪律
1. **严禁运行任何 `cargo` / `rustc` 命令！** 但请在提交前静态逐行自检：
   - Rust 2024 语法、借用/生命周期、`RefCell` 绝不跨回调借用、无未使用导入/变量告警；
   - 运行 `rustfmt --edition 2024 --check` 覆盖全部修改 `.rs` 文件确保退出码 `0`；
   - 运行 `git status --short` 与 `git diff --name-only feat/nsh-migration..HEAD` 确认 **100% 落在 `crates/app-nsh/src/` 既有共享层父文件内**（零改动 `Cargo.toml`/`Cargo.lock`/`build.rs`/`third_party/**`/`features/**`/`crates/{app,core,cli,relay}/**`）。
2. 在分支 `wo/205d-stage1-r3-closure` 提交清晰 commit（严禁推送远程），并向主监督汇报：
   - 精确 Commit SHA 与改动文件列表；
   - `R2-03`/`04`/`05`/`06`、`Prep-B`/`E` 与两条守卫的逐项闭环映射及新增回归测试名称。
