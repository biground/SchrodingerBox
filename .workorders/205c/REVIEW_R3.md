# 增量复核签收报告 · `R-205c` Round 3（`5c30c39..2a17b5d`，4 处残留 P2 收口）

```
verdict: approve
checked_commit_sha: 2a17b5dba8082ac10bb21ef3e7961286c40e997e
baseline_of_increment: 5c30c39fe75c1bafd0829f16c8d72fcd65ea9521
branch: wo/205c-stage1-r2-closure
increment: 6 files, +444 / -80, all under crates/app-nsh/src/
```

**复核方式**　只读增量审查：`git log/diff --stat/--name-only`、逐文件阅读 `5c30c39..2a17b5d` 补丁与当前源码，按 `REVIEW_R2.md` 的 R2-P2-01/02/04/05 逐条反例复推。**未运行任何 `cargo` / `rustc` / 测试 / 格式化器**，未修改源码、清单、锁文件或 Git 状态（`git status --porcelain` 为空），仅写入本报告。编译/测试/格式结论引用任务书给出的主监督 S 验证记录（81 passed / 0 failed / 0 ignored、`cargo check` 0 告警、`rustfmt --check` 退出码 0），本人未独立复现。

---

## 一、范围核验

`git diff --name-only 5c30c39..2a17b5d` 共 6 个文件，全部在 `crates/app-nsh/src/` 共享层（冻结基线父文件）：

