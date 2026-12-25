# R-216 Round 1 独立代码审查任务书

- 工单：`216` — Wave 2C 平台适配、输入增强与 CI/打包脚本（`features/platform/**` + `third_party/nsh` 16 路径白名单 + CI/打包脚本）
- 目标 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__216-feature-platform`
- 分支：`wo/216-feature-platform`
- 被审精确 HEAD SHA：`64fb7fbfe0cd6afb845b5520597b364ccf854612`
- 基线 SHA：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- Diff 补丁：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\216\REVIEW_DIFF_R1.patch`
- 需求与派工书：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\216\DISPATCH.md`
- 审查报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\216\REVIEW_R1.md`

## S 串行核验事实（禁止审查员运行 `cargo` / `rustc`）
- `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..64fb7fbfe0cd6afb845b5520597b364ccf854612`（共 22 文件，0 触碰 42 份冻结父文件）：
```
M	.github/workflows/ci.yml
M	.github/workflows/release.yml
A	crates/app-nsh/src/features/platform/input_sync.rs
A	crates/app-nsh/src/features/platform/linux.rs
A	crates/app-nsh/src/features/platform/macos.rs
M	crates/app-nsh/src/features/platform/mod.rs
A	crates/app-nsh/src/features/platform/tests.rs
A	crates/app-nsh/src/features/platform/wheel.rs
M	scripts/build-ubuntu.sh
M	scripts/installer-windows.iss
M	scripts/package-macos.sh
M	scripts/package-windows.ps1
M	third_party/nsh/nsh-core/src/core/drag.rs
M	third_party/nsh/nsh-core/src/core/props.rs
M	third_party/nsh/nsh-core/src/drag.rs
M	third_party/nsh/nsh-core/src/element/host.rs
M	third_party/nsh/nsh-core/src/input.rs
M	third_party/nsh/nsh-core/src/ops.rs
M	third_party/nsh/nsh-core/src/props.rs
M	third_party/nsh/nsh-platform-linux/src/input.rs
M	third_party/nsh/nsh-platform-macos/src/input.rs
M	third_party/nsh/nsh-platform-windows/src/input.rs
```
- Diff 统计：
```
 .github/workflows/ci.yml                           |  12 +
 .github/workflows/release.yml                      |  13 +-
 crates/app-nsh/src/features/platform/input_sync.rs | 354 ++++++++++++
 crates/app-nsh/src/features/platform/linux.rs      | 222 ++++++++
 crates/app-nsh/src/features/platform/macos.rs      | 202 +++++++
 crates/app-nsh/src/features/platform/mod.rs        |  35 +-
 crates/app-nsh/src/features/platform/tests.rs      | 629 +++++++++++++++++++++
 crates/app-nsh/src/features/platform/wheel.rs      |  69 +++
 scripts/build-ubuntu.sh                            |  31 +-
 scripts/installer-windows.iss                      |   1 +
 scripts/package-macos.sh                           |  17 +-
 scripts/package-windows.ps1                        |   6 +-
 third_party/nsh/nsh-core/src/core/drag.rs          |   8 +-
 third_party/nsh/nsh-core/src/core/props.rs         |   7 +
 third_party/nsh/nsh-core/src/drag.rs               |  59 +-
 third_party/nsh/nsh-core/src/element/host.rs       |   7 +
 third_party/nsh/nsh-core/src/input.rs              | 113 ++++
 third_party/nsh/nsh-core/src/ops.rs                |   3 +
 third_party/nsh/nsh-core/src/props.rs              |   4 +
 third_party/nsh/nsh-platform-linux/src/input.rs    | 285 +++++++++-
 third_party/nsh/nsh-platform-macos/src/input.rs    | 227 +++++++-
 third_party/nsh/nsh-platform-windows/src/input.rs  | 315 ++++++++++-
 22 files changed, 2587 insertions(+), 32 deletions(-)
```
- `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/platform/*.rs`：`exit=0`
- `cargo check -p workbench-app-nsh --bins --tests --locked`（完整重编 patched `nsh-core` / `nsh-platform-windows`）：`exit=0`，`workbench-app-nsh` **0 warnings**
- 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked`：**3/3 全通过（110 passed; 0 failed）**

## 审查红线与重点核查项
1. **白名单与补丁收敛**：
   - 核对修改的 10 个 `third_party/nsh/**` 文件是否严格落在 `third_party/nsh/README.md` 允许的 16 路径白名单内，且是否做到了最小必要增量；
   - 核对未触碰 42 份冻结父文件。
2. **输入与手势核心正确性（三平台一致）**：
   - `horizontal_wheel` 与 `WheelDecision`：纯函数轴选（Shift+纵轮仅交换一次、对角线不叠加、`max_x <= 0.5` 或非有限值 Pass、边界 `ConsumeEdge` 不漏穿父滚动）；Windows / macOS / Linux 三端 `input.rs` 接线逻辑一致性（注意 macOS/Linux 仅在编译机静态审查，请务必逐行核查类型、导入与生命周期，防跨平台编译失败！）；
   - `DragValue::with_slop` / `slop()` 与 `core/drag.rs` 拖拽防抖阈值（非有限/负值处理、线程拖拽 6 DIP vs 普通控件默认）；
   - 平台同步 `input_sync.rs`、`macos.rs`、`linux.rs`、`wheel.rs`、`mod.rs` 是否完整满足 `.workorders/216/DISPATCH.md`。
3. **CI 与打包脚本**：
   - `.github/workflows/{ci,release}.yml` 与 `scripts/{build-ubuntu.sh,installer-windows.iss,package-macos.sh,package-windows.ps1}` 是否语法正确、未破坏现有 `sb` 构建（Stage 3 `218` 才会正式切主二进制，本单应并行/准备 NSH 或按 DISPATCH 要求处理，勿提前破坏旧构建）；
4. **红线与测试质量**：
   - 无生产 `unwrap()`/`expect()`、无 `< 15px` 字体违规、`features/platform/tests.rs` 真实覆盖核心算法与边界。
5. **期外豁免与规模边界**：
   - 严禁因未修改 42 份冻结父文件给 `request_changes`；跨平台文件（`nsh-platform-linux/src/input.rs`、`nsh-platform-macos/src/input.rs`）如发现确定性编译错误（缺失导入/字段名错误/生命周期错误）必须判 **P1 `request_changes`**；仅 P0/P1 实质缺陷判 `request_changes`，低频建议归 P2 判 `approve_with_notes`。

## 输出要求
1. 只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`；
2. 审查报告完整写入 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\216\REVIEW_R1.md`；
3. 首行及最终回复首行必须严格包含机读裁决行：
   `REVIEW 216 64fb7fbfe0cd6afb845b5520597b364ccf854612 approve | approve_with_notes | request_changes`
