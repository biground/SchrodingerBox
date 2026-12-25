# SchrodingerBox NSH 全量迁移 — Wave 2B 闭环交接档案（2026-12-25 23:47）

## 1. 当前集成主干与精确坐标

- **仓库根**：`D:\WorkSpace\Everything\gpui-harness-workbench`
- **当前分支**：`feat/nsh-migration`
- **业务代码合并基线 HEAD（合入 `213b/c/d/e` 全部四单）**：`d71d78c0ab3566e0193cf7551d98be8b7d07c678`
  - 紧随其后的最新提交为本交接时刻的 `.workorders/` 台账与交接档案提交（零业务代码变更，工作区 `git status --short` 100% 干净）。
- **上次 `F-Wave2B` R1 审计基线**：`b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb`（`.workorders/F-Wave2B/AUDIT_REPORT_R1.md`，`Verdict: no-go | P0: 0 / P1: 15 / P2: 8`，GPT 6.3 Astra Ultra `thr-1a2ad3ed441-475`）
- **`F-Wave2B` R2 增量对比区间**：`b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb..d71d78c0ab3566e0193cf7551d98be8b7d07c678`（45 个 `.rs` 文件，`+16728 / -1656`，全部严格落在 `crates/app-nsh/src/**`）

## 2. 本轮已完成并合入的四张闭环单（全部 15 项 P1 + 8 项 P2 已收口）

| 工单 | 分支 | 分支 HEAD | Merge SHA (`feat/nsh-migration`) | 独立复审 (`pi / office/group/deepseek-flash / high`) | 覆盖范围与闭环项 |
|---|---|---|---|---|---|
| **`213b`** | `wo/213b-wave2b-parent-closure` | `ef2be7c1e8f2075086e001af587a09f6382b959b` | `7b83f4245ba6be6f30427781d04d637ed8e384c3` | `R-213b` (`thr-1a2ad6eee76-488`) R3 **`approve_with_notes` (0 P0 / 0 P1 / 4 P2)** | 共享父层契约 + 213/209/206（15 文件）：P1-01/02/04/06/11/15 共享契约、P1-05 父层、P1-07 审批原子锁与断链/耗尽回收、P1-12 命令执行注册与去 `unreachable!()`、P1-13 导入回执与防死锁、P1-14 搜索多消费者隔离、P2-04/05/06 |
| **`213e`** | `wo/213e-wave2b-aux-composer-closure` | `e213f97eed4555a5054828fc2c14698c28a6db2d` | `66cbed5c42cb2783fab96536fff317205833faf2` | `R-213e` (`thr-1a2ada84b81-534`) R1 **`approve_with_notes` (0 P0 / 0 P1 / 7 P2)** | `features/auxiliary/**` + `features/composer/**`（11 文件）：P1-01 多槽预检、P1-02 合成引用常量、P1-04 BTW 单消费者、P1-08 稳态 `save_owner` + `Drop` 落盘、P1-11 `ComposerDraftBridge`、P1-12 `aux.*` 与 4 个 composer 动作、P1-15 `btw_stream_rev` 信号拆流、P2-01 |
| **`213c`** | `wo/213c-wave2b-workspace-closure` | `9a117ca6f7aa4677fd45d723cbe5873cae7c6d6e` | `e18f214f3de7607bd6b9e5f3683f9cf423b17449` | `R-213c` (`thr-1a2ada062d4-518`) R2 **`approve_with_notes` (0 P0 / 0 P1 / 0 P2)** | `features/workspace/**` + `platform_open.rs`（7 文件）：P1-01 排队轨与内容寻址缓存、P1-06 Watch 四元组审批直达、P1-07 共享审批锁与拒绝备注保留、P1-08 稳态 `task_owner` + Drop 守卫、P1-09 Git 实时重读与锚点/`expected_version`、P1-10 `LibraryTargetKey` 全隔离、P1-12 8 条 `workspace-211:*` 命令、P2-03/05/07/08 |
| **`213d`** | `wo/213d-wave2b-transcript-extras-closure` | `8fb09f5fa45689ef4e948f4b44a9b424969b741a` | `d71d78c0ab3566e0193cf7551d98be8b7d07c678` | `R-213d` (`thr-1a2ada38241-526`) R3 **`approve_with_notes` (0 P0 / 0 P1 / 3 P2)** | `features/transcript/**` + `features/message_extras/**`（12 文件）：P1-01 补页预算/错误隔离与预检闭环、P1-02 合成引用精确回退与多批注合并、P1-03 选区真路径反算 + 展开 `TurnProcess` 容器 `.select_none()` 隔离与子项分段偏移映射、P1-04 BTW 选区负载、P1-05 焦点定位跨页续查与 `PRIORITY_SEARCH` 行内高亮、P1-06 巡检/Watch 审批四元组、P2-02 及系统通知恢复可复制 |

## 3. 合入后全量串行实证（`feat/nsh-migration @ d71d78c0`）

- `rustfmt --edition 2024 --check`（全部 45 份修改 `.rs` 文件）：退出码 **0**
- `cargo check -p workbench-app-nsh --bins --tests --locked`（`CARGO_BUILD_JOBS=2`）：退出码 **0**，`workbench-app-nsh` **0 告警**（仅有既有的 3 条 `workbench-core` `Reg*` 告警）
- `cargo test -p workbench-app-nsh --locked`（多线程连续 3 轮）：
  - Round 1：**305 passed; 0 failed**（`0.76s`）
  - Round 2：**305 passed; 0 failed**（`0.77s`）
  - Round 3：**305 passed; 0 failed**（`0.77s`）
