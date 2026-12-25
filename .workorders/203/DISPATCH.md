开始前必须先阅读 `C:\Users\cyt4b\.agents\skills\workorder\references\worker-discipline.md` 并严格遵守全部执行者宪法！

# 工单 203 | Stage 1 大模块 #3：`nsh-base` `TextView` 精准补丁包（按 200 定案 §2 & §5.1 实施）

## 绝对红线（必读）
1. **严禁自行运行 `cargo build` / `cargo check` / `cargo test` / `cargo metadata`**！由主监督 S 统一串行以 `CARGO_BUILD_JOBS=2` 编译与运行测试并回传结果。
2. **严格遵守白名单**：仅允许修改 `third_party/nsh/nsh-base/**` 与新增 `third_party/nsh/PATCHES_BASE.md`。**绝对不要触碰 `third_party/nsh/nsh-platform-windows/**`、`third_party/nsh/README.md`、`crates/**`、`Cargo.toml`**（避免与并发的 202/204 冲突）。
3. **严格遵循架构定案**：请完整阅读 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\200\DECISION-MEMO.md` 第 2 章（§2.1–§2.3）及 §5.1 中与 `TextView` 表格包装入口相关的契约，逐项落地且遵循 `nsh-base` 的 `[lints.rust]`（`missing_docs = "warn"`, `unreachable_pub = "deny"`, `private_interfaces = "deny"`）。

## 具体实施项（严格对齐 `.workorders/200/DECISION-MEMO.md` §2 & §5.1）

### §2.1 多色持久化 `RangeHighlight` 与 Rust 专用 `TextViewAnnotations` 句柄
- **关键架构原则**：新增独立模块 `third_party/nsh/nsh-base/src/text_view/annotations.rs`（并在 `text_view/mod.rs` 公开导出），提供平行于 `#[methods] impl TextViewApi` 的**纯 Rust 专用句柄 `TextViewAnnotations`**（通过 `use_context` 注入每个消息独有实例或与 `TextView` 绑定，**绝不把闭包、`usize` 或 `TextGeometry` 暴露给 JS 派生宏，保证无句柄旧路径 100% 行为不变**）。
- 导出核心类型（均附完整 doc comment）：
  - `pub struct RangeHighlight { pub id: SharedString, pub range: TextViewRange, pub priority: u8, pub color: Hsla, pub hover: Option<Hsla>, pub active: Option<Hsla> }`
  - `pub struct HighlightHit { pub id: SharedString, pub ids: Vec<SharedString>, pub offset: u32, pub page_bounds: Bounds<Points> }`
  - `TextViewAnnotations` 方法：
    - `new() -> Self`（可 `Clone`，供消息宿主持有并 `provide_context` 给 `TextView`）
    - `set_highlights(&self, revision: u64, ranges: Vec<RangeHighlight>)`
    - `set_active(&self, id: Option<SharedString>)`
    - `on_hover(&self, f: impl Fn(Option<HighlightHit>) + 'static)`
    - `on_press(&self, f: impl Fn(HighlightHit) + 'static)`
    - `source_map(&self) -> Option<Rc<SourceMap>>`
    - `bounds_for_offset(&self, unit: u32, affinity: Affinity) -> Option<LeafAnchor>`
    - `async fn page_bounds_for_offset(&self, unit: u32, affinity: Affinity) -> Option<Bounds<Points>>`
    - `reveal_precise(&self, range: TextViewRange, request_id: u64)`（配合消息宿主注册滚动目标或复用 `TextViewApi::reveal_range`）
- **零重解析、零重排块分桶扫描算法**：
  - 从 `text_view/search.rs` 抽出共用块起点、`block_units`/`inline_units` 及裁剪函数（注意补上脚注索引）；
  - 批注严禁复用会丢重叠 ID 的 `Marker::new`！必须走独立按块分桶 + 区间求交 + 端点扫描算法，产出不交叠片段及**全部命中 ID 列表**（按 `active > hover > priority > stable id` 决定主色与默认命中 ID）；
  - 绝不把高亮列表作为 Markdown 解析 `Memo` 的依赖！在 `text_view/view.rs` 实际承载文字的段落、标题、列表、单元格、代码行登记叶区间，利用 `TextGeometry::range_rects` 生成不参与布局的背景着色层（位于块底色之上、字形与原生选区之下，禁用指针命中），由叶级信号驱动更新，确保纯 hover / active 切换时 **Markdown parse 次数 = 0 且正文重排 = 0**。
  - 在叶上挂载轻量化鼠标命中逻辑：先剔除未命中的高亮矩形，再 `hit_test`；仅同一 ID 按下且抬起且未拖选时触发一次 `on_press`，`on_hover` 仅在命中 ID 变化时触发、离开清空，且不抢占链接/任务框/图片原有点击优先级。

