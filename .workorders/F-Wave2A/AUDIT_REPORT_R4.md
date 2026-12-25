# Native Shell 迁移 · Wave 2A 增量终审 R4

Verdict: go

P0: 0 / P1: 0 / P2: 2

**审查人**　F-Wave2A　　**日期**　2026-12-25　　**分支**　`feat/nsh-migration`

**R3-P1-01 已关闭，建议 S 放行 Wave 2A。** 远端停止失败后，用户在原回合仍运行时点击“+”追加 Y，队列继续暂停。原回合随后正常完成时，自动出队在读取队首前即被拦截。新增回归还验证了同批无关线程可正常发送，以及显式恢复后只发送用户指定的 X1。

本轮仅复核 `.workorders/F-Wave2A/AUDIT_REPORT_R3.md` §3 的唯一遗留 P1。沿用历轮增量计数方式，P2 为 `.workorders/209d/REVIEW_R1.md` §3 的两条非阻断观察。更早各轮的 P2 未在本轮重审，不重复计数或销项。

## 1. 版本、范围与取证

| 核查项 | 结果 |
|---|---|
| R3 终点 | `1afc7b479790415c34718660a87568a51ca3d530` |
| 209d 交付 | `191d8f2994cf1726bea708ed4e03e420ccd9afd6` |
| 合入终点 | `38fc7d967a2abb11e8d04185fbf9c75c38cd6c86`。第一父为 R3 终点，第二父为 209d 交付。交付与合入的树均为 `1648172dabf1bdc587d7adc20862519d74725160`，两者差异为空。 |
| 两个变更文件 | `crates/app-nsh/src/features/composer/queue.rs` 增 3 行、删 2 行，`tests.rs` 仅在末尾新增 243 行。路径集合与 `.workorders/209d/DELIVERY.json` 一致。`git diff --check` 退出码 0，工作区两文件按 LF 归一化后均与合入终点 blob 一致。 |
| 冻结文件 | R3 清单所列 42 条独立路径与本轮变更零交集。逐份核对工作区原始内容、LF 归一化内容和 R4 终点 Git blob 的 SHA-256，42/42 均与清单相符。 |

`.workorders/F-Wave2A/FROZEN_BASELINE_SHA256.json` 仍以 R3 终点为基线，清单本身的 SHA-256 为 `2209356c652cde9acc2844450c5a99c86483fbd884840c4d10d53d0ae29ee5dd`，与 R3 记录相同。以下源码行号以 R4 合入终点为准，未注明目录的文件均位于 `crates/app-nsh/src/features/composer/`。

## 2. 暂停状态与实际派发路径

1. **停止与失败回执。** `dock.rs:2383–2404` 在派发停止命令前按目标写入 `stop_pending_threads` 并调用 `pause_owner`。`mod.rs:218–228,393–400` 解析 `StopRemoteThread(host/tid)` 错误，清除该目标的等待标志并保持暂停。
2. **运行中追加。** `dock.rs:2188–2204,512–555` 的“+”进入 `ForceQueue → UiIntent::QueueDraft`。`mod.rs:466–470` 将其交给 `queue.rs:297–379` 的 `enqueue_draft_for_composer`。`queue.rs:96–137` 已删除原有的 `self.paused_owners.remove(&owner_key)`，仅将快照追加到目标队尾。`enqueue` 和运行中选择排队的 `SteerOrQueue` 也走同一写入路径，见 `queue.rs:89–92,401–408`。
3. **自然完成。** `crates/app-nsh/src/bridge/reducer.rs:2464–2471` 对普通远端状态推送仍记 `was_user_stop=false`。`mod.rs:437–441` 触发整批处理，`queue.rs:797–819,830–846` 对每个候选目标单独复核。只要 `is_paused` 为真，即使停止等待标志已清，也会在 `peek_front` 和自动预检之前跳过该目标，并继续处理其他线程。
4. **解除暂停。** 逐一核对 `paused_owners` 写入点和 `resume_owner` 生产调用方。保留队列的恢复操作限于下表。另有 `queue.rs:215–228`、`mod.rs:341–373` 的线程归档、Peer 移除或撤销清理，会同时移除相应队列和暂停记录。普通追加、移除单项及队首回插均不清除暂停。

