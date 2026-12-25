REVIEW 216 64fb7fbfe0cd6afb845b5520597b364ccf854612 approve_with_notes

# R-216 Round 1 独立代码审查报告

- **工单**：`216` — Wave 2C 平台适配、输入增强与 CI/打包脚本
- **被审分支 / Worktree**：`wo/216-feature-platform` / `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__216-feature-platform`
- **被审精确 HEAD**：`64fb7fbfe0cd6afb845b5520597b364ccf854612`
- **基线**：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- **审查方式**：只读对抗审查。已完整阅读 `REVIEW_TASK_R1.md`、`DISPATCH.md`、`third_party/nsh/README.md`、`REVIEW_DIFF_R1.patch`、`.workorders/200/DECISION-MEMO.md` §1/§4/§5.3、`.workorders/F-Stage1/AUDIT_REPORT_R2.md` §四/§五，以及 worktree 中全部 22 个实际改动文件/相关上下文源码。
- **红线遵守**：未修改任何业务源码；未运行任何 `cargo` / `rustc` 命令；仅运行只读 `git`、`rg` 与 `rustfmt --edition 2024 --check`（相关文件均 `exit=0`）。
- **裁决汇总**：P0 = 0，P1 = 0，P2 = 若干（见文末）；无阻断项，判 **`approve_with_notes`**。

---

## 一、白名单、范围与基线核验

1. `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..64fb7fbfe0cd6afb845b5520597b364ccf854612` 共 **22 文件**，全部落在 `DISPATCH.md` / `third_party/nsh/README.md` 声明的可写白名单内：
   - `crates/app-nsh/src/features/platform/**`：6 文件（新增 `input_sync.rs`、`linux.rs`、`macos.rs`、`tests.rs`、`wheel.rs`，修改 `mod.rs`）。
   - `third_party/nsh/nsh-core/src/**` 冻结 7 路径：`input.rs`、`props.rs`、`ops.rs`、`core/props.rs`、`element/host.rs`、`drag.rs`、`core/drag.rs`。
   - `third_party/nsh/nsh-platform-{windows,linux,macos}/src/input.rs`：3 文件。
   - CI/打包：`.github/workflows/{ci,release}.yml`、`scripts/{build-ubuntu.sh,installer-windows.iss,package-macos.sh,package-windows.ps1}`。
2. 未触碰任何其他路径（0 份冻结父文件、0 个 `Cargo.toml`/`Cargo.lock`/`target/`、0 个绘制文件），未发现越界改动。
3. 工作树 `git status --short` 为空，HEAD 精确匹配 `64fb7fbfe0cd6afb845b5520597b364ccf854612`；补丁无空白/冲突标记（`git diff --check` 干净）。
4. `third_party/nsh` 变更严格落在 README 的 16 路径白名单中的 10 条允许路径，且均为最小必要增量：核心补丁只涉及滚轮纯函数/Prop/拖拽 slop，平台补丁只涉及 `input.rs` 命中路由。

---

## 二、滚轮核心算法与三端接线审查

### 2.1 `nsh-core` 纯函数与 Prop 通路

- `third_party/nsh/nsh-core/src/input.rs:1163-1220` 新增 `WheelDecision { Pass, MoveTo(Points), ConsumeEdge }` 与 `pub fn horizontal_wheel(dx, dy, shift, max_x, x)`。
  - 非有限 `dx/dy/max_x/x` 与 `max_x <= 0.5` 先返回 `Pass`。
  - `Shift` 且 `|dx| < 0.01 && |dy| >= 0.01` 仅交换一次为 `effective = dy`；`|dx| >= 0.01 && |dx| >= |dy|`（含等量对角）只取 `dx`，不叠加 `dy`；纵向占优/纯纵无 Shift 返回 `Pass`。
  - `next = clamp(clamp(x,0,max_x) + effective, 0, max_x)`；偏移变化 `< 0.01` 返回 `ConsumeEdge`（拦截且不漏父级），否则 `MoveTo(next)`。
  - 与 `DECISION-MEMO.md §5.1` 表格逐条一致，边界处理正确。
