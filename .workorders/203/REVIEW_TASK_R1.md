# 独立代码审查任务书：`R-203`（Round 1）

- **审查对象工单**：`203` — Stage 1 大模块 #3：`nsh-base` `TextView` 精准补丁包（严格按 `.workorders/200/DECISION-MEMO.md` §2 & §5.1）
- **审查分支与精确 SHA**：`wo/203-nsh-textview-patches` @ `a2a080380ece4b6fc9eb89cab8afa5d7d8b724b5`
- **基准提交**：`e96e25fb10bb58456249210c78d93ae5516c30a9`（`wo/201-nsh-scaffold`）
- **Worktree 只读目录**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__203-nsh-textview-patches`
- **冻结 Diff 文件**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\203\REVIEW_DIFF.patch`
- **架构定案依据**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\200\DECISION-MEMO.md`（§2.1、§2.2、§2.3 与 §5.1）

## 审查纪律
1. 你是**独立只读审查员（`R-203`）**，严禁修改任何代码、提交或运行 `cargo` 编译命令。
2. 主监督已完成串行编译与单测验证：
   - `cargo check -p workbench-app-nsh --tests`：通过（exit 0，零 `nsh-base` 告警）
   - `cargo test --manifest-path third_party/nsh/nsh-base/Cargo.toml --no-default-features --features "editor,highlight,plot,rich-editor" --lib -- text_view`：**270 passed; 0 failed; 12 ignored**（含 10 项新增 `annotations` / `source_map` 专项单测）。
   - 已知 `rustfmt --check --edition 2024` 在新写文件存在格式差异（请记录为 P2 风格项或确认是否无需阻塞）。
3. 必须以代码行号与事实证据做对抗式核查，聚焦以下核心红线：
   - **白名单合规**：仅修改 `third_party/nsh/nsh-base/**` 与 `third_party/nsh/PATCHES_BASE.md`；确认未改无关文件、未破坏上游现有 `TextView` / `search` / `selection` API 兼容性；核查 `nsh-base/Cargo.toml` 末尾新增 `[workspace]` 是否对主仓库 `[patch."https://github.com/longbridge/nsh.git"]` 引入副作用。
   - **§2.1 持久化多色批注高亮（`annotations.rs` + `view.rs` + `search.rs`）**：
     - 核查 `TextViewAnnotations` / `RangeHighlight` / `HighlightSpan` 优先级（hover / active / z_index / id 叠层裁决）、同色多 ID 删除其一不丢失其余高亮；
     - 核查零重排块级分桶与脏块定向刷新（修改单个高亮只标脏受影响块，不触发全量 Markdown 重排或文本块重建）；
     - 核查点击/悬停命中测试（`HighlightHit`）是否与 `TextView` 原生文本选区拖拽（`selection_dragging`）冲突，以及 `Leaf` unmount 清理与跨实例隔离（防止内存泄漏/幽灵命中）。
   - **§2.2 双向 `SourceMap`（`source_map.rs` + `markdown/mod.rs` + `incremental.rs` + `latex.rs`）**：
     - 核查 Markdown 源码 UTF-8 字节偏移 ↔ 渲染纯文本 UTF-16 偏移双向映射的正确性：CJK、Emoji 代理对（surrogate pair）、CRLF/CR、转义字符、HTML 实体、链接、加粗/斜体标记（是否吞掉外层 `**`）、围栏代码块、表格、脚注重排、空块；
     - 核查增量流式解析（`Prefix::read_with_map` / `Incremental`）产出 `SourceMap` 是否与全量解析一致，以及 `need_map = false` 热路径是否零额外内存/计算开销。
   - **§2.3 精确几何与滚动定位（`view.rs` + `annotations.rs`）**：
     - 核查 `bounds_for_offset` / `bounds_for_range` / `reveal_range` / `reveal_precise` 的坐标系一致性（内容局部坐标 vs 页面坐标、表格横滚容器内单元格坐标修正）；
     - 核查是否能支撑后续 `210` 的 CodexHost 选区就地批注气泡定位与跳转。
   - **§5.1 表格横滚钩子（`extension.rs` + `view.rs`）**：
     - 核查 `table_scroll_hook`（或 `TextView` 表格横向滚动扩展点）是否为后续 `210` / `216` 表格横向滚轮与列宽保底提供干净、无副作用的接入点。
   - **安全性、Panic 风险与边界条件**：
     - 核查越界偏移、空文档、非 UTF-8 边界切片、UTF-16 半代理对、`RefCell` 重入（`borrow_mut()` 在回调中再次借用导致 runtime panic！）——这是 NSH/Rust UI 中最高危的 bug，请重点审计 `annotations.rs` 和 `view.rs` 所有 `RefCell` 借用跨回调边界的情况！

## 必答输出格式
请严格按以下结构输出最终裁决（所有问题附精确 `file:line` 证据）：
1. **Conclusion**：`approve` / `approve_with_notes` / `request_changes` 三选一（有任一 P0 或 P1 必须 `request_changes`）
2. **Checked Scope & SHA**：确认审查的精确 SHA 与核查文件清单
3. **P0 / P1 Findings**（阻塞项，如有则给出精确文件行号、触发路径与最小修复建议）
4. **P2 Notes**（非阻塞改进项，含 `rustfmt` 等）
5. **Parity Assessment against 200 Memo (§2.1 / §2.2 / §2.3 / §5.1)**
