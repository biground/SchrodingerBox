# 200 | SchrodingerBox 迁移至 Native Shell 的六项架构定案

**适用基线**　工作区 `feat/nsh-migration` @ `45f594ac96f737bbb965667ce470257e9b14620e`。只读快照 `.workorders/nsh-upstream-ref` @ `ab16019f626539bd27e533b70adfb9a36e132335`，工作区版本见该快照 `Cargo.toml:23`，0.11.0。行号以这两个工作目录的实际文件为准。快照未提供可本地核验的同名 tag。业务目标和拆单以 `.workorders/NSH_MIGRATION_ROADMAP.md` 为准。

**判定口径**　本文是设计审批。没有修改业务或上游代码，没有运行编译、检查、测试或 GUI 复现。下文“现有”可在源码定位，“新增”是给后续工单的 Rust 契约草案，私有字段和生命周期可按编译器调整。可观测风险不等于已复现故障。所有数值验收均为后续门槛，还原度为对相应交互的工程估计，未测得全局得分。整体目标仍为 95%–97%，不以各项主观百分比平均放行。丢事件、误提交、错锚、误执行菜单或破坏撤销历史均直接阻断交付。主监督 S 负责后续串行验证。

文中 `A/` = `crates/app/src/`，`K/` = `crates/core/src/`。`C/`、`B/`、`W/`、`L/`、`M/` 分别是快照 `crates/nsh-{core,base,platform-windows,platform-linux,platform-macos}/src/`，`T/` = `B/text_view/`。补丁只投到 201 接入的 `third_party/nsh/<同名 crate>/src/`，应用新增文件相对 `crates/app-nsh/src/`。上游参考、旧应用和 workbench-core 留作只读基线。

| 议题 | 批准方向 | 责任与冻结点 |
|---|---|---|
| 1 | 保留已有输入命令、DWM 和同步首帧机制，修材质失效与菜单时序，闪烁及 CJK 按复现分流 | 202 平台，204 接窗与托盘 |
| 2 | 在 TextView 文档投影、分块装饰和实际文本几何三处增量扩展 | 203 冻结接口，207 与 210 接入 |
| 3 | 原生多行 Input 加光标锚定的只读预览，保留原子采纳 | 202 验证撤销，208 接交互 |
| 4 | Linux 批准主题半透明材质，保留不透明模式 | 204 留主题入口，216 实现 |
| 5 | 表格、灯箱分别制定滚轮消费规则，同窗拖拽加阈值修正，按需动画 | 205 冻结输入契约，206、208、210、216 分域 |
| 6 | 单消费者、有序限量排空、同一运行时双窗、按域订阅 | 205 先落共享文件与所有插槽，206–216 只写各自目录 |

## 1　Windows 五项处置 | 202

### 1.1　原子插入与一次撤销 · 原生 1:1，先补回归用例

**实证**　`C/element/element_ref.rs:574–594` 已有 `ElementRef::set_selection(start: u32, end: u32)`、`insert_text(&self, text: impl Into<String>)`、`commit_composition()`。`C/ops.rs:3413` 已有 `Command::InsertText(String)`，`W/mount.rs:877–879` 派发到 `W/text_input.rs:2447–2466 insert_text(view: &NshView, text: &str)`。`W/text_input.rs:395–418,1876–1893`、`W/richedit.rs:1–10,643–709` 使用无子 HWND 的 `ITextServices2`、`TM_MULTILEVELUNDO`。此路径的单行和多行都走 RichEdit，不能按普通 Win32 EDIT 的单级撤销能力设计。

**执行**　208 持有已挂载输入的 `ElementRef`，在选区仍匹配时只发一次 `insert_text(完整候选后缀)`。现有函数拒绝只读和组合态，经 `pasted` 归一化换行，空串且无选区直接返回，先 `EM_STOPGROUPTYPING`，LF 转 CR，`replace_selection` 按 `InputState::fit` 计算替换选区后的余量，发一次以 NUL 结尾的 UTF-16 `EM_REPLACESEL(wParam=1)`，随后 `process` 和 `view.changed`（`W/text_input.rs:608–621,3535–3556,3688–3698`）。预览须预先排除 NUL 和无法完整插入的候选。等 `on_change` 回流，等值受控回写会短路，异值 `set_value` 会走 `set_text` 并改选区（4075–4106）。禁止用整值覆盖、逐字模拟键入、剪贴板或手动双栈。无需新 Input 命令，也无需 TOM `BeginEditCollection/EndEditCollection`。仅当“后续键入与采纳合并”真实失败，才在 2461 后、`process` 前加第二个 `input.send(EM_STOPGROUPTYPING, 0, 0)` 隔离后组。没有标准 EDIT 回退分支可补。

**验收**　沿用 `W/text_input.rs:10638–10656,11214–11374` 的独立进程方式，新增走真实 `Command::InsertText` 的用例。输入 A，采纳 `中😀\n文`，键入 B，连续撤销应依次得到 A+候选、A、初始值，重做反序。单独采纳后一次 Ctrl+Z 回到 A。另测中段替换选区保留两侧、单行换行、零余量、代理对、只读与 IME。有效插入只发一次正文变更，无效操作不污染历史。记录 UTF-16 选区及 change count，不把已有 raw insert 测试当作命令链已通过。

### 1.2　最大化双按钮 · 已有根因防护，精准补动态失效

**实证**　`A/window/mod.rs:277–310,393–414,598–657` 区分自绘主窗、原生标题栏和副窗。`W/shell.rs:160–198,219–257` 中 `transparent` 自动使 `frameless()` 为真，基本样式 `WS_POPUP | WS_SYSMENU`，可缩放加 `WS_THICKFRAME`。只有非透明、带阴影的特定无框窗才补 `WS_CAPTION`。`W/window.rs:1758–1775` 委托 `W/chrome.rs:1061–1116` 计算客户区和最大化边框，命中与绘制见 1187–1198、2192–2195、2268–2282。`W/shell.rs:935–951` 已记录真实重影机制，隐藏系统标题栏叠系统 backdrop 时 DWM 在最大化非客户区又画一组，和应用按钮位置略错开。它与真正透明窗是两条路径。

**执行**　204 创建时固定透明属性（`W/shell.rs:718–723` 运行时修改会被忽略）。主窗自绘时只选 `TitleBarControls::App`，标题栏设 Hidden，背景用 `window_drag(true)`，按钮分别用 `window_control(WindowControl::{Minimize, Maximize, Close})` 对应的单个变体，保留 HTMAXBUTTON 与 Snap 命中，不再重复绑定点击执行（`C/element/builder.rs:2811–2831`、`W/input.rs:1417`、`W/chrome.rs:971–991,1819–1823`）。原生模式和 Settings 不叠绘自制按钮。保留系统菜单、Snap、缩放、自动隐藏任务栏和原有 NC 消息。已有 `set_material` 对 bare 或 zoomed 设非客户渲染禁用、直角，`DwmExtendFrameIntoClientArea` 实参为四边 0，非透明有影无框非最大化才是 1（967–1010）。宿主与应用窗 `WM_SIZE` 均调用 `zoom_changed`（`W/window.rs:1828`、`W/app_window.rs:1527`）。

202 唯一明确的失效缺口在 `W/shell.rs:773–780,957–963`。保持 `fn material_changed(before: Option<&Attrs>, after: &Attrs) -> bool`，在原比较中加 `|| bare_when_zoomed(b) != bare_when_zoomed(after)`。同一可用 Mica/Acrylic 下仅切换标题栏样式、窗口已最大化时也要重算。`zoomed_material: Cell<bool>` 继续由 `set_material` 更新。对纯透明静态窗，当前代码已禁用 NC，不能声称仍有必现双绘。若仍重影，先抓 HWND 实际样式、controls、zoomed、DWM 返回值和应用按钮实例数，禁止全局清除 `WS_SYSMENU` 或吞掉全部 `WM_NCPAINT`。

**验收**　扩展 `W/shell.rs:1392–1402,1486–1511,1717`，覆盖隐藏↔系统标题栏且系统材质未变、纯透明、非透明有影、无材质。Win10/11、100/125/150% DPI，主副窗分别最大化、还原、跨屏、双击标题栏和贴靠。每个允许的控制动作仅一处可命中、截图仅一组图标，禁用按钮不出现，Alt+Space、边缘缩放及任务栏可用。

### 1.3　透明窗还原闪烁 · 保留同步路径，按提交顺序取证后才改

**实证**　`W/window_state.rs:434–448` 调用 `SW_RESTORE`。宿主 `W/window.rs:966–978,1022–1026,1793–1837` 跳过最小化尺寸同步，透明时跳过 GDI 填充，吃掉擦背景，最小化释放资源，恢复在可画的 `WM_SIZE` 内同步 `paint`。可见主窗及 Settings 都走应用窗 `W/app_window.rs:890–909,974–999,1176–1190,1487–1555` 另有 prepared size 快路。`W/surface.rs:1525–1547,1654–1684` 处理全损伤、重入与延迟释放，`W/compose.rs:493–514` 解绑内容并提交。`W/backdrop.rs:1–12,200–232` 是宿主模糊画刷与下层视觉树，不能用它代替交换链。

**风险与修法**　已有主副窗同步恢复测试（`W/surface.rs:4118–4203`、`W/app_window.rs:3473–3587`）。源码仍可见一个时序窗口，`W/gfx.rs:607–611` 新链在首帧之前调用 `W/compose.rs:360–377 set_base`，它已 `SetContent + Commit`，`W/render.rs:2325–2374,2460–2508,2847–2876,2995–3046` 之后才进行 ready 判断、图层与底图 Present、backdrop 放置。这能解释潜在空帧，未证明 DWM 实际采样到它。