- `nsh-core/src/props.rs:540-544` 增加默认 `false` 的 `ViewProps::horizontal_wheel`；`ops.rs:4346-4348` 增加 `Prop::HorizontalWheel(bool)`；`core/props.rs:1867-1873` 在变化时置 `dirty::VIEW_PROPS`；`element/host.rs:1003-1008` 增加 `Scroll::horizontal_wheel(self, on: bool)`。平台 `MountItem::ViewProps` 会整体下发 `ViewProps`，字段可实际到达三端 `ViewState.props`（Linux/Windows 直接字段，macOS `props()` 方法）。
- 新增 `nsh-core/src/input.rs` 单测覆盖非有限值、`max_x <= 0.5`、Shift 纵轮、纵向占优、等量对角、两端夹紧与 `ConsumeEdge`。

### 2.2 Linux (`nsh-platform-linux/src/input.rs`) 逐行静态走查

- `scroll_event`（1540 行起）在 `wheel_event` 监听器与 Ctrl+wheel `wheel_zoom` 之后进入 `horizontal_wheel_scroll`：
  - `Consumed` 返回 `glib::Propagation::Stop`；
  - `PassOriginal` 保留原始 `(dx,dy)` 且跳过默认 Shift 换轴，因此无溢出表格的 Shift+纯纵轮会原样落到外层纵向滚动；
  - `NotTargeted` 才执行原有 `if shifted { swap }`。
  - `simulate`（Wheel 分支）同样先走 `horizontal_wheel_scroll`，仅非 `Consumed` 时才进 `wheel_input`，与真实事件路径一致。
- 新增函数（4025-4280 行）：
  - `shown_in_root` 仅依赖 `is_mapped()`、`upcast_ref::<gtk::Widget>()`、`clone().upcast()`、`Widget::parent()` 与 `&Widget == &Widget`；这些 API/比较在既有 `input.rs` 与 `key_focus.rs`/`popup.rs` 均有同型用法，`gtk4::prelude::*` 已导入 `Cast`/`WidgetExt`。
  - `horizontal_wheel_metrics` 中 `state.scroll` 为 `Option<Box<ScrollState>>`，`as_deref()?` 合法得到 `&ScrollState`；`s.max(state.frame.size).x.0` 对应 `nsh_core::scroll::ScrollState::max(Size<Points>) -> Point<Points>`；`s.x.0`、`s.mirrored`、`s.behavior.wheel_line_height.0`、`state.props.horizontal_wheel` 字段/类型均存在。
  - `horizontal_wheel_target` 复用既有 `pick`、`hit.native...scrolls_itself`、`chain`；`horizontal_wheel_points` 在 `notches` 时使用 `wheelLineHeight` 或 `notch(width/height)`，换算为点值后直接走 `crate::scroll::wheel(surface, &view, step_x, 0.0)`，没有在 `scroll::wheel` 中再次乘行高。
  - Touchpad 分支保留既有 `Wheel` 的 `total/velocity/moved`、`wheel_begin/wheel_end` 惯性链路；Step 分支复用并更新既有 `latch`，`MoveTo`/`ConsumeEdge` 均更新 latch，`Pass` 清理或回落到 `wheel_input`；镜像/非镜像通过 `step_x = if mirrored {-delta_x} else {delta_x}` 传入 `scroll::wheel`（shared 层会按 mirrored 再取反，最终偏移变化量为 `delta_x`，与既有平台直传 raw dx 的约定匹配）。
  - 逐项检查 RefCell 借用：`wheel`/`latch` 的 `borrow` 均在语句末释放，`borrow_mut` 体内无二次借用；`existing` 仅在 `Some((view,false))` 分支全部 return 之后、以及 match 互斥分支中移动；`held`/`existing` 的后续使用路径均不会经过已移动分支，无确定性借用/移动/生命周期错误。
  - 新标识符 `input::WheelDecision` / `input::horizontal_wheel` / `latch_holds` / `point` / `Points` / `ViewKind` / `gtk::Widget` 均在作用域内；未发现缺失导入、字段名错误或类型不匹配。

### 2.3 macOS (`nsh-platform-macos/src/input.rs`) 逐行静态走查

