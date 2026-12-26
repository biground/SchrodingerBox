# 派工任务书：`213j` — `F-Wave2B` R3 右栏检视器/消息增强/对话流消费端加固闭环（`C02` 211 侧 + `D06`/`D07`/`D08`/`D09`/`D10`/`D11`/`D13`）

- **基线与工作树**：切自 `feat/nsh-migration @ dc8e53eb37b788434373450c5e32d5bf0c40a038`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213j-wave2b-r3-leaf-domains`（分支 `wo/213j-wave2b-r3-leaf-domains`）。
- **参考审计报告**：务必先精读 `.workorders/F-Wave2B/AUDIT_REPORT_R3.md` §二（`C02`）与 §五（`D06`、`D07`、`D08`、`D09`、`D10`、`D11`、`D13`）。
- **严格可写白名单（与并行工单 `213i` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/features/workspace/**`
  2. `crates/app-nsh/src/features/message_extras/**`
  3. `crates/app-nsh/src/features/transcript/**`
  - **严禁**修改其他任何目录（包括 `contracts/`、`store/`、`bridge/`、`shell/`、`features/{cards,commands,composer,auxiliary,sidebar}/**`）！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译和单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问工具；
  - **仅依赖当前工作树已有的 `store`/`contracts`/`bridge` 接口**（不假设并行工单 `213i` 新增任何新函数签名）；
  - 生产代码严禁新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`，零直接 `model.borrow_mut()`；UI 字号 `>= 15px`。

---

## 必须 100% 闭环的 1 项 P1 消费端（`C02`）+ 7 项高价值 P2（`D06`/`D07`/`D08`/`D09`/`D10`/`D11`/`D13`）

### 1. `C02`（211 `features/workspace/{mod.rs, files_library.rs, tests.rs}` 侧）：检视器落地/失败身份收敛与丢弃终态必可重试
- **问题要点**（配合并行单 `213i` 在父层固定原始 `generation` 与跨根不合并）：
  1. 在 `workspace/mod.rs:2245–2288`（`page_outcomes` `LibraryInspector` `Failed` 监听器）：当 `st.generation > 0` 且 `notice.generation > 0` 时，**要求 `st.generation == notice.generation`**（仅当 `st.generation == 0` 尚未完成代次绑定时才回退 `st.before_seq == notice.cursor_seq`），或者当协调器中已没有任何 `LibraryInspector` 活跃槽位时兜底清零，彻底防止旧代次迟到 `Failed` 误清同线程新发起请求的 `library_history_loading`（回应 `R-213h P2-2` & `C02`）！
  2. 在 `workspace/mod.rs:1446–1477`（`consume_pending_library_inspector_page`）：
     - 若 `library_history_loading` 当前记录的目标线程与收到页面同线程，但因代次失配（且协调器中已无 `st.generation` 对应的活跃 `LibraryInspector` 请求！）或因迁根失配而被丢弃时：**必须在丢弃旧页的同时调用 `clear_library_history_loading()` 释放单飞锁**（若协调器中仍有属于当前 `st.generation` 的在途/排队请求则保留等待真回包），确保**任何被丢弃的终态绝不会把 `library_history_loading` 卡死在不可重试状态**！
  3. 同时在 `files_library.rs::request_library_older_history` 入口增加自愈守卫：若 `ctl.library_history_loading` 非空，但 `cx.store.page_coordinator.borrow()` 中已不存在任何 `PageConsumer::LibraryInspector` 的在途/待派/排队请求（孤儿 loading），先自动清理旧 loading 再正常发起新请求！

### 2. `D08` & `D09`（`features/workspace/{mod.rs, tests.rs}`）：拒绝理由备份必达回收 + 远端清理严格核对 `shared_workspace_id`
- **`D08`**：在 `reconcile_failed_pending_reason_for_key` 与 `restore_failed_pending_reason_backups_inner` 中：当某键在 `ui.interaction_submission_state(&shared_key)` 中已为 `None` **且** 该交互在权威 `ui.model.borrow()` 中已不再是活跃待处理交互（`!is_live_approval`）时，**立即从 `submitted_pending_reason_backups` 移除该备份**！同时给 `submitted_pending_reason_backups` 增加有界上限（如 `256` 条，满时优先清理非活跃项或最早插入项），彻底杜绝仅靠快照消失结算时的内存驻留。
- **`D09`**：在 `clear_pending_reason_and_backup_for`（及 `RemoteInteractionResolved` 观察器调用处 `mod.rs:753–773, 2518–2523`）中：传入并核对 `shared_workspace_id: Option<&str>`（当事件或模型可解析出唯一 `shared_workspace_id` 时严格按完整四元组匹配清理；若事件未携带且同主机同 `thread_id` 在多个共享工作区存在同名未决交互则只清已不在 `pending_interactions` 的那个工作区条目），绝不跨共享工作区误删另一空间的草稿或备份！

### 3. `D06` & `D07`（`features/message_extras/{mod.rs, preflight.rs}` + `features/transcript/stream.rs`）：旧页被取代的 `Failed` 不误杀同会话新活跃请求 + 失败去重记录同帧老化
- **`D06`**：
  - 当同一会话的新分页请求取代旧待派请求时，父层会先登记新请求再同步为被替换的旧请求发出 `PageOutcomeKind::Failed`。
  - 在 `210`（`message_extras/preflight.rs::notify_preflight_page_error_for_target` 或 `mod.rs` 监听处）：收到 `(host_id, thread_id, Older)` 的 `Failed`（可传入 `notice.cursor_seq` 与 `notice.generation`）时，先检查每条 `PendingPreflightEntry`：若某条等待项所请求的游标 `entry.last_requested_cursor` 当前**仍在 `ui.page_coordinator.borrow().is_page_active_for(PageConsumer::Transcript, host_id, thread_id, PageDirection::Older, cursor)` 中处于活跃态**（说明失败的是被取代的另一游标/旧代次，而当前请求的新游标仍在协调器正常在途/排队！），**保留该活跃等待项不要误判 `PageLoadFailed`**！
  - 在 `207`（`transcript/stream.rs::clear_failed_pagination_for_target`）：收到 `(host_id, thread_id, direction)` 的 `Failed` 时，检查 `ui.page_coordinator.borrow()` 中当前是否**仍有该 `(Transcript, host_id, thread_id, direction)` 的活跃在途/待派/排队请求**：若有活跃新请求在途（即本次 `Failed` 仅属于刚被取代或过期丢弃的旧代次），**不要清掉新请求的 `pending_older`/`pending_newer`/`pending_until_seq`/`pending_focus_locate`/`active_reveal`，也不要弹出误导性失败 Toast**！只有当该目标在该方向已无活跃请求时才执行失败清理与 Toast！
- **`D07`**：
  - 将 `210`（`message_extras/mod.rs`）与 `207`（`transcript/stream.rs`）的 `recent_failed_page_outcomes` 记录补上 `(host_id, thread_id)` 与 `Instant` 时间戳（仅在极短同批次窗口如 `<= 50ms` 内用于吞掉紧随其后的同帧 `CoreEvent::Error` 观察器回调，每次进入 `CoreEvent` 观察器时自动淘汰过期或非同轮条目），彻底消除跨帧残留误吞后续同文错误的可能！

### 4. `D10`、`D11`、`D13`（`features/message_extras/{annotations.rs, prompt_rail.rs, mod.rs}` + `features/transcript/stream.rs`）：删除竞态防复活、失效选区联动关浮层、Prompt Rail 补页失败退出 Loading
- **`D10`（`annotations.rs:181–248`）**：
  - 在 `commit_popover_annotation_upsert` 中：当 `pop.annotation_id` 为 `Some(existing_id)`（**编辑既有批注模式**），但实时从 `model.draft_annotations_for(target_owner)` 中已找不到 `existing_id`（说明用户在浮层打开期间已从底部输入框附件芯片将该批注删除！）时：**严禁再用浮层旧快照重新创建/复活该批注**！应直接关闭批注浮层（`close_annotation_popover`）并弹出明确提示 Toast（如 `"该批注已被移除，未保存修改；如需添加请重新划选文本"`），0 写入！
- **`D11`（`transcript/stream.rs` + `message_extras/{mod.rs, annotations.rs}`）**：
  - 在 `message_extras/mod.rs` 的 `UiIntent::Custom` 处理器（或 `DismissOverlay`）中支持动作 `domain: "message_extras", action: "close_unpersisted_selection_popover"`（仅当当前 `ctrl.annotation_popover` 处于 `annotation_id.is_none()` 即尚未保存的新选区批注浮层，且属于指定会话/行或当前会话时，调用 `close_annotation_popover_without_focus_restore` 完整清理控制器浮层对象与 `overlays.annotation_popover_open`！已保存批注的编辑浮层不受折叠选区影响）；
  - 在 `transcript/stream.rs` 的 `invalidate_stale_outer_selection` 与 `toggle_turn_process_expanded` 清理失效选区时，同步派发上述关闭意图，彻底统一选区与 210 控制器浮层对象的生命周期（折叠再展开绝不残留幽灵浮层）！
- **`D13`（`message_extras/{mod.rs, prompt_rail.rs}`）**：
  - 在 `message_extras/mod.rs` 的 `page_outcomes` `PageOutcomeKind::Failed` 分支（当 `notice.consumer == PageConsumer::Transcript && notice.direction == PageDirection::Older`）：同步调用 `prompt_rail` 清理与 `(notice.host_id, notice.thread_id)` 匹配的待补页跳转等待态（`pending_rail_jump` / `LoadingTarget`）并刷新 `prompt_rail` 信号，确保点击未驻留 Prompt Rail 锚点遭遇同步断连或异步补页失败后立即退出 `"加载中"` 状态！

---

## 必须新增的回归单元测试
1. **`C02`、`D08`、`D09`（`features/workspace/tests.rs`）**：
   - `C02` 211 侧：模拟代次失配/迁根丢弃页且协调器无活跃请求时，`library_history_loading` 自动清零且立即可再次成功调用 `request_library_older_history`；旧代次 `Failed` 不误清当前活跃新代次 loading；
   - `D08`：审批未收到 `InteractionResolved` 而直接通过权威快照结算（共享锁变 `None` 且交互从 `pending_interactions` 消失）后，`submitted_pending_reason_backups` 自动清零不泄漏；
   - `D09`：同远端主机 `H` 下两个不同 `shared_workspace_id`（`ws-1` 与 `ws-2`）存在同 `thread_id + interaction_id` 草稿/备份时，`ws-1` 结算绝不误删 `ws-2` 的草稿或备份。
2. **`D06`、`D07`、`D10`、`D11`、`D13`（`features/message_extras/tests.rs` + `features/transcript/tests.rs`）**：
   - `D06`：同会话新游标请求取代旧待派请求触发旧请求 `Failed` 时，新请求的 `207` `pending_older`/`pending_focus_locate` 与 `210` `pending_preflights` 均完好保留且无误导错误 Toast；
   - `D10`：打开既有批注编辑浮层后，先派发 `RemoveAnnotation` 从草稿移除该批注，再点浮层「保存批注」或「仅加摘录」：断言**不复活该批注**（草稿批注数仍为 0）且浮层干净关闭；
   - `D11`：展开 `TurnProcess` 划选打开新建批注浮层（未保存）→ 折叠再展开该 `TurnProcess`（或选区失效）→ 断言 `210` 控制器 `annotation_popover` 对象与 `overlays.annotation_popover_open` 同步清空，不重挂幽灵浮层；
   - `D13`：Prompt Rail 点击未常驻旧锚点进入加载等待后，注入同步断连或异步分页 `Failed`，断言立即退出 `LoadingTarget`。

## 交付检查清单
1. 对本单全部修改 `.rs` 文件运行 `rustfmt --edition 2024 --check` 确认退出码 `0`；
2. 检查 `git diff --name-only dc8e53eb..HEAD` 严格仅含 `crates/app-nsh/src/features/{workspace,message_extras,transcript}/**`，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213j-wave2b-r3-leaf-domains` 并回报精确 `HEAD SHA`、改动文件清单与逐项证据。