`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`store/mod.rs`。

- `Cargo.toml`、`Cargo.lock`、`build.rs`、`third_party/**`、`features/**`、`crates/{app,core,cli,relay}/**`：**零改动**。无新增依赖、无锁文件变更。

---

## 二、4 处残留逐条核验

| 编号 | 状态 | 复核证据 |
|---|---|---|
| **R2-P2-01** 创建前已在途的未知远端 `OpenRemoteThread(X)` 被认领 | **闭合** | `store/mod.rs:350-354,679-681` 新增 `PendingThreadCreate.preexisting_remote_thread_ids` 与 `UiStore.in_flight_remote_opens`；`dispatch.rs:1274-1290,2070-2082,2630-2645` 在三处派发 `OpenRemoteThread` 时登记 `(host,tid)`，仅在 `Disconnected` 时撤回；`dispatch.rs:2165-2186` 在创建派发时刻快照"已存在于 `remote_host_states` 的线程 + 同 host 已在途远端打开"；`reducer.rs:1516-1532` 认领条件改为 `tid ∉ preexisting_remote_thread_ids`。`reducer.rs:1512-1514` 在 `RemoteThreadOpened` 到达时移除在途项，`:2141-2148` 在 `Error("OpenRemoteThread(host/tid)")` 时移除。测试：先 `SelectThread(rem-inflight-x)` 使在途，再建新稿发送；迟到的 `RemoteThreadOpened(rem-inflight-x)` 不再劫持 pending。 |
| **R2-P2-02** 拦截前移 + 切走分支按版本清稿 | **闭合** | `dispatch.rs:1230-1249`：`SelectThread` 远端分支把 `check_pending_thread_create_timeout` + `is_remote_open_blocked_by_pending_create` 判定移到 `flush_all_dirty_drafts`/`latest_selection`/`page_coordinator`/`notify_recovery_target` 之前，被拦时仅弹提示 + `commit_dirty` 后直接 `return`，不再污染选择意图与恢复目标；`dispatch.rs:2608-2620` 对 `dispatch_select_for_tab_key` 的远端标签切换同样前置守卫。`reducer.rs:1536-1552,1574-1583`：切走分支改为 `released_switched_create: Option<PendingThreadCreate>` 携带被释放的 pending，`!accept_active` 分支据此按 `clear_draft_if_version_matches` 版本匹配清稿（恢复 `b7908a7` 语义），仍不抢焦、不绑流。测试断言被拦 `SelectThread` 不改 `latest_selection`，且切走且版本未变时原稿被清空、活动线程仍为 `thr-local`。 |
| **R2-P2-04** 恢复结束释放误伤恢复期间新提交的创建 | **闭合** | `recovery.rs:230-235,278-286,602,834-838` 新增 `recovery_started_at`/`last_finished_recovery_started_at`：`begin_resync_at` 记录本轮恢复开始时刻，`finish_recovery` 将其转入 `last_finished_*`；`dispatch.rs:2300-2320` 的 `release_ambiguous_pending_create_after_recovery(ui, recovery_started_at)` 仅释放 `created_at <= recovery_started_at` 的 pending；`pump.rs:176-177,192,394-405` 以 `entered_recovery` + `last_finished_recovery_started_at().or(recovery_started_at)` 判定并传参。测试分别验证：恢复开始前登记的 pending 在恢复完成后被释放；`Lagged` 之后才登记的 pending 在恢复完成后仍保留。 |
| **R2-P2-05** 新建线程先入 `remote_host_states` 被 `already_known_remote` 反向误伤 | **闭合** | `reducer.rs:1516-1532` 删除旧的 `already_known_remote` 现查逻辑，改为创建时刻快照集合 `preexisting_remote_thread_ids`；创建后才经 `RemoteHostThreadsLoaded` 进入列表的新线程 `T` 不在快照中，`RemoteThreadOpened(T)` 仍被认领并正常转换选择/清稿。测试：创建开始后向 `remote_host_states` 插入 `rem-fresh-t`，随后 `RemoteThreadOpened(rem-fresh-t)` 被认领、`latest_selection` 转为 `Thread(peer-p2, rem-fresh-t)`、版本匹配清稿。 |

**结论**：`REVIEW_R2.md` 指出的 4 处残留全部闭合，且有对应回归断言（`r_205c_p2_boundary_regression_suite` 增量扩展，`bridge/mod.rs:5237-5585`）。

---

## 三、回归与静态核对

- 未发现对已签收 `R2-01..R2-07`、`Prep-A..E` 及前两轮 P2 修复主路径的回归：`transport_disconnected`、`finish_recovery` stale 清理、超时重排、组合复查器过滤、`UpdatePreferences` 保标签、`handle_workbench_window_open_change` 等均未被改动语义。
- `PendingThreadCreate` 全部构造点（`dispatch.rs:2187`、测试两处）均已补齐 `preexisting_remote_thread_ids`；`store/mod.rs:12` 已导入 `HashSet`；`release_ambiguous_pending_create_after_recovery` 签名与唯一调用点（`pump.rs:404`）一致。
- `reducer.rs:1512-1514` 的 `in_flight_remote_opens` 移除与 `Error("OpenRemoteThread(host/tid)")` 移除配对；`Disconnected` 时派发侧立即撤回登记。
- 无新增 `unsafe`、无新增 `RefCell` 跨回调借用。

**两条不阻断的观察（不计问题）**
1. `switch_to_session_tab_key` 先 `activate_session_tab(tab_key)` 再调 `dispatch_select_for_tab_key`；当远端标签切换被 pending 创建拦截时，标签 active key 已切换而视图未切换（提示用户稍后重试）。极窄且仅影响标签高亮，可在后续 Wave 2A 交接中顺带处理（把远端守卫上移到 `activate_session_tab` 之前）。
2. `in_flight_remote_opens` 仅在 `RemoteThreadOpened` / `Error("OpenRemoteThread(..)")` / `Disconnected` 时移除；若某次已受理的远端打开既无回包也无错误，条目会残留。因该集合只用于排除"创建前已存在的 tid"参与认领，残留 id 不会与新创建线程 id 冲突，无主line影响。

---

## 四、裁决

`verdict = approve`，`checked_commit_sha = 2a17b5dba8082ac10bb21ef3e7961286c40e997e`。

- `REVIEW_R2.md` 的 4 处残留（R2-P2-01/02/04/05）全部真实闭合；`REVIEW_R1.md` 16 项 P2 与前两轮签收的 `R2-01..R2-07`、`Prep-A..E` 主路径均无回归。
- 未发现 P0/P1/P2 级新问题（仅 2 条非阻断观察）。
- 同意从 `2a17b5dba8082ac10bb21ef3e7961286c40e997e` 向 206/207/208/209 扇出。

**本报告仅针对 `2a17b5dba8082ac10bb21ef3e7961286c40e997e`（增量 `5c30c39..2a17b5d`）；未运行 Cargo/rustc，未修改任何源码与 Git 状态。**