- `scroll_event`（4772 行起）新增 `shift = event.modifierFlags().contains(NSEventModifierFlags::Shift)`（`NSEventModifierFlags::Shift` 在 objc2-app-kit 0.3.2 中存在，同 crate 既有 `Control` 用法同型）。
- `horizontal_wheel_step`（4688-4772 行）：
  - `phase.is_empty()` 时在 Ctrl+wheel 缩放之后调用；命中表格时按 `notched` 预乘 `wheel_line_height` 或 `WHEEL_LINE` 后直接以 `notched=false` 送入 `crate::scroll::wheel(surface, &view, step_x, 0.0, false, time)`，避免再次乘行高；`Pass` 返回 `false` 后沿用原有 `dx/dy *= WHEEL_LINE` 与 `wheel_step` 路径；`ConsumeEdge` 更新 latch 并返回 `true` 消费。
  - `view.is_within(root.ns())`、`input.latch.borrow().clone()`、`horizontal_wheel_metrics`、`new_wheel`、`crate::scroll::{wheel,wheel_end,wheel_begin}` 的调用签名均与同文件既有代码一致；`input.latch` 的 `Ref` 无 `Clone`，`.clone()` 会解引用克隆内部 `Option<(NshView,bool,f64)>` 并释放临时借用。
  - `horizontal_wheel_metrics`（4664 行）使用本地 AppKit `ScrollState` 的 `s.max((w,h))`（`view.rs:124` 的 inherent 方法，参数正是 `(f32,f32)`），返回 `s.x`（f32）、`s.mirrored`、`s.behavior.wheel_line_height.0`；`state.props()` 是 `ViewState::props() -> &ViewProps`（`view.rs:288`），`horizontal_wheel` 为 pub 字段，类型正确。
- `gesture_event`（4853-5055 行）：
  - 新增 `shift: bool` 参数；4 处 `gesture_event` 调用（`begin_gesture`、监听器消费后 Ended/Cancelled、`scroll_event` 手势入口、合成无 Begin changes）全部同步更新参数个数。
  - 锁定表格分支只在 `w.view` 仍带 `horizontal_wheel` 时拦截；脱离当前 root/窗口切换时 `take()` + `wheel_end` 释放；`max_x <= 0.5` 时释放旧手势并回落；`MoveTo` 仅发送 `next - x_off` 点值；`ConsumeEdge` 抑制外层分发。
  - `undecided` 只在 `held.is_some()` 或 `w.view.is_none()` 时尝试表格目标；`held_view == table` 清除 `held` 并保留既有 `wheel_begin`；切换目标时先 `wheel_end` 旧 view 再 `wheel_begin` 新 view，再创建 `new_wheel(Some(table), time)`，保留 `wheel.speed` 与后续 `wheel_end` 惯性收尾。
  - 引用/移动检查：`locked_table = ... .filter(|v| v.state().props().horizontal_wheel)` 中 `props()` 返回的 `&ViewProps` 只用于读取 `bool`，与既有 `view.state().props().accessibility...` 同型，无 E0716；`held` 在 `MoveTo`/`ConsumeEdge` 分支被移动后均 `return`，`Pass` 路径不移动，之后再使用 `held` 的 CFG 合法；`input.wheel` 的 `borrow`/`borrow_mut` 均在语句内释放，无重叠可变借用。
  - `Points`/`point`、`latch_holds`、`WHEEL_LINE`、`input` 模块、`ViewKind`、`NSEventModifierFlags` 等导入均齐备；未发现确定性编译错误。

### 2.4 Windows (`nsh-platform-windows/src/input.rs`) 与三端一致性

- `wheel`（2095 行起）在原有 `wheel_event`、Ctrl+wheel 缩放后接入 `horizontal_wheel_scroll`；`NotTargeted` 才保留原有 `!event.precise && dx == 0 && shift` 换轴；`PassOriginal` 不换轴并继续 `wheel_input`，保证无溢出表格 Shift+纵轮落到外层纵向滚动。
- `horizontal_wheel_metrics/target/scroll`（4591-4815 行）分别处理 `precise=false`（点值，按 `wheelLineHeight/16` 换算）与 `precise=true`（点值，不二次乘行高）、镜像、latch、触摸板 `Wheel { view, last }`、`watch_touchpad`、`wheel_begin/wheel/settle`；与 Linux/macOS 在轴选择、边界消费、锁手势和镜像语义上一致。
- 新增 Windows `horizontal_wheel_table_shifts_once_passes_no_overflow_and_consumes_edges` 覆盖无溢出 Shift 纵轮放行外层、有溢出离散/精密 Shift 单次换轴、右边界 ConsumeEdge 不漏穿、无 Shift 纯纵轮滚动外层。测试逻辑与源码路径一致。

