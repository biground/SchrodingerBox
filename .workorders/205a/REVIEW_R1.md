# R-205a 独立代码审查裁决（Round 1）

## 1. Conclusion
**`approve_with_notes`**

所有红线均已通过；剩余 5 项均为 P2 级（其中 2 项是任务书明确接受的延后项，2 项是沿用 201 的既有模式，1 项是对上游注释的纯文本漂移）。无 P0 / P1。

## 2. Checked Scope & SHA
- 分支与提交确认：`git rev-parse HEAD` = `e57f7ad4f3e9eb2d80efe79a3505c6c82b10c36c`，分支 `wo/205a-f8-vendor-platform-prep`，仅 1 个提交，`git status --porcelain` 为空，无未跟踪文件。
- 基准：`491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`（`feat/nsh-migration`）。差异合计 695 文件 / +617559 −7。
- 白名单核验（`git diff --name-status` 全量枚举，无 R/D 项）：除 `third_party/nsh/{nsh-core,nsh-platform-linux,nsh-platform-macos}/**` 外仅 4 个文件：
  - `M Cargo.toml`（hunk `@@ -53,5 +53,8 @@`，仅 `[patch."https://github.com/longbridge/nsh.git"]` 新增 3 行；`nsh-base`/`nsh-platform-windows` 行与 `[workspace.dependencies]` 零改动）
  - `M crates/app-nsh/Cargo.toml`、`A crates/app-nsh/build.rs`、`M third_party/nsh/README.md`
  - 对 `crates/app-nsh/src/**`、`crates/app/**`、`crates/core/**`、`crates/cli`、`crates/relay`、`third_party/nsh/nsh-base/**`、`third_party/nsh/nsh-platform-windows/**`、`Cargo.lock` 的 diff **均为空**。
- 同源保真：`diff -r --brief` 对照 `.workorders/nsh-upstream-ref/crates/`（ref HEAD 实测 `ab16019f626539bd27e533b70adfb9a36e132335`，`git status` 干净）—— 三 crate 源码树**逐字节一致**，文件数 361/62/268 完全相符，唯一差异为 3 份 `Cargo.toml`；无 `target/`、无 `Cargo.lock`、无隐藏文件。
- Manifest 展开（tomllib 程序化比对上游 `[workspace.dependencies]/[workspace.package]/[workspace.lints]`）：`version/edition/rust-version/license/homepage/repository`、`[lints.rust]` 三项、全部 `[dependencies]`/`[target.*.dependencies]`/`[dev-dependencies]` 的**版本号、default-features、features 集合、optional** 全部精确一致；`features` 表（含 `default = [...]`）与上游 crate 完全一致；`readme.workspace = true` 已省略（原目录无 README.md）；跨 crate 的 `nsh-*` 依赖统一改写为 `git = https://github.com/longbridge/nsh.git, rev = ab16019f…`；`nsh-core` 自引用 dev-dep 保持 `path = "."`；三份 manifest 末尾均有 `[workspace]`（5 个 vendor crate 齐备，与 README 描述一致）。唯一例外见 P2-1。
- `crates/app-nsh/Cargo.toml`：新增 `serde_json.workspace`/`base64.workspace`（根 `Cargo.toml:17,39` 已存在）与 `[target.'cfg(unix)'.dependencies] libc = "0.2"`（与 `crates/app/Cargo.toml:26-27` 同写法）；对 `gpui|quickjs|rquickjs|nsh-js|nsh_js` 在 `Cargo.toml`/`build.rs` 的检索 exit=1（零命中）。
- `crates/app-nsh/build.rs`（1–12 行）：仅 `rerun-if-changed=build.rs`、`rerun-if-env-changed=RELEASE_TAG`、`rustc-env=SB_APP_VERSION`；`RELEASE_TAG` 空/空白回退 `CARGO_PKG_VERSION`，与 `crates/app/build.rs:5-12` 语义等价，未搬运 Win32 `.ico` 逻辑。`rustfmt --edition 2024 --check crates/app-nsh/build.rs` → **exit 0**。
- `third_party/nsh/README.md`：202/203 已更正为「已落地（已合入 `feat/nsh-migration`）」，并链接 `PATCHES_WINDOWS.md`/`PATCHES_BASE.md`（两文件存在，摘要与审计报告 F8 的「原子插入/托盘弹窗」「SourceMap/批注/几何钩子」一致）；5 个 crate 全列、rev 与许可证来源、`[workspace]`/禁提交 `Cargo.lock`·`target/` 说明齐备。白名单 **16 条路径全部实测存在**（7 个 `nsh-core/src/*.rs`、3 个 `src/input.rs`、`.github/workflows/{ci.yml,release.yml}`、`scripts/{build-ubuntu.sh,package-macos.sh,package-windows.ps1,installer-windows.iss}`），并正确保留 `216` 的 `features/platform/**` 例外。
- 佐证（主监督已执行，本次未运行 cargo）：`cargo check --bins --tests` exit 0、`cargo test -p workbench-app-nsh` 57 passed/0 failed/0 ignored、`cargo tree -i nsh-core` 唯一实例且零 GPUI/QuickJS。逻辑自洽性复核：仅 `crates/app-nsh` 依赖 `nsh-*`（`grep` 确认），故 `[patch]` 作用域不会污染 `workbench-app` 的 GPUI 锁图；vendored `nsh-core` 版本 `0.11.0` 满足未 vendor 的 git 侧 `nsh-engine`/`nsh-gpu` 的 `=0.11.0` 约束。