1. 先按窗口和新链序号记录 `release → create → ready → layer present → base present → binding commit → backdrop placement`、失败类型及 QPC 时间，主副窗透明分支对照首个异步 `WM_PAINT`。正常恢复不增加一次异步等待。
2. 若复现“新空链先可见”，只在透明主副窗重建路径给 `W/gfx.rs::SwapChain` 加 `pending_base: bool` 和 `fn attach_presented_base(&mut self, base: &Composition) -> windows::core::Result<()>`，新建时推迟该分支的 `set_base`。`render.rs` 两处底图首次成功 Present 后、释放链借用前调用原 `set_base`，成功才清标志。其他创建者含 `popup_frame:3268` 保持原行为。防止新链等待首次绑定才 ready 的循环，须验证首帧延迟对象可前进。失败走既有 Retry、设备丢失及全损伤逻辑，待绑定链不可按干净帧跳过。若证据指向应用窗 prepared 快路，只在已呈现、链有效、尺寸与 DPI 一致时允许跳过。无复现保留原行为。
3. 不常驻隐藏交换链，不强制不透明清屏，不增加轮询、Sleep 或全局 DWM 同步。若仅桌面动画露底且顺序正确，保留诊断并交 S 实机判定，不把无黑帧写成已证实。

**验收**　主、副窗各 100 次最小化↔还原，含还原至最大化、托盘隐藏再显示、跨 DPI、前景混合透明区域和首帧故障注入。正常路径在泵下一条 `WM_PAINT` 前已成功 Present，桌面逐帧采样固定不透明标记区无整帧黑、白、空或旧尺寸拉伸，透明哨点仍透底。重试有界，设备丢失能重建，隐藏后底图与叠层资源释放计数符合 `W/surface.rs:4216`、`W/compose.rs:932` 的既有约束。

### 1.4　托盘动态菜单 · 修过期消息及失配选择，保留现有所有权

**实证**　`A/window/tray.rs:135–186,439,543` 只有打开、切换后台模式、彻底退出三项和动态提示。`W/tray.rs:122–169,304–370` 用 `Weak<POINT>`、`Arc::downgrade`、`ptr_eq` 和 `tray_menu_active` 保护 opening，回调重新取最新菜单。同一所有者刷新不应取消这次打开。`W/chrome.rs:782–815,875–886,919–940` 已支持待开替换、同形更新、异形关闭。`show_popup:3055–3148` 在 UI 线程创建、跟踪、取回 entries、释放 loads、销毁 HMENU 后派发，无证据表明必有悬空句柄。

**与 204 的接口对齐**　`.workorders/204/DISPATCH.md:47` 的菜单例举和“保留全部 ID”存在冲突。本单按迁移保真裁决，沿用 `A/window/tray.rs:21–27,135–182` 的业务命令 1001 打开工作台、1002 切换后台模式、1003 彻底退出。不能把 1002 悄悄改成设置。`C/element/desktop.rs:1938–1955,1991–2039` 用 `set_tray(tray().menu(...).on_click(...).on_menu_open(...))`，该调用由应用根负责。菜单闭包映射业务命令，框架自行分配、轮换 handler id。opening 内同步读取已缓存状态重新 set_tray，异步任务不会被等待。Windows `W/tray.rs:324–331` 的 NIN_SELECT 是主激活，不等价于旧双击。为保证双击才恢复，202 在私有 vendor Windows 入口增加默认关闭的应用选项 `tray_double_click: bool`，仅本壳启用，`message` 在启用时将 primary 判定改为 `WM_LBUTTONDBLCLK || NIN_KEYSELECT`，忽略 NIN_SELECT 单击，保留 WM_CONTEXTMENU。选项由宿主初始化传到托盘 Item，不改跨平台 Tray 结构。测试单击 0、双击恢复 1、键盘激活 1、右键只开菜单，Explorer 重启后仍可用。

**实际缺口与改法**

- `chrome.rs:592–625` 图标完成与超时均投递无身份的 `WM_NSH_MENU`，先到者取走 A，晚到的 A 通知可提前取走 B。给现有 Chrome 状态加 `popup_epoch: Cell<usize>`，UI 线程每次排队、取消或替换递增，预留 0。改为 `post_popup(hwnd: HWND, epoch: usize)` 经 WPARAM 传递，`show_popup(surface: &Rc<Surface>, hwnd: HWND, epoch: usize)` 在 take 之前校验当前代及接收消息的 owner，过期直接返回。`window.rs:1744–1749` 会把宿主转交给焦点窗展示，不能拿展示 HWND 与投递 HWND 强行判等。更新 `W/window.rs:1746`、`W/app_window.rs:1612` 两入口。令牌应在同一 UI 线程跨 Surface 唯一，或同时校验所有者生命周期，防 HWND 重用。重新排队先撤旧 loads，图标源变化重走加载并保留原屏幕锚点。相同图标只替换 items，避免频繁刷新导致永远等不到打开。
- `tray.rs:124–161` 换 owner 前取旧 Weak<Surface>，退出 ITEM 借用后对旧 owner 调 `tray_removed`，清旧 pending、结束旧跟踪。`None`、空菜单、销毁同理。保留现有 opening 指针保护，禁止每次 `SetTray` 都重置 opening。204 只让应用根拥有托盘，主窗和 Settings 发送意图。
- `chrome.rs:824–857` 先写新 id 再读改 Win32，失败仍可能让旧标签触发新动作。改为每项 Get/Set 都成功才更新对应 entry，失败、异形或移除时清掉可派发 entries、释放 RefMut 后 `EndMenu`，跟踪返回只在同代有效时选择。`menu_shape` 当前忽略分隔符和子菜单标题，若这些或已显示图标改变，按结构改变关闭，下次用新菜单重开。禁止异步持有裸 HMENU 或在回调里提前 DestroyMenu。

**验收**　扩展 `chrome.rs:3687,4564,4612`。确定性调度 A ready → B 入队 → A timeout，B 不得提前显示。覆盖 opening 中连点、同一打开内 SetTray、同形换 ID、Get/Set 失败、改结构、移除再创建、跨窗口换 owner、负坐标高 DPI。每次最多一个菜单和一次最新动作，失效动作 0 次，创建与销毁计数相等。

### 1.5　多行中文浮层淡出 · 固定排版并仅动画父层透明度，批准取消退出缩放

**实证**　`W/popup.rs:447,500–512,538–587,819–838,867–873` 的越窗浮层逐次跟随，包围盒取原图与变换并集再向外取整，超出余量、尺寸过大或 DPI 变化才重放 HWND，绘制另算 inset。`W/animation.rs:88–155` 将 opacity 等变化与纯位移分开，变化会通知 `W/text_input.rs:4113–4125 animated`，只有动画文字颜色改变才重设格式。`W/render.rs:1469–1502` 有整组 alpha 与单色快路。`W/text_input.rs:534–542,1097–1104,3258,3322–3428` 另管原生编辑器迁移和 IME。以上不能推出中文会每帧重新断行，也不能将系统候选窗当成 NSH Popup。

**执行**　204 的应用浮层退出时保存最后已提交的内容、可用宽度、锚矩形、行高与 DPI，复用挂载树，禁用点击，停止尺寸、scale、位移和文字颜色动画，仅在外层 `bind_opacity` 到 0，完成时按当前实例卸载。重开取消旧完成回调。组合中不因退场强制提交、迁移编辑器、隐藏系统 IME 或截屏复制输入。宿主移动或换 DPI 重新算一遍锚点。仅当记录到纯 alpha 时 HWND 仍来回移动，202 才在 `popup.rs::follow` 将“仅因过大而缩框”延至淡出结束，新增私有 `fn should_reframe(rescaled: bool, contains: bool, oversized: bool, fading_out: bool) -> bool`，条件为 `rescaled || !contains || (oversized && !fading_out)`。退出标记必须来自可判定的动画生命周期，无法判断则只做应用层方案。不可冻结真实内容增长和宿主移动。若几何稳定而字形变，比较同一行的字形位置和渲染层，禁止猜测性修改 CJK 字体 fallback。

**验收**　2/5/10 行中英混排、emoji、候选开合、125/150/175% DPI 各重复 30 次，记录每帧布局宽高、行数、基线、HWND rect、inset 与 alpha。宿主静止时排版和 rect 不变，基线漂移 ≤1 物理像素，alpha 单调，退出后无命中和残留帧，组合串不丢不重。批准舍弃退出时的缩放和漂移，预计交互保真 97%，系统 IME 动画由 OS 管理。

## 2　TextView 批注 | 203 框架，207 消息宿主，210 交互，211 磁盘复查

### 2.1　多色持久 RangeHighlight · 精准扩展，复用真实排版

**实证**　`A/thread/annotations.rs:1669–1797` 按 item 收集已提交、草稿、聚焦、搜索四类范围，遍历 `all_spans`，跳过流式消息，比较签名。`T/view.rs:65–78,498–548,553–576,615–621` 将 `Incremental::parse` 和 `shown_document` 分开，搜索绑定给定文档，文本变化后原搜索范围会失效。`T/search.rs:76–105,226–255,267–297,327–398` 只克隆触及的 SharedBlock，重叠先到先占，部分节点仅计长度。`T/view.rs:2711–2752` 现有 Highlight 有颜色，SearchMatch 有索引，均不具备持久业务 ID 和多重命中。不能用伪造搜索替代批注。

**新增 Rust 接口**　`T/mod.rs:26–45` 导出，`T/view.rs` 绑定。优先平行于 `#[methods] impl TextViewApi` 的 Rust 专用 handle，用 `use_context` 注入每个消息独有的 `TextViewAnnotations`，由 view 挂载和 cleanup 注册，避免把闭包、usize 和 TextGeometry 暴露给 JS 派生宏。无 handle 的旧路径保持原样。