---

## 三、拖拽阈值（6 DIP）与核心 DragValue

- `third_party/nsh/nsh-core/src/drag.rs:29-60`：`DragValue` 从裸 `Arc` 改为 `{ value, slop: Option<Points> }`；
  - `with_slop` 对非有限或负值清除 override 回退框架默认，`slop()` 返回 `Option<Points>`，downcast/JSON/JS 语义保持不变；
  - `PartialEq` 在 `Arc::ptr_eq` 之外比较 `slop`，符合“原 Arc 身份比较另计 slop”要求。
- `third_party/nsh/nsh-core/src/core/drag.rs:244-253`：起拖阈值优先取 `self.drag.sources.get(&pending.source).and_then(DragValue::slop).map_or(DRAG_SLOP, |s| s.0)`，默认仍为 `DRAG_SLOP = 4.0`，欧氏距离 `>= slop` 起拖（`moved < slop` 返回等待），不改变其他控件默认行为。
- `crates/app-nsh/src/features/platform/wheel.rs:45-51`：`apply_thread_drag_slop` 在传入值非法时回退精确 `THREAD_DRAG_SLOP_DIP = 6.0`；`contracts::thread_drag_value` 只在会话拖拽构造时调用该 hook，其他 `DragValue::new` 不受影响；`should_start_drag` 与核心欧氏阈值一致。
- `features/platform/tests.rs` 覆盖 3.9/4/5.9/6/7 DIP、斜向 `hypot`、普通控件默认 4 DIP 与安装后 hook 生效。

---

## 四、`features/platform/**` 与 DISPATCH 对照

| DISPATCH 项 | 结果 | 核验说明 |
|---|---|---|
| `install(cx)` 注册表格横滚/上下文档 hook | 通过 | `mod.rs:28-33` 注册 `set_table_viewport_hook`、`set_table_viewport_context_hook`、`set_thread_drag_slop_hook`；`features::install_all` 在应用根调用（`features/mod.rs:54` → `shell/mod.rs:297`）。`wheel::configure_table_scroll` 仅加 `horizontal_wheel(true)`；上下文版本保留 `TableScrollContext` 参数链。 |
| 会话拖拽 6 DIP / 其他默认 | 通过 | `wheel.rs` + `contracts/drag.rs` 通路；核心 `DragValue` slop；见第三节。 |
| 跨平台 `Input::insert_text` 语义/单撤销对齐 | 基本满足（有边界说明，P2） | `input_sync.rs` 提供三端 `InsertTextPlatformSemantics`、`plan_atomic_insert`（只读/IME/NUL/UTF-16 边界/`pasted` 换行/`maxLength` 截断/零余量 no-op）与 `AtomicUndoSimulator` 单测，覆盖打字→原子插入→继续打字→3 次撤销/重做与无效操作不污染历史。实际原生 `text_input.rs` 位于白名单外未被本单修改；其既有实现已具备 Linux 多行 `begin_user_action/end_user_action`、macOS `breakUndoCoalescing` 与只读/组合态/pasted 守卫，但本单的 pure simulator 并非对真实原生编辑器的端到端测试，单行选区替换等细节仍应由 S/217 实机三端验证。 |
| macOS 快捷键/Dock/最后关窗 | 通过（辅助实现，P2 接线说明） | `macos.rs` 提供 `PrimaryModifier`、`primary_shortcut_modifiers`、`is_primary_shortcut_modifier`、`format_shortcut_hint`、Dock reopen 计划、`handle_dock_reopen` 与 `plan_macos_last_window_close`；`install_reopen_hook` 在 macOS 且存在 NSH OS 时注册 `on_reopen`，回调仅 weak store，设置 `workbench_open=true/main_window_hidden=false` 并调用 `UiStore` restore hook（父壳 `app_window().open(workbench_open)` 会重开主窗）。最后关窗 helper 保持 `QuitMode::Explicit` 与 `plan_dual_window_close` 结果一致。 |
| Linux GTK4 Wayland/X11 材质/缩放 | 通过（辅助实现，P2 接线说明） | `linux.rs` 实现 display server/GPU fallback/分数缩放/CSD/SSD 决策、`blur == None` 的玻璃高 alpha 表、黑/白最差背景 WCAG ≥4.5 对比度守卫与诊断标签（无 "Dual Kawase"）；清洗/缩放实现为纯函数并带单测。受冻结父文件限制，未直接替换 `window/mod.rs` 中实际创建路径，需在 218/后续接入时验证。 |
| `tests.rs` 核心与边界覆盖 | 通过（有 P2 缺口） | 覆盖表格滚轮轴选/边界、6 DIP 与默认隔离、input_sync 模拟、Linux 检测/缩放/材质/对比度、macOS 快捷键/Dock/最后关窗、CI/脚本静态语义、`install` 注册。缺口见 P2。 |