### §2.2 Markdown 源码 UTF-8 字节 ↔ 纯文本 UTF-16 偏移双向 `SourceMap`
- 新增 `third_party/nsh/nsh-base/src/text_view/source_map.rs`（导出 `MapKind`、`Piece`、`BlockMap`、`SourceMap`、`OffsetAffinity` / 复用 `nsh_core::text::Affinity`）：
  - `enum MapKind { Literal, Decoded, Hidden, Synthetic, Object }`
  - `struct Piece { pub src: Range<usize>, pub plain: Range<u32>, pub kind: MapKind }`
  - `struct BlockMap { pub source_base: usize, pub plain_base: u32, pub pieces: Rc<[Piece]> }`
  - `struct SourceMap` 实现：
    - `revision(&self) -> u64`
    - `plain_at(&self, byte: usize, side: Affinity) -> Option<u32>`
    - `source_at(&self, unit: u32, side: Affinity) -> Option<usize>`
    - `plain_ranges(&self, src: Range<usize>) -> Vec<TextViewRange>`
    - `source_ranges(&self, plain: TextViewRange) -> Vec<Range<usize>>`
- **精确投影契约**：
  - 在 `text_view/markdown/` 规范化前记录 CRLF→LF、CR→LF 稀疏差值；`offsets::restore` 后利用 mdast 起止 byte 与段基址旁路生成 `Piece`（涵盖实体/转义、软断行、代码围栏与缩进、表格分隔符、链接标签/URL、图片 alt、脚注编号与尾部脚注正文），**禁止靠全文 `str::find` 猜偏移或比例换算**；
  - 精确对齐 `Document::plain_text`（`text_view/document.rs`）的写出与 UTF-16 计数规则（含脚注索引，源序与展示序分别建有序表）；
  - 边界规整：起点 Downstream、终点 Upstream，隐藏标记向区间内部收拢，实体/CRLF/代理对按完整来源外扩，纯隐藏/纯合成区间返回空/`None`，越界或非法 UTF-8 字节边界安全拒绝；
  - 在 `text_view/markdown/incremental.rs` 的共享前缀、尾部重读、`Edit::apply` 与全量出口同步维护局部 `BlockMap`（注意 `Parsed` 内容相等但源位置/规范化差值变化时仍须更新源位置！）。

### §2.3 `bounds_for_offset` 几何登记与两步精确 `reveal_precise`
- 在 `text_view/view.rs` 登记已挂载叶的 `Leaf { plain: TextViewRange, element: ElementRef, geometry: TextGeometry, inset: Edges<Points>, layout_revision: u64 }`（经 `Text::on_text_layout` 捕获 `TextGeometry`，仅在 engine 线程克隆，cleanup 时按实例移除防内存泄漏）。
- 实现 `bounds_for_offset`（利用 `TextGeometry::caret_rect(TextPosition::new(local, affinity))` 返回 `LeafAnchor { element, local, revision }`，绝不用平均字宽估算）与 `async page_bounds_for_offset`（通过 `ElementRef::measure().await` 合并 `Measurement.page` 与局部 content inset）。
- 保持既有 `TextViewApi::reveal_range` 公开签名不变，内部可优先委托精确滚动路径（存在 `LeafAnchor` 时按首行/选区中心定位并支持横滚单元格，无精确几何时退回既有块级 reveal）。

### §5.1 表格横向视口 Rust 包装钩子（为 210 & 216 预留零冲突扩展点）
- 按定案 §5.1，在 `text_view/view.rs` 的两处 `TableScroll` 构建处提供 Rust 专用可注册包装钩子（例如 `TableScrollContext { block_key, content_width, scroll_ref }` 或 `TextViewAnnotations` / `TextView` 侧的可选 `Scroll` 包装回调，默认恒等透传零开销），让后续 `210` 与 `216` 无需回头改 `nsh-base` 即可接入自定义横向滚轮策略与滚动条样式！

### 全面单元测试（放于 `third_party/nsh/nsh-base/src/text_view/`）
- **高亮分桶与零重排单测**：1000 块 / 100 条批注、重叠多 ID 返回完整 `ids`、优先级 `active > hover > draft > committed`、删一留一、空数组清除、同色异 ID、仅切 hover/active 时 `parse_count == 0`。
- **`SourceMap` 双向投影单测**：`A😀中` UTF-8 `[0,1,5,8]` ↔ UTF-16 `[0,1,3,4]`、`**中**` 映射 `2..5` ↔ `0..1`、CRLF/CR、转义与 HTML 实体、重复词、链接、围栏代码块、空块、表格、脚注（重排源序/展示序）、增量 append 与整读最终一致性。
- **几何与定位单测**：块起点/脚注 `block_at` 定位、越界/非法字节边界拒绝、`Leaf` 卸载清理无残留。
- 创建 `third_party/nsh/PATCHES_BASE.md` 记录全部修改与测试清单。

## 验收标准
1. 严格遵守白名单（仅 `third_party/nsh/nsh-base/**` 与 `third_party/nsh/PATCHES_BASE.md`），不破坏 `nsh-base` 任何既有公开 API、JS 宏或上游 `tests/base`。
2. 零 `missing_docs`、`unreachable_pub`、`private_interfaces` 违例（`nsh-base` 启用了 `unreachable_pub = "deny"` 和 `private_interfaces = "deny"`，请仔细核查所有可见性！）。
3. 在 worktree (`wo/203-nsh-textview-patches`) 提交干净 commit（**严禁运行 cargo**），回报 `HEAD SHA`、改动文件清单与新增单测列表。