- `cargo tree -p workbench-app-nsh --locked --prefix none --format "{p}"`：434 唯一包、**0 GPUI crate**、**0 QuickJS crate**

## 4. 已就绪待命的 Wave 2C 三路分支（尚未合入）

| 工单 | 分支与 Worktree | HEAD SHA | 独立复审状态 |
|---|---|---|---|
| `214` | `wo/214-feature-settings-shell` (`..\gpui-harness-workbench.worktrees\wo__214-feature-settings-shell`) | `f9fb7479b40a3a5aa52350ee54a6721a44b9ed9e` | `R-214` R2 **`approve_with_notes`** |
| `215` | `wo/215-feature-settings-extra` (`..\gpui-harness-workbench.worktrees\wo__215-feature-settings-extra`) | `50695787f4619d0958068a3805baa837139578b8` | `R-215` R2 **`approve_with_notes`** |
| `216` | `wo/216-feature-platform` (`..\gpui-harness-workbench.worktrees\wo__216-feature-platform`) | `64fb7fbfe0cd6afb845b5520597b364ccf854612` | `R-216` R1 **`approve_with_notes`** |

> 共享高速验证槽 `..\gpui-harness-workbench.worktrees\_verify_slot` 已保留（配合 `$env:CARGO_BUILD_JOBS = "2"` 与 `$env:CARGO_TARGET_DIR = "D:/WorkSpace/Everything/gpui-harness-workbench/target"` 可 38–90s 完成任意 worktree 3 轮全测）。

## 5. 新会话接棒后的严格下一步顺序

1. **立刻发起 `F-Wave2B` Round 2 增量终审（GPT 6.3 Astra Ultra）**：
   - 优先复用原 `F-Wave2B` R1 审计会话 `thr-1a2ad3ed441-475`（`sb-cli thread send --thread-id thr-1a2ad3ed441-475` + `sb-cli thread watch --thread-id thr-1a2ad3ed441-475`；若跨机/会话已不可用则新派 `codex / office/cpa/gpt-6.3-astra / ultra`，**严禁传 `--watch-timeout-ms`**）。
   - 审阅区间：`b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb..d71d78c0ab3566e0193cf7551d98be8b7d07c678`，对照 `.workorders/F-Wave2B/AUDIT_REPORT_R1.md` 的 15 项 P1 + 8 项 P2 逐条核验，输出 `.workorders/F-Wave2B/AUDIT_REPORT_R2.md`。
   - 特别提醒审计官注意 `R-213b/c/d/e` 记录的非阻塞 P2 观察项（均不阻塞 `go`，但可由终审官确认是否需任何补齐）。
2. **拿到 `F-Wave2B` Round 2 `Verdict: go` 后**：
   - 若有残余 P1，按「拆最小互不冲突闭环单 → Neon high 修 → 主监督串行验证 → DeepSeek `R-*` → `--no-ff` 合入 → `F-Wave2B` 复审」闭环至 `go`。
   - 一旦 `F-Wave2B` 放行 `go`，立即把已通过 `R-*` 复审待命的 **Wave 2C 三路分支（`214` / `215` / `216`）** 按 `--no-ff` 合入 `feat/nsh-migration`（注意 `214`/`215`/`216` 均从 `209552c5` 切出，合入后需跑全量 `rustfmt` + `cargo check --bins --tests --locked` + 3 轮多线程 `cargo test` 并确认与 `213b` 契约无缝兼容）→ 落盘 `DELIVERY.json`/`BOARD.json` → 派发 **`F-Wave2C`（GPT 6.3 Astra Ultra）阶段终审**！
3. **`F-Wave2C` `go` 后进入 Stage 3 收官**：
   - `217`（全量行为测试 + 40+ 静态守护 + 60 tok/s 性能/内存压测 + 真窗冒烟）→ `218`（切换主二进制 `sb` 并清退 GPUI 与 `third_party/gpui-pre`）。

## 6. 不可突破铁律（必须原样继承）

- **主监督 `S` 零直改业务源码**（哪怕 1 行代码都不直改，仅规划/派工/只读核查/串行验证/合入/维护 `.workorders/`）。
- **模型路由**：
  - 施工 / 修 Bug：`agy / gemini-4-neon / high`
  - 单单复审 `R-*`：`pi / office/group/deepseek-flash / high`
  - 阶段终审 `F-*` & 疑难取舍：**仅允许 `codex / office/cpa/gpt-6.3-astra / ultra`**
- **串行编译限流**：严禁子代理跑 `cargo` / `rustc`；仅主监督 `S` 串行设置 `$env:CARGO_BUILD_JOBS = "2"` 编译测试。
- **Watch 铁律**：所有本地 `delegate start` / `thread watch` 一律使用 `--watch true`，**严禁添加 `--watch-timeout-ms`**；严禁打印 `SB_SESSION_TOKEN` / `WORKBENCH_SESSION_TOKEN`。
- **人工唯一结单**：AI 双审通过一律进 `human_check`，绝不擅自置 `done`。