---

## 五、CI / 打包脚本审查

- `.github/workflows/ci.yml`：Linux 与 release 的 apt 依赖新增 `libgtk-4-dev libpango1.0-dev libcairo2-dev`，可满足 `nsh-platform-linux` 的 `gtk4`(v4_14)/`pango`(v1_44)/`pangocairo` 构建依赖；Linux 新增 `cargo check -p workbench-app-nsh --bin sb-nsh --locked` 与 `cargo test -p workbench-app-nsh --lib --locked`；macOS job 增加 app-nsh 库测试；Windows 保持 `cargo test --workspace`。未改动现有 `sb` 主二进制构建/打包。
- `.github/workflows/release.yml`：Linux 安装 GTK4/Pango/Cairo dev 头；`cargo build --release --workspace --bins --locked` 后校验 `target/release/sb-nsh(.exe)` 存在；仍只打包 `sb/sb-cli/sb-relay`，`.deb` `Exec=sb %U`、Windows/macOS 主入口 `sb` 保持不变，`Recommends` 增加 `libgtk-4-1`（可选依赖不阻塞旧包）。
- `scripts/build-ubuntu.sh`：支持 `--deps-only` 与 `--include-nsh`，依赖检查包含 GTK4/Pango/Cairo；`sb` 仍为主安装二进制，`sb-nsh` 存在时才安装。参数解析对非法参数返回 2。
- `scripts/installer-windows.iss`：新增 `sb-nsh.exe` 源行带 `skipifsourcedoesntexist`，不会破坏未构建 sb-nsh 的旧安装包流程。
- `scripts/package-windows.ps1`：新增 `[switch]$IncludeNsh`，只有显式开启才要求/复制 `sb-nsh.exe`；打包清单仍为 `sb.exe` 主入口。
- `scripts/package-macos.sh`：新增 `--include-nsh`，显式开启时校验并加入 `.app/Contents/MacOS/sb-nsh` 与 tar 包；Info.plist 仍以 `sb` 为 `CFBundleExecutable`，未提前切换主二进制。
- 脚本语法/静态路径检查通过 `features/platform/tests.rs` 的静态断言；未发现破坏既有 `sb` 发布流水线的确定性错误。

---

## 六、红线与测试质量

- 生产代码新增路径未发现 `unwrap()`/`expect()`（`rg` 检出的 `unwrap/expect` 均位于 `#[cfg(test)]` 测试模块或既有未改路径）。
- 未改动任何字体/字号/绘制文件，无 `< 15px` 字体违规。
- `features/platform/tests.rs` 的测试真实调用核心纯函数、`UiStore`/`FeatureCtx` 安装入口和脚本内容断言，非空壳；但存在以下 P2 级质量/验证缺口，不构成 P0/P1。

---

## 七、P2 观察项与后续建议（不阻断本单）