## 3. P0 / P1 Findings
无。

## 4. P2 Notes
1. **`third_party/nsh/nsh-core/Cargo.toml:126` 注释非机械漂移**：上游 rev 原文为 `# import it. Only the web runtime turns it on…`，vendored 改为 `import them.`（`media-session-gate` 注释块，`Cargo.toml:126-128`）。纯注释、无语义影响，但 216 后续用 `diff` 打补丁时会出现一条噪声 hunk；建议 S 合入时顺手回退为上游原文，或明确记为有意修正。
2. **`Cargo.lock` 未随分支更新（任务书明确延后）**：`Cargo.lock:4496-4498`（nsh-core）、`4610-4612`（linux）、`4629-4631`（macos）仍为 `git+…` 源，而根 `Cargo.toml:56,59,60` 已改为 path patch。合并前 `cargo --locked/--frozen` 会失败，必须由 S 在合入时重生成并复核锁图（本轮 57 passed 亦基于 S 本地重生成的锁，不在提交内）。
3. **预置依赖与 `SB_APP_VERSION` 尚无消费者**：`crates/app-nsh/Cargo.toml:18,19,23-24` 与 `build.rs:11` 在 `crates/app-nsh/src/**` 中均零引用（`grep` 无命中）；`libc` 实际消费者按 AUDIT_REPORT F8 是 `crates/app/src/composer/usage_bar.rs:1148-1155`（208）与 `crates/app/src/settings/mod.rs:219-224`（214），而 `205a/DISPATCH.md` 写作「供 `platform_open.rs` 本地时间函数」（`platform_open.rs` 目前只用 `std::time::UNIX_EPOCH`）。根 `Cargo.toml` 无 `[workspace.lints]`，不会产生 unused-dependency 告警，属可接受的前置冻结；但「11 单不再改 `Cargo.toml`」的成立性要等 208/214/215 实际编译后才能证实。
4. **Apache-2.0 许可正文未随 vendor 落盘**：`third_party/nsh/` 下无 `LICENSE-APACHE`（仓库内仅 `third_party/gpui-pre/*/LICENSE-APACHE` 有，`third_party/nsh/README.md:10` 仅文字指向上游仓库根目录）。属 201 既有状态、本次扩展到 3 个 crate；若要满足 Apache-2.0 §4(a) 随分发附许可副本，需 S 在合入时增补 `third_party/nsh/LICENSE-APACHE`（当前白名单未含该文件）。
5. **新增 3 个 `[workspace]` crate 目录缺少 `Cargo.lock`/`target/` 忽略**：根 `.gitignore` 仅 `/target/`，`git check-ignore third_party/nsh/nsh-core/Cargo.lock` 未命中；任何人在该目录内独立 `cargo test` 都会生成未被忽略的 `Cargo.lock` 与 `target/`。这正是 AUDIT_REPORT 第五节对 201 两 crate 已记录的同一风险，205a 又复制了 3 份，建议 S 验证后统一清理/加忽略。

## 5. F8 Vendor/Manifest Readiness Verdict
**F8 的 vendor/清单前置条件判定为「就绪（可签）」，带上述 5 条 P2 附注。**

- 216 所需的同源可写基线已完整落地：`nsh-core` + `nsh-platform-{linux,macos}` 与上游 rev `ab16019f…` 源码零差异，manifest 展开经程序化比对无一处版本/feature 偏差，`[patch]` 五件套齐备且 `cargo tree` 实证唯一 `nsh-core` 实例、零 GPUI/QuickJS。
- 216 的冻结白名单 16 条路径全部真实存在，README 表述与 AUDIT_REPORT F8 及 `205a/DISPATCH.md` 一致，`202`/`203` 过时状态已收口（第五节 5 分钟文档微调项完成）。
- 208/214 所需的直接依赖入口与 `SB_APP_VERSION` 构建入口已按 F8「由 S 现在确定」一次性冻结，未整份搬运 GPUI `build.rs`。
- 唯一须在合入前完成、且不在本分支范围内的动作：**S 重生成并核验 `Cargo.lock`**（P2-2），建议同时处理 P2-1 的注释回退与 P2-4/P2-5 的许可与忽略卫生。本裁决仅针对 SHA `e57f7ad4f3e9eb2d80efe79a3505c6c82b10c36c`。