~~~rust
struct RangeHighlight {
    id: SharedString, range: TextViewRange, priority: u8,
    color: Hsla, hover: Option<Hsla>, active: Option<Hsla>,
}
struct HighlightHit {
    id: SharedString, ids: Vec<SharedString>, offset: u32,
    page_bounds: Bounds<Points>,
}
impl TextViewAnnotations {
    fn set_highlights(&self, revision: u64, ranges: Vec<RangeHighlight>)
    fn set_active(&self, id: Option<SharedString>)
    fn on_hover(&self, f: impl Fn(Option<HighlightHit>) + 'static)
    fn on_press(&self, f: impl Fn(HighlightHit) + 'static)
}
~~~

1. 以 `(thread, item, source_revision)` 为作用域，应用保留业务 ID 与原始区间。多个 span 可共用同一 ID。列表回收只清图元和引用，重挂由草稿、已提交记录和当前焦点重新投影。签名纳入 ID、颜色、优先级、主题和映射版本，空数组清除。绝不把派生高亮写回 Markdown。
2. `T/search.rs` 抽出共用块起点、`block_units/inline_units` 及裁剪函数。批注单走按块分桶，二分定位首块，区间与块求交，再对端点扫描，输出不交叠片段和**全部**命中 ID。焦点 > hover > 草稿 > 已提交，同级按稳定 ID 决定默认命中，搜索沿用原管理和可见标识，系统选区保持最上。不要调用会丢重叠者的 `Marker::new` 来归并批注。主题变更只更新画刷。
3. 在 `T/view.rs:1041–1084,1826–1858,2036–2122,2214–2284,2681–2693` 给实际承载文字的段落、标题、列表、单元格、代码行登记叶区间。先用 `TextGeometry::range_rects` 生成不参与布局的着色层，位于块底色之上、字形与原生选区之下，禁用其命中。用逐叶的几何与样式信号更新前后脏桶，保留 `Row::eq`（3742）和 `SharedBlock` 身份。背景不透明的代码区在其内部绘制。不能把所有高亮作为解析 Memo 的依赖。没有几何的媒体、公式和自定义节点只作整体框选或拒绝部分选择。
4. 叶上使用 `C/element/builder.rs:2196–2258` 鼠标事件，先排除非目标矩形，再 `hit_test` 查命中。仅同一 ID 按下抬起、未拖选时回调一次，悬停仅在 ID 变化时发，离开清空。正常链接、任务框、图片操作优先，重叠 ID 由批注侧栏逐项访问。采用应用状态持久化和块级着色，不再增加一棵带装饰的 Markdown AST。

**验收**　1000 块含 100 条批注，反复 hover、切换焦点、主题与搜索。记录 parse 次数、排版次数、更新的叶 ID。纯 hover 和焦点变更新增 Markdown parse 与正文重排均为 0，脏集限旧新命中叶，文本复制及区间不变。断行、跨块、同色异 ID、交叠、删一留一、回收重挂和跨会话隔离逐一断言。无精确字形的原子对象批准按整体命中，预计该类交互 95%，禁止用邻近正文冒充。

### 2.2　源码字节与 UTF-16 · 双向投影，保留磁盘锚点

**实证**　`K/model/annotations.rs:38–91` 规定 `source_start/source_end` 是原始 Markdown 的 UTF-8 字节，另有 quote、note、extra_ranges。`A/thread/annotations.rs:196–290,648,1037–1069` 对用户消息应用 `UserMessageMarkdown`，其他消息用 `AnchorLinkifiedMarkdown`。`T/markdown/offsets.rs:14–55,66–100` 只消掉解析器插入的 CJK、URL 等标记，`T/markdown/mod.rs:75–113,124–130,240–243,709,880,1107–1123` 还涉及换行归一化、流式修补、容器切分、定义与节点转换。`T/selection.rs:59–86,259–355` 的定位和格式化面向复制，含相似文字匹配，不可作为落库坐标。

**契约**　统一半开区间。R = 原文 UTF-8，D = 传入 TextView 的显示 Markdown UTF-8，N = 规范化解析输入，P = `Document::plain_text` 的 UTF-16，V = 平台实际复制串 UTF-16，G = 单个 Text 的本地 UTF-16。应用负责 R↔D，203 负责 D↔N↔P 与 P↔V/G。绝不能把 V 或 G 直接存进 R。

~~~rust
enum MapKind { Literal, Decoded, Hidden, Synthetic, Object }
struct Piece { src: Range<usize>, plain: Range<u32>, kind: MapKind }
struct BlockMap { source_base: usize, plain_base: u32, pieces: Rc<[Piece]> }
struct SourceMap { revision: u64, blocks: Vec<BlockMap> /* 双索引见下 */ }
impl SourceMap {
    fn plain_at(&self, byte: usize, side: Affinity) -> Option<u32>
    fn source_at(&self, unit: u32, side: Affinity) -> Option<usize>
    fn plain_ranges(&self, src: Range<usize>) -> Vec<TextViewRange>
    fn source_ranges(&self, plain: TextViewRange) -> Vec<Range<usize>>
}
~~~

- 在规范化前记录 CRLF→LF、CR→LF 的稀疏差值。`offsets::restore` 后使用 mdast 的起止 byte 和每段绝对基址，在 `Converter` 输出节点时旁路生成 piece，保留实体/转义、软断行、代码缩进与围栏、表格分隔符、链接标签和 URL 的来源。不要靠对最终字符串做全文 find。流式自动补全字符和追加的定义副本无可写来源。无法精确反推的插件要提供来源或标成 Object。纯 HTML 和外给 Document 没有 Markdown 来源时返回 None。
- 由 `T/document.rs:43–52,217–265,403–427` 的同一次写出逻辑计数。非空前文后顶层和引用按规则插双 LF，列表按单 LF、表格按 TAB 和 LF、代码去尾 LF，计入图片 alt、脚注编号及尾部脚注正文。`T/search.rs:111–212` 仅查主 blocks，须补脚注索引。脚注重排使源序和展示序可能不同，分别建立有序检索表。普通片段用 `char_indices + len_utf16` 保存非 ASCII 边界或稀疏检查点，禁止把比例乘回字节。UTF-16 总长溢出、非法字节和过期 revision 均拒绝落锚。
- 起点 Downstream、终点 Upstream，隐藏标记就近向区间内部取可见边界，换行或实体内部按整个来源扩张，代理对内部外扩到完整字符，视觉选取对齐字素簇。纯隐藏或纯合成区间无锚。一个逻辑连续片段可包含内部 Markdown 标记，但两端不吞外层语法。源序不连续或跨消息时保留多段，首段写 primary，其余写 extra_ranges。quote 仍取用户可见选择。只对可逆边界要求恒等，对折叠映射要求再次投影后可见内容不变。
- `T/markdown/incremental.rs:125–166,241–251,429–512,1401–1415,1710,1852,2050` 在共享前缀、尾部重读、Edit.apply 和整读出口一并携带局部映射。块内容可复用，源位置和规范化差值单独更新，不能因 Parsed 相等就沿用旧位置，例如粗体换写。表格补齐、延迟定义、脚注、插件和 repair 回退跟随已有解析器失效策略。只在有批注需求时建索引，不为每个 token 重扫稳定前缀。流式消息可展示，完成前禁止新建批注。
- `C/element/events.rs:147–193` 的 `start` 指向复制串，`anchor/focus` 是列表 key 与行内复制偏移。外层 selectable 接管跨条目选区，`T/view.rs:307–312,637–651` 内层事件没有转发这两个端点。207 在外层接原事件，维护当次列表 key→item 及 V↔P 的可复制叶、项目符号、间隔和非正文排除表，对齐 `C/selection.rs:712–752,962,1870`。反选按文档顺序规整，折叠和虚拟化缺失先补齐。无端点时只接受可验证的唯一匹配，有重复歧义拒绝保存。

**过期复查**　210 与 211 复用 `A/thread/annotations.rs:39–69,74–190` 的状态与 `workbench-diff-v1|` 编码。`DiffAnchor::current` 读同 root、path、GitGroup、old/new 侧、行号及当前 base 和原行，整值比对。`A/layout/navigation.rs:647,686–751` 的后台复查要带 thread、ID 和原快照，过期结果丢弃，失配锁存 stale 并保存草稿，只有显式重新绑定或删除可解除。208 在草稿发送、队列实发前，即使检查器关闭，也按 `A/layout/compose.rs:345–362,2365–2421` 再调等价 `blocked_diff_target + has_stale_annotations`，磁盘复查放后台，完成后校验草稿版本，失败保留完整载荷。损坏、无法读、错 owner、换 base 或行变均拒发。普通消息缺页走 NeedPage/Loading，不擅自标 stale。文件预览按原有 Markdown 与生成围栏规则校验，禁止画帧跑 Git 或用模糊搜索自动重绑。

**验收**　`A😀中` 的 R 边界 `[0,1,5,8]` ↔ P `[0,1,3,4]`。`**中**` 的可见字映射 D `2..5` ↔ P `0..1`。另测 CRLF、组合符、ZWJ、转义、实体、重复词、链接、围栏、空块、表格、脚注、反选和多条消息。逐段 append、正文替换与整读的最终 P 及每个有效锚一致。复用 `A/thread/annotations.rs:2577,2611,3186,3270` 与 `A/layout/compose.rs:5809–5882` 的失败场景，外部编辑、编辑备注、切会话和队列重试均不得越过 stale。

### 2.3　准确定位与两步跳回 · 扩展已有 reveal_range

**实证**　`T/view.rs:320–398` 已有 `TextViewApi::reveal_range(&self, range: TextViewRange)`，下一帧找搜索命中所在 Text 或起始块，再居中元素。段落非常长时整块居中不保证目标行可见。`C/element/builder.rs:3298–3316` 已有 Rust `Text::on_text_layout`，`C/text.rs:2000–2027,4175–4189,4301–4323` 有可克隆的 `TextGeometry`、`hit_test/caret_rect/range_rects`。`B/rich_editor/view/render.rs:2153–2154,3507–3514` 有保存几何的先例。无需重写平台文本引擎。

**新增**　每个已挂载叶保存 `Leaf { plain: TextViewRange, local_map, element: ElementRef, geometry: TextGeometry, inset, layout_revision }`。只在 engine 线程克隆几何，cleanup 按实例移除。`TextViewAnnotations::bounds_for_offset(&self, unit: u32, affinity: Affinity) -> Option<LeafAnchor>`，其中 `LeafAnchor { element: ElementRef, local: Bounds<Points>, revision: u64 }`，另给 `async fn page_bounds_for_offset(&self, unit: u32, affinity: Affinity) -> Option<Bounds<Points>>`。在叶内调用 `caret_rect(TextPosition::new(local, affinity))`，需要选区时用多行 rect，禁止平均字宽估算。`ElementRef::measure().await` 返回 `Measurement.page`，已计滚动和缩放位置、未计 transform（`C/element/element_ref.rs:782–795`、`C/core/measure.rs:43–51`）。加局部 content inset 与按缩放换算的局部矩形，不重复减滚动，不混用物理像素。变换过渡后重测。仅当 revision、挂载和当前窗口仍然一致才显示。

- 选区按 `A/thread/annotations.rs:1822–1909` 等 dragging=false、非空、全部已完成，取最后有效片段 end/Upstream，再尝试 start/Downstream，最后用事件 page_bounds 暂定位。气泡按工作区翻边、夹紧，滚动或换行后重新测量，失效隐藏。
- 保持原公开签名。内部优先调用新增 `reveal_precise(range, request_id)`，挂载时由消息宿主提供滚动目标。先依 `A/thread/annotations.rs:1799–1819` 做 R→D→P，缺页先加载，展开折叠，虚拟列表 `scroll_to_index` 使其挂载。下一次几何到达后按首行或可容纳的选区并集定位。先横滚单元格，再以可见正文区（扣顶栏与输入坞）中心计算 `Δy = target_center - viewport_center`，普通 ScrollView 用 `scroll_to`，List 用 `scroll_to_offset` 或 `scroll_to_index` 的 view_offset（`C/element/element_ref.rs:618–675`，列表忽略 scroll_by）。夹到滚动边界，长选区保证首行。重测至多再校正一次，用户滚动、新请求或换会话即取消。无精确坐标可先走旧块级 reveal，但不可报告精确成功或把失效锚跳到第 0 字。

**验收**　长段中行、软换行两种 affinity、双向文字、嵌套列表、横滚表格、代码、折叠、跨页和列表回收。可定位时气泡锚与平台 caret 偏差 ≤1 DIP，跳转后目标首行完整可见，非边界时目标中心误差 ≤2 DIP。卸载后不残留旧 ref，不产生常驻 RAF。无法解析位置只保留提示及原文导航。

## 3　输入坞多行灰字预测 | 208

**拍板**　使用 `input().multiline(true)` + 同一裁剪容器内绝对定位的只读预览层，采纳走 `ElementRef::insert_text`。保留末尾预测，批准文中光标隐藏灰字，不启用重新排版正文的虚构 span。可见区域内目标交互保真 96%–97%。方向键按任务书增加，旧快捷键并存。纯 Rust，无 WebView、QuickJS、透明假字符或隐藏编辑器。

| 核查对象 | 代码事实与取舍 |
|---|---|
| GPUI | `A/composer/prediction.rs:45–81` 要求 owner 匹配、单空选区、at_end、无 IME/弹层/@/斜杠，采纳另验焦点和 painted。`A/layout/compose.rs:2283–2355` 明确 `cursor == draft.len()`。`A/composer/mod.rs:1623–1756` 在 caret 右侧画，只使用已可见行，首行让出切换按钮，末行加省略号。旧版没有在有后缀的段中挤开原文的要求。 |
| Input | `C/element/host.rs:763,841,870,925–979` 支持值、选区、caret、组合和提交事件，`C/element/events.rs:196–218` 提供已计输入框内部滚动的边框坐标。`W/text_input.rs:3487–3524` 发真实几何和组合状态。没有对原生文本流注入非正文 run 的接口。Linux 多行走 GTK user action（`L/text_input.rs:2447–2494`），macOS 两侧断开撤销合并并拒绝 marked text（`M/text_input.rs:6600–6637`）。 |
| Editor | `B/editor/mod.rs:71–105,215–230,295–297,828–834` 已有软换行和 inline completion。`B/editor/completion.rs:813,1599–1687,1865–1911` 校验请求 ID、版本和 caret，Tab 一次插入。ghost 是绝对定位，首行限制一行，文中或多行时铺背景，余行按显式 LF 拆开。它不能天然兑现“绝不遮住原正文、按剩余行宽折行”，且会引入代码编辑器的缩进和选择语义。 |
| RichEditor | `B/rich_editor/view/mod.rs:50,333,392`、`state/transaction.rs:230,268`、`extensions/history.rs:677`（后两者相对 `B/rich_editor/`）有富文档事务与历史，`view/geometry.rs:740–758` 有定位能力。为纯文本草稿引入节点坐标、装饰与历史映射成本高，无需替换输入栈。 |

### 3.1　状态、布局和可见性

- 移植 `ComposerPredictions`（`A/composer/prediction.rs:8–42,84–186,211–236,295–332`）。按 editor owner 隔离，提交收据决定轮次，`(user_item_seq, user_item_id)` 双验，截断时间线、旧回包、临时 key 重命名、远程 host 清除和 Esc 快照照旧。模型前缀匹配优先，非空草稿才用本地候选，保留原排名索引，400 ms tail 提示只设一次定时器。不要把候选写入 DB、复制、选区、发送或辅助技术的正文值。
- 208 在 `composer/ghost.rs` 定义 `GhostKey { owner, draft_rev, round, candidate, selection_utf16, layout_rev }`，`GhostPlan { key, rows, clip, switch_rect, readable }`。`fn plan_ghost(caret: Bounds<Points>, clip: Bounds<Points>, suffix: &str, line_height: Points, reserved: Points) -> Option<GhostPlan>`。候选变动、重新布局、滚动、失焦与开始组合立即清除旧可采纳标记。比较末端用 `draft.encode_utf16().count()`，前缀验证后才按 UTF-8 切片。旧版展示和采纳对焦点的要求不同，保留已显示的非交互预览可以，失焦绝不捕获键。
- `on_caret_move` 的本地 bounds 加输入框到同级画布的偏移，取 caret 右边及按行高居中后的 y。只在可见 **content** 区裁剪，扣内边距和滚动条，不重复扣滚动。`C/element/ambient.rs:651–665 measure_text` 与 `C/element/host.rs:2343–2364,2662,2728,2901–2928 Painter` 统一字体、字重、至少 15 DIP、行距、基线与主题淡字 0.85。按显式 LF 分行，其余按字素边界逐行找最大可容纳前缀，保留连字和 CJK，首行预留实测按钮宽度 + 6 DIP，续行从文本左边缘开始。末行实测省略号，空前缀或仅省略号不可操作。只测可见行，布局键不变不重新测量。画布不接收事件，只有切换按钮可点击且保持编辑焦点。无额外占位高度和滚动偏移。
- 预览以最新可见布局和实际绘制为准。`after_render` 在批次发出前，`next_frame` 是下一帧开始（`C/element/ambient.rs:1883–1888,1917–1930`），两者单独均非呈现回执。先完成布局、测量裁剪并核对可见窗口，真实帧验证“首帧未显示前不能接收 Tab”。若标准宿主无法提供这一保证，批准受控的 **一次性绘制回执**，由 202/216 给对应平台的画布提交点加只读标记，205 预留 `fn ghost_presented(key: GhostKey)` 适配口。将本次确实绘入裁剪区的标记随窗口帧暂存，在成功显示该帧后回送 engine，失败、跳帧、隐藏、旧代都不置位，Windows 接 `W/render.rs:2477–2508,3013–3046` 成功支。只传 token，跨线程用已有事件通道。预览被原生子控件遮住时改用同锚点、不可命中且裁剪的 Overlay。禁止直接把候选存在视为 painted。

### 3.2　键盘和组合态

1. `C/element/builder.rs:2283–2295` 与 `W/keyboard.rs:433–442,4731–4770` 说明多行 Input 的 Tab 不会靠祖先 `capture_keys` 交出。使用 `C/element/ambient.rs:2002–2045,2097–2127` 的 `on_key_with`，在主窗 composer 的有效 owner 里按条件注册，`KeyOptions` 取 `scope=Window, when=When::Always, repeat=false, pass_through=false`，其余默认。跟随条件组件卸载解绑，不能永久绑定后进回调再决定放行。`W/input.rs:2166–2183` 先 keymap 后 RichEdit，`W/keymap.rs:54–90` 先 flush、检查组合态。多个输入框之间由 205 统一计算唯一有效快捷键集。
2. 优先级为 IME/系统保留键 → 阻塞弹层 → @ 与 / 菜单及其它补全 → 可见候选 → 原生编辑。`on_composition_change(true)` 同步清计划、撤快捷键，IME 候选的 Tab、Esc、上下和 Enter 均放行。结束后等正文、选区和 caret 与新代一致才重建。不得用 `commit_composition` 强行采纳。
3. `A/layout/compose.rs:4512–4521,4615–4621,4906–4915` 原有 Tab、Esc、Alt+[ / Alt+]。增加无修饰 ↑ 前一项、↓ 后一项，仅在已画出且候选数 >1 时循环。←/→、带 Shift 的导航、单候选与没有预览时保持编辑器原义。保留 `i/n ›` 点击。Esc 只 dismiss 当前 owner 和草稿版本。Tab 再验焦点、owner、末端、无组合、候选后缀未变且当前 key 已画出，先使该 key 不再可采纳，再执行一次完整插入。切勿插入省略号或仅插入可见前缀。等值回流后由 `on_change` 更新草稿和防抖保存。

**验收**　中英、emoji、长路径、显式换行、剩余宽度为 0、滚动后部分露出、125/150% DPI。首字与 caret 右缘误差 ≤2 DIP，行高误差 ≤1 DIP，预览前后正文、滚动位置、选择与撤销栈不变。触发旧回包、切换会话、排队编辑、未绘制即按 Tab、组合中切换、隐藏/恢复、Esc 后原草稿、方向键与 @/斜杠冲突。错误采纳、吞 IME、重复插入、误发消息均为 0。有效采纳后一次撤销、一次重做，三桌面均必须过。文中不覆盖已有字符是批准边界。

## 4　Linux GTK4 局部毛玻璃 | 204 提供令牌，216 实施

**定案**　批准默认半透明磨砂色替代，保留亮暗、边线、圆角、阴影和遮罩，禁用透明时全不透明。不在此次迁移增加 Linux 多通渲染管线。操作行为预计 100%，悬浮面板整体视觉预计 90%–94%，高频纹理后的真实模糊缺失须在截图验收中明示。

**实证与成本**

- `L/window.rs:1–23` 不支持窗口级 backdrop。`L/decor.rs:1–14` 明示普通 widget snapshot 拿不到背后内容，绑定以 GTK 4.14 为基线，4.22 的实验方案未启用。`L/canvas.rs:1–22,38–48,2428–2451` 为 Cairo 自身纹理和阴影 alpha 模糊。快照 Linux 文件名是 `L/gpu.rs:1–13,367`，没有 `gpu_view.rs`，自绘 wgpu 结果回读为 GdkMemoryTexture。
- **Shader 能读背景**。`C/element/host.rs:502–517` 有 `shader()/shader_effect()`，`C/shader.rs:105–130` 区分 `sample_content` 与 `sample_backdrop`。`L/shader.rs:13–43,784–808,994–1060` 重新绘制根到目标之前，按 overflow 裁剪，GSK render_texture、下载并按像素哈希去重，再交给 shader。哈希判等发生在截图之后。Fill 在子内容下，Effect 替代子内容，模糊整棵子树会连文字一起糊。`nsh-platform-linux/Cargo.toml:27–29` 需 shader feature 和可用 GPU，即便 201 已开启此 feature 也没有零成本的多级纹理链。
- GPUI 对照 `third_party/gpui-pre/gpui-pre-wgpu/src/wgpu_renderer.rs:1440–1465,1514,1633,2994–3018` 只采样此前绘制的图层。`kawase.rs:154–224,251–298` 按 radius 和 padding 扩 ROI，复制原区，深度 `clamp(floor(log2(radius/2)),1,5)`，下采样再上采样。`kawase.wgsl:26–63` 实现线性采样、圆角覆盖和预乘色合成。NSH 内置采样返回 straight 色，不能直接照搬 WGSL。
- 以半径 18 物理像素为例，深度 3 即 6 次 pass。单个 1000×200 物理像素面板单向 RGBA8 拷贝约 0.8 MB，60 次/s 约 48 MB/s，2 倍线性尺寸为四倍，未计 padding、重绘、上传和结果回读。仅为量级估算。单 pass 邻域采样可近似，精确复现至少要在 `L/shader.rs` 提取背景并管理脏区，在 `nsh-engine/src/shader.rs:206,905,3417` 邻近增加中间纹理池、逐级 pass、最后一层圆角/色彩转换与设备恢复。后者跨 GTK 与 wgpu 两套合成，成本高，当前不批准。未来复议须证明在同一帧内无自采样、前景泄漏和持续读回。

**落点**　204 在主题侧冻结 `enum GlassRole { Dock, Palette, Monitor, Drawer }` 和 `fn glass(role: GlassRole, dark: bool, opaque: bool) -> GlassStyle`，返回 tint、edge、shadow、radius 及可选 blur。216 在专属平台目录实现 Linux 值，`blur=None`，沿用 `A/theme/mod.rs:2013–2017,2099–2105`。下表为建议的首轮不模糊时 alpha，保留既有 RGB，改善正文透字。只在背景层着色。

| 用途及旧证据 | GPUI 半径和深/浅 alpha | Linux 深/浅 alpha |
|---|---|---|
| `A/composer/mod.rs:2384–2399` 底坞 | 18，0.74/0.78 | 0.92/0.94，空态继续实色 |
| `A/layout/palette.rs:996–1011` 命令面板 | 22，0.82/0.86 | 0.94/0.96 |
| `A/layout/view.rs:2957–2958` 监控 | 24，0.88/0.90 | 0.94/0.96 |
| `A/right_panel/mod.rs:1317–1324` 抽屉或决策栏 | 16，0.84/0.86 | 0.93/0.95，同一位置只画一次 |

**验收**　Wayland 与 X11、深浅、整数与分数缩放、无 GPU 和不透明模式。用纯黑、纯白、棋盘与密集正文背景做像素合成测试，正常正文对比度 ≥4.5:1，必要时把背景提高到不透明，边缘无溢色，点击区和尺寸差 ≤1 DIP。滚动/60 tok/s 时这四处触发的 shader 截图、下载及专用 tick 均为 0。`A/layout/view.rs:3328–3342`、`A/layout/tests.rs:5323` 的诊断改报实际 GTK4 材质模式，不能显示“Dual Kawase 已启用”。

## 5　表格、灯箱、跨区拖拽与 Prompt Anchor Rail | 205、206、207、208、210、211、216

### 5.1　Markdown 表格横滚 · 原生滚动，精准补手势路由

**事实**　`A/thread/mod.rs:7038,8325,8493` 接入表格扩展。`A/thread/table.rs:166–220,327–382,465–489,768–798` 要求单一横向视口、可见滚动条和边缘消费。`T/view.rs:110–113,137–138,2118–2132,2588–2601` 已有 `table_scrollbar`、`render_table_actions` 和 `scroll().horizontal()`。`C/element/host.rs:999–1007`、`B/scrollbar.rs:88–97,755–778` 可设 `ScrollbarTheme.mode=ScrollbarMode::Always`，不必为原生表格再套第二条横滚。`T/view.rs:746–754,2284,3638,4179` 只在 streaming 且无 render_table_actions 时走快速网格，流式时把工具放外部或等完成再挂。203 在两处 TableScroll 提供同一 Rust 包装入口，传出稳定块 key、内容宽度、viewport 和滚动 ref，210 绑定外观及行为。

**差距**　`C/input.rs:1139–1196,1264–1354` 默认按 `|dx| > |dy|` 选轴，边缘会寻找可动祖先。`on_wheel` 先由平台决定 takes，监听器与滚动控件同节点时只能观察，子监听器更近时可接管，`pan_activation` 轴限制另对 Ctrl 例外，不能在异步回调中决定已处理事件重新冒泡。`W/input.rs:2028–2121,4505–4521,4592–4606` 只对非精密鼠标做 Shift 换轴，`L/input.rs:1150–1170,1568–1604,3981–3993` 也是离散换轴，且监听器按原始分量判轴。`M/input.rs:4363–4389,4403–4467,4665–4685` 自行选目标，并已转换 AppKit 符号。直接只写 `on_wheel` 或只改 core 的 `scroll_target` 均不闭环。

**补丁契约**　在 `C/input.rs` 新增纯函数 `fn horizontal_wheel(dx: f32, dy: f32, shift: bool, max_x: f32, x: f32) -> WheelDecision`，返回 `Pass | MoveTo(Points) | ConsumeEdge`。`C/ops.rs:1012–1042,1069–1079` 是向右、向下为正，用 `event.delta.points(line_height)` 统一单位，GPUI 的负式 offset 不可直接照搬。

| 输入 | 处理 |
|---|---|
| 非有限、溢出量 ≤0.5 DIP、无有效位移 | Pass，保留原始分量给父级正常路由 |
| Shift 且 `abs(dx)<0.01`，`abs(dy)≥0.01` | effective = dy，纵转横一次，精密设备同样处理 |
| `abs(dx)≥0.01` 且 `abs(dx)≥abs(dy)` | effective = dx，包括等量斜向，不再叠加 dy |
| 其他，尤其纵向占优 | Pass，正文照常滚动 |
| 已选横向 | `next=clamp(x+effective,0,max_x)`，变化不足 0.01 时 ConsumeEdge，仍拦截，否则 MoveTo(next) |

- 205 先在应用侧冻结 `table_viewport(content, ref, metrics)` 适配口，210 通过 203 的入口使用，216 单独拥有三桌面底层接线。让 201 的 vendor 持有同一份 C 和各目标平台，新增 patch 清单由 205 在并发前串行整合，不允许产生两个 nsh-core 类型实例。
- 216 在 `C/props.rs:485,535 ViewProps` 加默认关闭的 `horizontal_wheel: bool`，依 `C/ops.rs:4330–4339`、`C/core/props.rs:1958–1964` 的 Rust 属性模式增加 `Prop::HorizontalWheel(bool)`、dirty::VIEW_PROPS 与 `C/element/host.rs` 的 `Scroll::horizontal_wheel(self, on: bool) -> Self`。只标记表格横向视口。205 预留的平台适配实现文件由 216 切换到该方法，阶段内旧实现仍可编译。无需公开 JS 接口。
- 修改 `W/input.rs::wheel/wheel_input`、`L/input.rs::scroll_event/wheel_input`、`M/input.rs::scroll_event/gesture_event`。在现有命中链上取最近标记横滚视口，保留更内层原生输入、子控件和既有手势所有者。首次有效位移用上表判轴，先于默认 Shift 换轴和边缘回退。Pass 退出自定义分支，MoveTo 在原生滚动通道只送 `next-x` 的点值，保留原有滚动通知、触控板惯性和滚动条更新，已换算的点值不得再次乘行高。ConsumeEdge 终止向外分发。将目标和轴留在既有 latch，End、Cancel、卸载或换窗时释放。桌面控件收走后不要再经 engine 重放一次。不改普通列表、代码块与应用全局 Shift。原生 Ctrl 缩放优先于表格，任务书未要求抢占该组合。
- 表格灯箱另用纵向与横向两层不同轴的 Scroll，明确 `Shift + 纯纵轮` 且有横溢出才映射。原生水平与普通竖向各走本轴。保留 `A/thread/table.rs:551–590,893–904,960–994,1252–1259` 的选区优先复制、焦点圈、Esc 返回焦点，方向键 64/80 DIP，翻页 260 DIP。

**验收**　移植 `A/thread/table.rs:1368–1416,1533` 和 `T/view.rs:4179` 的表格样例。零溢出、居中、两端、斜向等量/偏纵、Shift 离散/精密、触控板惯性和在两表间移动。每个手势最多一个实际滚动所有者，边缘横滚父级位移 0，纯竖滚横向位移 0。流式追加不重建已稳定单元格，列宽改变保留并夹紧原横向位置，滚动条可拖，表格内容和剪贴板正确。

### 5.2　图片灯箱 Shift+Wheel · 原生全屏拦截，明确与表格区分

**事实与决定**　`A/thread/mod.rs:7344–7419,7430–7494` 的图片 Lightbox 对全屏滚轮 stop_propagation，按 dy 符号逐级缩放，不分 Shift。显式 `LightboxShiftWheelArea` 在 `A/thread/table.rs:494–590`。`A/right_panel/files.rs:2514–2559` 的资料库图片另有倍率。因此“拦截”按不滚动背后正文执行。保留图片 Shift+纵轮按原 dy 缩放，不擅自改为横向拖图，纯水平输入吃掉但不改倍率。

**执行**　210 采用独立 modal 根，内部非滚动容器 `on_wheel` 为最近监听者，画面不用另一个抢滚轮的 Scroll。依据 `C/element/builder.rs:2223–2234` 和平台 `wheel_event` 取得默认处理前的 delta。`fn image_wheel(level: usize, event: &WheelEvent) -> usize` 取 `delta.points(px(20.)).y`，NSH 正 dy 降级、负 dy 升级，限制 0..3。无论边界、纯 dx 或 Shift 都阻止底层响应。系统若已将 Shift 换成纯 dx，不猜测原方向。打开时隔离原滚动目标或终止其惯性，实测仍泄漏才由 216 在 modal root 切换处清旧 latch。保留 fit、1/scale_factor、1.5/scale_factor、2/scale_factor，变级清 pan，按原宽高余量夹紧拖移，保留 Esc、0、+/=、- 和焦点恢复。211 复用外壳，资料库倍率取 1/1.35/1.8/2.4。附件继续后台校验长度上限、摘要和 MIME，过期加载不得覆盖新图。

**验收**　图上、工具条及遮罩各走正常、Shift、纯横轮和极限倍率，背后列表位移与缩放事件数为 0。一个有效非零 dy 事件只变一级，松键后无残留。系统已换轴的纯 dx 仅拦截，预计该组合跨平台保真 95%–97%，不得破坏表格灯箱的横移。

### 5.3　跨区 DraggedThreadRef · 同窗数据原生，起拖阈值精确补齐

**证据与接线**　`A/sidebar/mod.rs:7455,8638,8966,9336` 是来源，`A/composer/mod.rs:50,2378–2380,2412–2424` 为两个落点。`A/layout/view.rs:1492–1501,4110–4118` 区分拖动和普通选中。`C/drag.rs:1–15,30–39,97–113,167–186` 的 `DragValue` 装载进程内 `Any + Send + Sync`，`C/element/builder.rs:2087–2187` 有 preview、can_drop、enter/over/leave/drop 和独立文件接收，`C/core/drag.rs:288–302,343–402,575–652` 有取消按压、会话校验、Esc、回收和自动滚动。

205 在共享契约单独定义一次 `struct DraggedThreadRef(pub ThreadReference)`。206 源行用 `drag_value(DragValue::new(...))` 和 `drag_preview`，208 空态与底坞均 `CanDrop::new` 做类型判断，drop 时 `event.value.downcast_ref::<DraggedThreadRef>()` 后读取**当前**可写草稿 owner，执行 `UiIntent::AttachReference`。`A/layout/compose.rs:1523–1579`、`K/model/mod.rs:8542–8562` 已按 matches_same_thread 去重、增加版本，有新 payload 才安排一次保存。拖动完成不再触发侧栏点击。离开、Esc、目标卸载清 hover。外部文件仍走 on_file_drop，图片、目录、远端限制各按原规则，绝不把 URI 当作外部路径。跨区限定同一用户窗口，不开启跨进程或拖入 Settings 的传输。

**阈值修正**　`A/sidebar/mod.rs:52,128–140,186–198` 的业务阈值是 6 DIP，旧跟踪器还会补回框架过早起拖造成的轻微抖动点击。`C/core/drag.rs:88,215–260` 按欧氏距离 ≥4 DIP 起拖，随后 cancel_press。不能等到 on_drop 再判断。216 在 `C/drag.rs:29–59` 的私有 DragValue 包装上增 `slop: Option<Points>` 与 `with_slop(self, slop: Points) -> Self`，默认 None，原 Arc 身份比较另计 slop，保持 downcast 和 JSON 语义。`C/core/drag.rs:244–247` 从 `self.drag.sources.get(&pending.source)` 取有效阈值，没有则沿用 DRAG_SLOP。205 预留 `thread_drag_value(reference) -> DragValue` 平台函数，216 只为会话行填 6 DIP，不改其他拖动。若使用应用跟踪器作为过渡，必须确保只补回被框架取消且从未达到 6 DIP、未投放的点击，接入阈值补丁后删除重复路径。

**验收**　扩展 `A/sidebar/mod.rs:11911,12047`，核对 3.9、4、5.9、6、7 DIP 以及越过后移回。四类来源 × 两落点，普通点击切会话，越阈值拖放只加一枚 chip。重复拖、取消、滚出虚拟行、错误类型、不可写目标、切换 owner、外部目录和远端本地路径分别验证，正文/光标/IME 无变化，保存和选择事件计数准确。

### 5.4　Prompt Anchor Rail · 原生动画，复用业务布局

**实证**　`A/thread/prompt_rail.rs:15–55,79–97,132–195,217–261,304–388,419,567–625,663–736` 已定义可见性、已加载/未加载/加载目标/当前、聚类和波形。`C/element/animated.rs:719–755,785,954–960,1013–1018` 的 `Spring::new(response_ms)` 就按 gpui-base 响应时间定义，`C/element/builder.rs:1040–1085`、`C/transform.rs:19–29` 支持原生绑定，`C/animation/animator.rs:310–358` 按需驱动，`W/animation.rs:88–155`、`L/animation.rs:59–84` 只将脏值落到视图。

**执行**　210 移植 `compute_compact_rail_layout`、`compute_wave_tick_metrics`、`compute_active_prompt_anchor_id`。有锚、有限宽、viewport ≥820 且 main ≥480 DIP 才显示。默认节距 11、垂直预留 24、最多 36 个，短视口按原公式收缩，右距 4–10，命中带 24/34，预览桥 8、宽 288、边距 12。溢出滚轮每步 6、点击提示 12，非溢出卸掉该监听节点，让正文滚动。预览与刻度共用 hover，跨桥不闪退，未加载点击先取页再按 ID 定位。

固定右端和命中带，29 DIP 基宽仅绑定 `TransformKind::ScaleX`，`transform_origin` 置右中心，比例为目标宽度/29。静息 10、激活 14、距离 0/1/2 为 29/21/15，粗细 2 或 2.5，alpha 与色混照原表。每个可见槽缓存 AnimatedValue，变更只更新旧新邻域及状态变更槽。`Spring::new(140.).damping_ratio(1.)`，140 ms 是响应参数，不能当作硬截止，旧 epsilon 0.15 DIP 用于视觉容差。减少动态时 stop 后直接 set，离屏与卸载解绑。无常驻 RAF。

**验收**　复用 `A/thread/prompt_rail.rs:980–1220` 的尺寸、波形、溢出、加载边界与预览夹紧。三档对称且单调，静止宽度误差 ≤0.15 DIP，悬停不推动正文或改命中区。快速换点、飞越桥、跳页和切会话不得错跳，reduce motion 零过渡帧。稳定后 10 秒 rail 触发帧数为 0。

## 6　纯 Rust 响应式桥接与并行文件边界 | 205

### 6.1　架构决议与可靠性边界

批准 **一个 CoreRuntime、一个显式 UI 订阅、一个 NSH engine 上的写入者、两个可独立开关的用户窗口**。不引入中转线程和第二条 token 队列。`CoreHandle`、原有领域规则与 SQLite 所有权保持不变。以单路 60 tok/s 持续输出、窗口正常调度期间事件序列完整且最终内容逐字节一致为硬验收。若要求在任意长消费者停顿、订阅前启动事件或进程崩溃下仍逐事件可回放，**现有 Core 契约不足，不能签收绝对无损**。

| 证据 | 对实现的约束 |
|---|---|
| `K/command/mod.rs:172–174,415–439,512–535,577–581,654–676` | 命令默认容量 256，事件默认 1024。`try_send` 在满时只合并 SaveDraft，其他命令返回原命令和容量。显式订阅各自独立。 |
| `K/command/mod.rs:443–508`、`K/control/subscription.rs:82–127,196–231,244–297` | primary 的 recv 和 drain 会跳过 Lagged。显式 EventSubscription 非 Clone，每个有界队列额外留一个 Lagged 槽。溢出事件本身及后续事件不再投递，`ack_resync` 会先排空其队列再清标记。 |
| `K/command/mod.rs:1079–1095`、`K/command/protocol.rs:1491–1560` | 发布前分配全局 seq。`EventSeqGuard` 只拒绝 0、重复与倒序，正向跳号要单独检测。全局 dropped_events_backpressure 包含其他订阅者，不能当成本 UI 的丢帧计数。 |
| `A/main.rs:1312–1325`、`A/layout/mod.rs:1575–1584,2198–2261` | 旧应用关闭 primary、自订阅并处理 Lagged。旧启动命令与订阅建立不在同一位置。新壳要把订阅提前到初始请求之前。 |
| `C/reactive.rs:1377,1782,1849,2118–2147,2315–2360`、`C/element/reactive.rs:721–750,955–1038,1075–1101,1266–1307,1415–1458` | 前者为图运行时。业务实际用后者的 `signal/computed/effect/batch/cleanup` 等。`set` 等值不通知，`update` 每次通知，`batch` 只合并通知，既不回滚也不保证事件持久化。 |
| `C/element/ambient.rs:1658–1708,1770,1883–1888,1941–1965`、`C/element/task.rs:37–61,841–885` | `spawn` 在 engine 线程按 owner 生命周期轮询 Future，TaskWaker 入队并唤醒，poll_ready 去重。IO 可用 blocking/background，不可把 Rc、Signal 或 TextGeometry 交给工作线程。 |

### 6.2　启动、分批与有序应用

**接口草案**　201 的 `runtime.rs` 保留一次性启动交接，205 接管其消费端。`CoreIngress` 携带实际订阅，禁止在 View::render、Settings 打开或切会话时重复订阅。

~~~rust
struct CoreIngress {
    handle: Arc<CoreHandle>,
    events: EventSubscription<SequencedEvent>,
}
struct UiStore {
    model: RefCell<WorkbenchStore>,
    signals: DomainSignals,
    rows: RefCell<HashMap<RowKey, RowSlot>>,
    core: Option<Arc<CoreHandle>>,
}
struct RowKey { origin: Origin, thread: String, item: String }
enum Origin { Local, Remote { host: String } }
struct RowSlot { owner: Owner, content_rev: Signal<u64>, meta_rev: Signal<u64> }
struct Pump {
    guard: EventSeqGuard, generation: u64,
    local: StreamDeltaBatcher, remote: RemoteStreamBatchState,
    // 保存未刷文本的序号区间、当前恢复请求及一次性定时任务
}
fn install(ingress: Option<CoreIngress>) -> Rc<UiStore>
async fn pump(rx: EventSubscription<SequencedEvent>, ui: Rc<UiStore>)
fn reduce(ui: &UiStore, event: CoreEvent, dirty: &mut Dirty, effects: &mut Vec<EffectRequest>)
fn dispatch(ui: &UiStore, cmd: UiCommand) -> Result<SendDisposition, CommandSendError>
~~~

1. **先订阅再发命令。** 沿用 `CoreRuntimeConfig.primary_subscription=false`，`CoreRuntime::spawn_file` 返回即 `handle.subscribe_events(DEFAULT_EVENT_CHANNEL_CAPACITY)`，再发同步配置、`LoadInitialState` 及 pinned hydrate。主 UI 不调用 `receiver/try_recv_event`，它们会惰性新增订阅。进程入口仅移交一次 handle 与 rx。无 DB 的回放/演示通过相同 reducer 喂固定序列，不启动空循环。`K/command/driver.rs:1097–1126,1322–1339` 的开库错误或启动通知可能早于显式订阅。启动阶段等待首个快照或错误并设置一次性超时，超时核对 `is_running`，退出则报启动失败，存活则重取快照。不能假设订阅前事件必然收到。
2. **睡眠和预算。** root 的 `spawn(async move { … })` 在空时只等 `rx.recv_async().await`。首帧入本地小 Vec，再用 `try_recv` 取至最多 128 帧或约 2 ms 的初始预算，应用也计入时间。若取出多于当前能处理的部分，移到本地 FIFO 前端，必须先消费再收新帧。数据仍多时以一次性短 `timer` 让出 engine，前台可结合下一帧发布，隐藏窗不得只等可能暂停的 RAF。正常队空立即回到 await。禁止无限 drain、每帧 try_recv、每 token spawn 或阻塞 recv。阈值是起始调优值，由 217 的帧时和积压测量校准。
3. **按序归约。** 保留 `SubscriberFrame` 原始顺序。每个 Event 在 guard 前先比较期望 seq，首次订阅记录起点并以初始化快照建立基线，后续前跳立即进入缺口处理。重复、0、回退记数并拒绝。先运行预测生命周期观察、设置分类和必要的命令关联，再按 `A/layout/events.rs:20–44,61–108,148–170` 将事件交给一个穷尽式 match。保留 `EventSeqGuard` 为已接收水位，另记未刷文本区间和已应用水位，绝不把已经接收当作已经写入。带副作用的事件逐个执行，禁止拿 `Signal<Option<CoreEvent>>` 当邮箱。
4. **合并的是连续文本和 UI 通知。** `K/model/transcript.rs:26–28,700–824` 的本地默认 32 ms/256 字节。205 建议显式 `StreamDeltaBatcher::new(16, 256)`，远程沿用 `A/layout/transcript.rs:39–54,92–208,505–599` 的 16 ms/4096 字节及 host/thread/kind 隔离。只合并相邻同 origin、thread、item、kind 的正文增量，按接收顺序追加完整 UTF-8。切目标、跨 kind 或遇到任何非同流事件，先 flush_now，再应用下一项，尤其 Upsert、TurnStopped、页面替换、切窗读取草稿、重连和退出。ReasoningDelta 保留 is_summary，ToolOutputDelta、BTW、远程更新各用自身处理器（`A/layout/events.rs:1091–1110,1177–1210,1591–1627,1734–1785,2478–2492`）。禁止将摘要、工具输出和正文拼在一起。
5. **尾部必刷。** 只要首次出现未刷内容就从第一条时间起设一个一次性 timer，不因每个 token 重新推迟。到期调用 `poll_flush`，早醒按 remaining_ms 再约一次，清空时取消旧任务，代号失配不刷。定时器与接收任务同属 engine，短借用共享的 Pump，禁止持有 RefMut 跨 await。`K/model/mod.rs:8265,8321,8392,8910–8946` 和 `A/layout/transcript.rs:423–476` 决定更新或新增。已有行只增 content_rev，新增行才改变有序 key 列表，离尾时只标 tail_changed，追加到同一消息不增加新消息数。非驻留线程返回 None 时标记需要重取对应页，不能伪造空白会话。
6. **单次发布。** 每轮先归约到 WorkbenchStore，收集 dirty keys、按序 side effects 与待发命令，释放模型借用，`batch(|| publish(dirty))` 一次通知，再处理显式副作用。旧逻辑需读取前态（例如设置归档过滤）的先取必要字段，快照依赖后态的在归约后读取。占用时间太长的工作如 Git、文件、图片交给后台，回执带 owner、request 和 revision。保留可观察副作用的顺序，Toast、问答、审批、Watch 等不应依赖中间 Signal 值被每次观察到。

### 6.3　溢出、恢复与真正逐事件无损的条件

**正常路径**　1024 个槽若每秒恰好 60 个事件，仅约 17.1 秒缓冲。一个 token 可对应多个事件，不能按这个数字保证可阻塞时长。205 对本订阅记录 `received / accepted / duplicate / gap / lagged / committed_chunks / pending_bytes / last_applied / resync_generation`。验收检查 seq 连续及内容，不只检查最后一个 seq。

**过载处理**　`K/command/dispatch.rs:1633–1648` 的初始快照经同一订阅返回，`K/model/mod.rs:846–882,4661–4703` 含工作区、首屏、草稿、设置等，`K/command/protocol.rs:987–1005` 明确含临时预测事件。无按 seq 的完整重放保证。

1. 先应用 Lagged 之前的有效帧并刷尽已接收的连续文本。记录 missed_from_seq，隔离断流后的增量和旧请求，冻结相关提交的成功判定，清错误的远端流绑定。保留本地未确认草稿、排队载荷、选区、活动目标、固定标签和展开工作区。不得把缺失部分当作空字符串或成功回执。
2. 只有实际取到 Lagged 哨兵并处理完其前缀后，才对该订阅做一次 `rx.ack_resync()`，**随后**投递恢复请求。原因是暂停期间原订阅收不到恢复响应，先发请求再等会卡住。此 ack 只恢复传输，不宣告数据一致。正向跳号但队列没有 Lagged 时不盲调 ack，以免清掉有效帧。恢复期间继续消费，序号重复仍过滤，不能阻塞在等待自己要分发的响应上。
3. 在一个恢复代内串行、单飞 `LoadInitialState → InitialStateLoaded`，再 `HydratePinnedThreads → PinnedThreadsHydrated`，按 `A/layout/mod.rs:1237–1255,2234–2254` 对当前本地 `SelectThread` 或远端 `OpenRemoteThread` 取新尾页，按需重载展开工作区、当前审批、设置归档/Peers、提示锚点。比对草稿版本，未落库的新版本不可被旧快照覆盖。受影响的域在对应快照到达前不把缺口后的 delta 叠到半截旧基线上，按域记录水位，权威快照替换其覆盖状态，同域快照之后的事件按序应用。非覆盖事件独立保留和处理。恢复命令没有通用 correlation id，应用 generation 只隔离本地任务，不能证明两份同型 Core 回包归属，禁止并发同型重载，有疑义在旧响应排清后再做一次最新目标重取。再次 Lagged 则废弃旧代收敛判定，重新定位，持续失败显式报错。未核对的一次性动作保留“结果待核验”，不自动重发执行、审批或删除。
4. `K/command/mod.rs:215–252,415–439` 中 Queued 与 Coalesced 是受理状态。Backpressure 取回原命令，保留待发送载荷并向用户显示阻塞，幂等加载按一次性延迟有界重试，可写动作只对确认未入队者按序重试，已受理未确认者不重发。Disconnected 停止提交并保留脏草稿。收到 ShutdownComplete、启动失败或 owner 销毁时停止接收。订阅自身持有 registry，不能只依赖 recv 返回 None 判定 worker 死亡。
5. **需要绝对逐事件恢复时的单独前置变更**　由 S 另立 Core 契约工单，不在 200、205 或 Stage 2 的文件授权内。要求在 `K/command/mod.rs::emit_event` 分配 seq 后、publish 前追加可重放记录，按 runtime epoch 区分重启。新增 `subscribe_from(epoch, after_seq)`、`read_events(epoch, after_seq, limit)`、`ack_applied(epoch, through_seq)`，订阅注册与重放上界取同一发布屏障。先注册实时尾部再补缺口，严格按连续水位去重并在模型已应用后 ack。未确认段不得因环形容量到顶被覆盖，容量不足须限流或可靠溢写，失败可见。临时预测等只允许本地处理，不能默认为可持久化或可外传，需另定保留与清理政策。若还要求跨崩溃一致，事件记录、业务提交和可重建检查点需要同一事务或等价 outbox，且副作用需幂等。没有这层能力时快照只能恢复可重建状态，**不批准静默降级为把丢失事件算作通过**。

### 6.4　Signal Store、双窗与零空闲重绘

| 作用域 | 信号和读写粒度 | 失效边界 |
|---|---|---|
| App root | 连接、同步状态、主题、字号、reduce_motion、后台模式、工作区索引、活动目标、设置入口、内存摘要 | `provide_context(Rc<UiStore>)` 一次注入。声明全局生命周期及托盘，禁止把整份 WorkbenchStore 放进一个每 token 更新的 Signal |
| 会话级 | `Origin + thread` 的摘要、运行状态、未读、prompt anchors、tabs、队列、draft_rev、每线程有序 item keys | 列表结构变化才更新 keys。`computed` 只派生小的可比值。侧栏仅观察展示字段，非活动会话 token 不推动当前消息树 |
| 行级 | `RowKey` 对应 `content_rev / meta_rev`，行的折叠、几何及选区归消息宿主 | `C/element/virtual_list.rs:243,299–317` 按稳定 key 挂载。只读目标 item。单行刷新复用 `T/view.rs:498–529` 增量解析。缓存按行回收，流式和活跃锚按 `A/thread/annotations.rs:1375–1452` 保护 |
| Settings | 独立的页面、表单、滚动和焦点，读共享主题、工作区、归档、引擎、Peers、用量和监控 | 复用 `A/layout/events.rs:52–145` 的分类。关窗后只保留权威模型，重开按现值派生，不读取 token 行 revision |
| 高频临时态 | 拖拽、灯箱、灰字、Rail、右栏宽度、滚动跟随 | 视图局部 Signal 或 AnimatedValue。`effect` 只做具体外部同步，`with_untracked` 读比较值，避免写回订阅自身 |

- `A/layout/view.rs:3399–3418,3453–3539,3742–3798` 原先在 render 写入多份临时全局。205 把权限与模型、用量、配额、菜单几何、@、/、队列及批注架分别拆成只读 selector 或局部 prop。208 与 214 两处斜杠模板编辑共用 `A/layout/events.rs:963` 的 SlashTemplatesUpdated 归约。205 暴露入队、归约、可见帧三个时间戳采样口，217 只消费，不再修改泵。
- 动态行由 app owner 下的 `create_root` 建立 `RowSlot`，回收时 `owner.dispose()`，根清理释放余下槽（`C/element/reactive.rs:1556,1618,1667,1771–1779`）。由视图 owner 创建的 effect 和几何随视图卸载。不得为未访问的历史行永久建信号，避免 RefCell 借用中触发回调。预测、审批等有状态业务回执归根处理，不能随行销毁。
- **窗口模型 v2**　`C/element/desktop.rs:182–210,339–365,582–633,694–717` 明确 `main_window()` 只是不可见宿主。根同时声明 `window().id("workbench")` 与 `window().id("settings").kind(WindowKind::Normal).modal(false).open(settings_open)`。在各 content 内取 `current_window()` 并保存可见 WindowRef。重复打开只切页和 focus 现窗，`on_open_change` 回写状态。Settings 无第二套 Core，也不通过抢读 rx 获取数据。`W/app_window.rs:1–13,500–528` 和 `L/window.rs:1–16` 解释独立系统窗共用 engine，202 的实机复现必须包含两个 AppWindow。
- 204 以 `A/main.rs:445–459,512–533,771–778,1053–1076` 与 `A/settings/state.rs:1399,1457–1474` 为契约，在后台模式用 `set_quit_mode(QuitMode::Explicit)`，根保持存活（`C/element/desktop.rs:1150–1162,1894–1991`），所有可见窗关闭也能从托盘恢复。普通关闭按原双窗策略，Settings 单独关闭只释放自己的 task 和 ref。最终退出先封新命令，flush 流与 250 ms 草稿，等待必要保存结果，撤托盘，调用 `request_shutdown`，由应用生命周期的非 engine 阻塞路径兜底 `shutdown_sync` 一次并回收订阅。`on_app_quit` 有超时（1255–1282），不可把全部持久化和 join 留到最后一个回调，`K/command/mod.rs:670–705` 会等待 worker。
- 205 沿用 `A/window/mod.rs:23–24` 44 DIP 顶栏与 46 DIP 控制，`A/layout/view.rs:65–69,90–105,4266–4278,4341–4353` 的 440 DIP 抽屉和 8 DIP 分隔命中带，按路线图将防误触区域外移，避免覆盖正文滚动条和 Rail。`K/layout.rs:48–54,921` 可调整右栏默认是 420，窄窗在宽度 <1280 时切到抽屉，宽度取 min(440, vw−48)，停靠时沿用 360 至 vw−56−784 的夹紧规则。
- 零空闲重绘限定为无事件、无变化数据、无活动动画时，**桥接和静止视图不请求新帧**。`A/layout/mod.rs:98–101,2153–2189,3057–3060,3217–3244` 有 5 秒内存、2 秒监控和 2.5 秒远程更新需求，保留可见性与启用条件，样本真正变化且有显示消费者才发布。隐藏视图取消展示定时器，后台必要同步不停止。不能靠关闭业务功能达成“零”。OS 曝光、焦点光标闪烁和真实监控变更分开计数。

### 6.5　11 张工单的唯一文件所有者

**并发前必须完成**　201、202、203、204 串行落实各自共享入口，205 整合契约并冻结同一基线。205 独占 `lib.rs, main.rs, runtime.rs, shell/**, bridge/{mod,ingress,pump,reducer,stream,recovery,dispatch}.rs, store/{mod,signals,rows,selectors}.rs, contracts/{mod,intent,ports,drag,viewport}.rs, features/mod.rs` 以及父级模块声明。以 201 实际启动壳文件名为准。`theme/**, window/**, platform_open.rs` 由 204 在冻结前完成。205 将 11 个子目录的 `mod.rs` 建好可编译的同签名空入口，根预接所有插槽，依赖、feature、vendor、Cargo.toml、Cargo.lock 与根导出提前由单一集成人处理。

各域提供 `fn mount(cx: FeatureCtx) -> AnyElement` 或对应的具名插槽工厂，`fn install(cx: FeatureCtx)` 注册可选回执与意图处理器，205 定义 `FeatureCtx { store, dispatch, ports, window_scope }`。领域模型只有 205 reducer 写。各域要更新模型时发有类型的 intent，必要的域逻辑由 205 已接好的函数按序调用。跨域只读 selector 和 ports，不相互编辑父文件，不靠全局可变单例。未完成的可选插槽为空，217 必须确认没有生产空实现。表格与预测平台行为通过预留函数或注册闭包接入，禁止 216 回改 208/210。新增依赖、共享枚举变更、生成文件、锁文件统一交 S 串行整合后再扇出。

| 单号 | 独占可写子树，均相对 `crates/app-nsh/src/` | 预接端口和跨域边界 |
|---|---|---|
| 206 | `features/sidebar/**` | 委派树、运行状态、Peer 面板，产出 DraggedThreadRef、SelectThread |
| 207 | `features/transcript/**` | 列表、过程/工具、Watch/Watchdog、回退重跑、thread://，持消息 ref，消费 `CardSlot / MessageExtras / RailSlot` |
| 208 | `features/composer/**` | 灰字、IME、/、@、用量、排队和附件，消费 AttachReference 与批注提交前复查结果 |
| 209 | `features/cards/**` | 审批、问答、计划、Myers Diff、Toast 的共享渲染工厂，发交互意图 |
| 210 | `features/message_extras/**` | 表格、图片/表格灯箱、批注、Rail，注册 `MessageExtras / RailSlot / RevealRequest`，无权改 transcript 父树和 T |
| 211 | `features/workspace/**` | 右栏、审批、对照、文件、Git/Diff 复查、Library、Context，消费 `AuxSlot`，输出复查结果 |
| 212 | `features/auxiliary/**` | BTW 与 Scratchpad 专属视图、局部状态，向 211/208 返回结论或插入意图 |
| 213 | `features/commands/**` | 五域命令面板、导入弹窗，注册命令源和打开动作，根快捷键仍由 205 持有 |
| 214 | `features/settings_shell/**` | 设置壳及普通页面，使用 204 的窗，预接 `SettingsExtraPages`，不改 215 的路由文件 |
| 215 | `features/settings_extra/**` | Peers、QR、Usage、Monitor 页面与可见性订阅，向 214 提供页面工厂 |
| 216 | `features/platform/**` | GTK 材质、macOS 适配、跨平台 wheel。另仅此单可写下述平台与打包白名单 |

216 框架白名单为 vendor 的 `C/{input,props,ops,core/props,element/host,drag,core/drag}.rs` 和 `W/input.rs, L/input.rs, M/input.rs`。若 `ghost_presented` 证实需要，202 先收束 Windows 标记，216 仅补 L/M 对应绘制文件，S 在分支前列明实际路径。适配脚本和 CI 也只由 216 在 S 已划定的独占路径修改。205 在冻结点确定 `horizontal_wheel` 的安装方式，例如 203 的 TableScroll 构建前取注册的 `fn(Scroll) -> Scroll`，216 在自身模块注册定制，其他平台取恒等函数。各单测试就近放本域，跨域回放归 217。两张工单若需要同一新文件，先交由 S 处理公共文件，不能各自保留一份。

**机测验收**　对冻结基线逐单枚举变更集（含新增、删除、重命名前后与未跟踪文件），规范路径和大小写。每单变更必须为该单白名单子集，11 份集合两两交集共 55 对均为空。206 与 208、207 与 209/210、211 与 212、214 与 215 要能单独替换空入口，父文件散列不变。合并按 S 的串行验证策略执行，不把工作树隔离当作文件不冲突的证明。

### 6.6　205 与 217 交付门槛

| 场景 | 观测与通过条件 |
|---|---|
| 持续流 | 60 次/s × 120 s = 7200 个有效增量，夹入两会话、同 item 不同 host、中文/emoji、reasoning、工具、审批和终帧。用同一事件序列同步逐条归约作对照，所有已投递 seq 恰好处理一次，Lagged 和 gap 都为 0，最终文字按字节、顺序、状态及副作用次数一致，无空余定时器。 |
| 延迟与局部性 | 记录设备、刷新率和数据集，60 Hz 前台正常负载从入队到可见帧建议 p95 ≤50 ms、p99 ≤100 ms。分开记录接收、应用、绘制与 Present。正文 token 不触发 Settings、静态侧栏和无关行重排，无整 Store clone。脱离尾部时新消息数不按 token 增长。 |
| 边界顺序 | 首个和最后一个 token、仅一个 token 后静默、同批 final upsert、切会话、重连、撤销发送、页切换、退出。尾段只出现一次，旧代 timer 不得向新消息追加，队列过载不伪报成功。 |
| 故障注入 | 事件容量 1/2、故意延迟消费者，触发 Lagged，验证 missed_from_seq、先前缀后 ack、同订阅恢复、再次溢出、快照失败与远端重开。无死等、无旧增量重复、可重建状态对齐，临时事件缺口有记录。此项通过不等于逐事件重放通过。命令满覆盖 SaveDraft 合并及非合并命令保留。 |
| 双窗和静止 | Settings 连续开关 50 次，偏好双向一致，保持一条 UI 订阅。全窗隐藏 30 s 仍能消费并恢复。分别在无焦点闪烁、固定监控样本和无动画环境静置 30 s，桥接引起的 RAF、周期接收轮询、脏提交和重绘增量为 0。退出后 owner、任务、订阅、托盘和 worker 无残留。 |

## 交付裁决

202 先覆盖已存在路径和可验证缺口，再按证据启用条件补丁。203 先冻结三套坐标转换、装饰和几何契约。204/205 在扇出前固定窗、端口、依赖和唯一写入者。216 负责跨平台差异。217 以真实机器的输入、帧、事件与变更集记录判定。95%–97% 是目标区间，不能用预计还原度替代验收，也不能用快照一致替代逐事件无损。