1. **平台/核心新增单测未被 S 的验证命令实际执行**：S 报告的 `cargo check -p workbench-app-nsh --bins --tests` / `cargo test -p workbench-app-nsh` 不会编译/运行 `third_party/nsh/nsh-core`（`drag.rs`、`input.rs`）与 `third_party/nsh/nsh-platform-windows`（`input.rs`）内部的 `#[cfg(test)]` 测试；Linux/macOS 平台 `input.rs` 也仅在目标平台编译。建议 S 在对应目标环境（Linux CI、macOS workflow_dispatch 或后续验证）补跑这些 crate 的定向测试，并在 mac/Linux 目标实际编译确认。
2. **独立 workspace 清单限制**：`third_party/nsh/nsh-platform-*/Cargo.toml` 末尾各自带 `[workspace]`，不继承根 `[patch]`；本单后平台 `input.rs` 引用了 patched `nsh-core` 新 API（`horizontal_wheel`、`WheelDecision`、`ViewProps.horizontal_wheel`），若直接以 `cargo test --manifest-path third_party/nsh/nsh-platform-*/Cargo.toml` 独立构建，会解析上游 git `nsh-core` 而缺少新 API。根 workspace 构建经 S 的 Windows `cargo check` 证明可用；后续若需独立测试，应由 S 在冻结清单外补 patch 或统一走根 workspace，不在 216 白名单内强行修改 Cargo.toml。
3. **测试全局状态并发竞态**：`features/platform/tests.rs` 新增的 hook 测试使用 `test_latency_telemetry_lock` 并注册 `set_thread_drag_slop_hook`，但现有 `crates/app-nsh/src/contracts/drag.rs` 的 `thread_drag_value_round_trips_and_invokes_slop_hook` 未取得该锁即设置/清除同一全局 `SLOP_HOOK`；并行测试下存在小概率相互覆盖导致 `thread_drag_slop_is_exactly_6_dip...` 断言失败。建议 S 统一串行/加锁（涉及冻结父文件时由 S 处理）。
4. **`input_sync.rs` 与真实原生编辑器的边界**：`input_sync.rs` 是契约/模拟器与纯函数辅助，未接入原生 `text_input.rs`；现有 Linux/macOS 原生实现已具备大部分目标语义（Linux 多行 user action、macOS `breakUndoCoalescing`、只读/IME/`pasted` 守卫），但“三端真实撤销/重做与单行选区替换”的端到端验收仍不能由 simulator 替代，建议在 217/S 实机三端补测（特别是 Linux `Editor::Line` 选区替换撤销组语义）。
5. **CI 步骤重复与命名**：`ci.yml` Linux job 中 `cargo test -p workbench-app-nsh --lib --locked` 出现两次，且前面步骤名标注为 “(macOS NSH pre-adaptation)”；建议去重并修正命名（不影响正确性）。
6. **Linux/打包辅助边界**：`build-ubuntu.sh --include-nsh` 在 `sb-nsh` 未生成时静默跳过（macOS 脚本则显式报错）；`detect_gpu_mode` 的 `LIBGL_ALWAYS_SOFTWARE` 仅匹配 `"1"|"true"|"yes"|"TRUE"`，未覆盖 `"True"/"Yes"` 等大小写变体；`linux_glass_with_contrast_guard` 只验证纯黑/纯白背景对比度，未覆盖棋盘/密集正文/面板几何差 ≤1 DIP 的测试指标。属于 P2 强化项。
7. **表格路径的 smoothWheel 行为**：Linux `MoveTo` 直接调用 `crate::scroll::wheel`（跳过 `wheel_notch` 的 `smooth_wheel` 分支），macOS 预换算后以 `notched=false` 调用 `crate::scroll::wheel`；若未来表格配置 `smoothWheel(true)`，会与普通滚动视图的滑步路径略有差异。当前目标表格默认未启用 smoothWheel，记 P2 观察项。
8. **README 补丁状态**：`third_party/nsh/README.md` 中 `216` 状态仍为“待落地”；该文件不在 216 白名单，建议 S 合并后统一更新追踪表与校验记录。

---

## 八、结论

- 白名单、核心滚轮/拖拽算法、三端 `input.rs` 实现、平台辅助与 CI/脚本预适配均满足 `DISPATCH.md` 实质要求；Linux/macOS `input.rs` 经逐行静态类型、导入、借用、移动与生命周期核查未发现确定性编译错误。
- 未发现 P0/P1 实质缺陷；上述均为 P2 观察项/验证补强建议。
- **最终裁决：`approve_with_notes`**（针对 `64fb7fbfe0cd6afb845b5520597b364ccf854612`）。
