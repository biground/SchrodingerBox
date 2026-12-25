# 独立代码审查任务书：`R-205a`（Round 1）

- **审查对象工单**：`205a` — F-Stage1 预备单 A（F8）：补齐同源 NSH 三端 Vendor、Patch、直接依赖与 `build.rs`
- **审查分支与精确 SHA**：`wo/205a-f8-vendor-platform-prep` @ `e57f7ad4f3e9eb2d80efe79a3505c6c82b10c36c`
- **基准提交**：`491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`（`feat/nsh-migration`）
- **Worktree 只读目录**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205a-f8-vendor-platform-prep`
- **终审依据**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT.md`（F8 与第五节文档微调）

## 审查纪律
1. 你是**独立只读审查员（`R-205a`）**，严禁修改任何文件、提交或运行 `cargo` 编译命令。
2. 主监督已完成串行编译、测试与依赖树验证：
   - `cargo check -p workbench-app-nsh --bins --tests`：通过（exit 0）
   - `cargo test -p workbench-app-nsh`：**57 passed; 0 failed; 0 ignored**（0 告警）
   - `cargo tree -p workbench-app-nsh -i nsh-core`：实证全局唯一 `nsh-core v0.11.0 (third_party/nsh/nsh-core)` 实例，覆盖 `nsh-base`、`nsh-engine`、`nsh-gpu`、`nsh-platform-windows` 与 `workbench-app-nsh`；零 GPUI / 零 QuickJS。
   - 注：`Cargo.lock` 的同步将在合入 `feat/nsh-migration` 时由主监督 S 统一生成并核验锁图，本分支仅包含清单/vendor/build.rs/README。
3. 重点核查以下红线：
   - **白名单合规**：仅包含 `third_party/nsh/{nsh-core,nsh-platform-linux,nsh-platform-macos}/**`、`third_party/nsh/README.md`、根 `Cargo.toml`（仅 `[patch."https://github.com/longbridge/nsh.git"]`）、`crates/app-nsh/Cargo.toml`、`crates/app-nsh/build.rs`；绝未改动 `crates/app-nsh/src/**`、`crates/app/**`、`crates/core/**`、`third_party/nsh/nsh-base/**`、`third_party/nsh/nsh-platform-windows/**`。
   - **同源保真与无篡改**：抽查/校验 `nsh-core`、`nsh-platform-linux`、`nsh-platform-macos` 与 `.workorders/nsh-upstream-ref/crates/`（rev `ab16019f626539bd27e533b70adfb9a36e132335`）除 `Cargo.toml` 展开外的源码一致性，核查 3 份 `Cargo.toml` 的 `workspace = true` 展开、feature 默认值、`[workspace]` 隔离及许可证完整性。
   - **`crates/app-nsh/Cargo.toml` 与 `build.rs`**：核查新增直接依赖（`serde_json`、`base64`、unix `libc`）无 GPUI/QuickJS 泄漏；核查 `build.rs` 仅发 `SB_APP_VERSION`（优先非空 trim `RELEASE_TAG`，否则 `CARGO_PKG_VERSION`），且 `rustfmt --edition 2024 --check` 干净。
   - **`third_party/nsh/README.md`**：核查 `202`/`203` 状态更新准确，全部 5 个 vendor crate 与 `216` 独占框架及打包/CI 白名单表述与 `AUDIT_REPORT.md` F8 一致。

## 必答输出格式
1. **Conclusion**：`approve` / `approve_with_notes` / `request_changes`
2. **Checked Scope & SHA**：确认 `e57f7ad4f3e9eb2d80efe79a3505c6c82b10c36c` 与核查范围
3. **P0 / P1 Findings**（如有附精确 `file:line`）
4. **P2 Notes**
5. **F8 Vendor/Manifest Readiness Verdict**