| 用户操作 | 解除条件与代码位置 |
|---|---|
| 恢复队列 | `dock.rs:1772–1793`、`queue.rs:415–427` 仅解除暂停并刷新界面，恢复动作本身不提交消息。 |
| 立即发 | `dock.rs:1889`、`queue.rs:435–450` 先按目标和队列 ID 找到指定项，再解除暂停并进入预检。 |
| 发送全部 | `dock.rs:592–604`、`queue.rs:492–519` 显式解除该目标暂停，再按顺序处理队首。 |
| 显式开启新回合 | `preflight.rs:594–619` 仅在父层返回 `Accepted` 或 `QueuedBackpressure` 且无来源队列 ID 时解除对应线程的暂停。有队列 ID 的接管分支只移除对应项。 |

## 3. R3 §3 四步反向时序回归

新增用例 `r3_p1_01_stop_error_followed_by_running_plus_enqueue_preserves_pause_until_explicit_resume` 位于 `tests.rs:4702–4943`。夹具配置在线、未撤销、无待交互的活动远端线程 `host-p/r-target`，预置 [X1, X2]，另给运行中的本地线程 `thr-other-ok` 预置一项。

`tests.rs:122–180,4030–4050` 显示用例安装 Composer 的意图处理器和事件观察器，通过真实意图派发、reducer、`commit_dirty` 与 UI 效果回放推进状态。测试直接调用按钮对应的处理函数，使用内存命令接收器逐阶段收集并清空命令。下表的发送次数指提交给该接收器的命令数，未连接真实 Peer 或模拟 GUI 点击。

| 步骤 | 已核对的断言 | 判定 |
|---|---|---|
| 1. 停止后先到错误 | `tests.rs:4770–4823` 只派发一条目标匹配的 `StopRemoteThread`。单独回放错误后，目标仍为 Running，等待标志已清、暂停保留，无新增命令。 | 通过 |
| 2. 运行中追加 Y | `tests.rs:4825–4858` 经文本变更和 `ForceQueue` 入队。仍暂停、无停止等待，命令仅允许 `SaveDraft`。活动稿已清，队列顺序为 [X1, X2, Y]，前两项与原快照逐字段相同。 | 通过 |
| 3. 两目标同批完成 | `tests.rs:4860–4902` 同批回放远端及本地 Completed。唯一命令是无关线程的 `SubmitPrompt("other-ok")`，其队列清空。远端零发送、仍暂停，三项快照完整相等。 | 通过 |
| 4. 恢复后立即发 X1 | `tests.rs:4904–4943` 恢复后暂停解除，命令为空，三项不变。再按 X1 的 ID 立即发，恰有一条主机、线程和正文均匹配的 `SendRemoteThreadPrompt`，剩余 [X2, Y] 与原快照尾部完全一致。 | 通过 |

**回归能直接识别原缺陷。** R3 旧实现会在第 2 步清除暂停，直接违反 `tests.rs:4829–4832` 的断言。第 3 步额外核对了目标隔离和完整队列，`queue.rs:39–57` 的 `QueuedDraftItem` 派生结构相等比较，覆盖队列 ID、目标、完整载荷和元数据。原有完成先到、异步续验及断连保全用例均原样保留。

## 4. 两项非阻断观察

| 编号 | 观察与处理意见 |
|---|---|
| R4-P2-01 | `queue.rs:184–213` 在逐项移除至空时保留暂停。随后普通追加仍继承暂停，队列非空时可通过 `dock.rs:1772–1793` 的“恢复队列”解除。符合本轮持续暂停要求，后续可评估是否需要更明显的暂停提示。 |
| R4-P2-02 | 新用例第 4 步覆盖“恢复队列”和“立即发”。“发送全部”从暂停态解除的分支已静态核对，未在该用例中单独断言。后续可补同一起点下的批量发送测试。 |

## 5. 验证边界与放行意见

主监督 S 提供的合入后结果为格式检查退出码 0，应用二进制及测试检查 0 告警，连续 3 轮多线程测试每轮 197 通过、0 失败。依赖树含 321 个唯一 crate，0 GPUI、0 QuickJS，单一 `nsh-core v0.11.0`。`.workorders/209d/DELIVERY.json` 的合入后测试记录与 S 一致。

本轮由 F-Wave2A 单会话独立完成静态核查，未派生子代理，未运行编译、测试或 GUI。仅写入本报告，未改动业务源码、冻结清单、既有报告、派工书或看板。

**放行意见为 go。** R3 §3 的误发路径已关闭，四步验收均有对应断言。两项 P2 不阻断 Wave 2A 放行。
