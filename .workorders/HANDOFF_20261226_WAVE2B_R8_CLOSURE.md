# SchrodingerBox NSH 全量迁移 — Wave 2B R2~R8 闭环跨机交接档案（2026-12-26 10:25）

## 1. 当前集成主干与精确坐标

- **当前分支**：`feat/nsh-migration`
- **最新业务代码合并基线 HEAD（已合入 `213b`~`213p` 全部 15 张 Wave 2B 闭环单）**：`5d63d67bef7840b3b84d1046bf2a71f5cb27adf4`
  - 紧随其后的最新提交为本交接时刻的 `.workorders/` 台账与跨机交接档案提交（`git add -f .workorders/...`，零业务代码变更，工作区 `git status --short` 100% 干净）。
- **上次 `F-Wave2B` R8 审计终点**：`c99df9320ada109b0add5c827f96ce51e46e3949`（`.workorders/F-Wave2B/AUDIT_REPORT_R8.md`，`Verdict: no-go | P0: 0 / P1: 6 / P2: 12`，`M01`~`M06` + `N01`~`N12`）
- **待发起的 `F-Wave2B` R9 增量对比区间**：`c99df9320ada109b0add5c827f96ce51e46e3949..5d63d67bef7840b3b84d1046bf2a71f5cb27adf4`（严格 7 份 `crates/app-nsh/src/` 下 `.rs` 文件，`+4213 / -725`，`crates/core/**`、`contracts/**`、`bridge/mod.rs` 零修改，来自 `213p` @ `2a7c1ad4741f8b5a3d470b0f4d113ec9fbeddd34`）

---

## 2. 本阶段（R2 ~ R8）已完成双审并合入的 11 张闭环单汇总（`213f` ~ `213p`）

| 审计轮次 | 工单 | 分支 | 分支 HEAD | Merge SHA (`feat/nsh-migration`) | 独立复审 (`pi / office/group/deepseek-flash / high`) | 闭环项与单测数 |
|---|---|---|---|---|---|---|
| R2 (`AUDIT_REPORT_R2.md`) | **`213f`** | `wo/213f-wave2b-r2-parent-bridge-closure` | `4357faf608c77134662b8e50710d7f9f3fdbc240` | `24df62078d99b5d7c2c4329abcbb0bdf94a62b2f` | `R-213f` R2 `approve_with_notes` (0/0/2) | `B01`/`B02` 父层 `PageOutcomeNotice` 总线 + `B03`/`B04`/`B05`/`N01`/`N09` |
| R2 (`AUDIT_REPORT_R2.md`) | **`213h`** | `wo/213h-wave2b-r2-workspace-closure` | `323085cf365e07acf0f69001d6dd7703ef5fc371` | `bfd31b3badaab64b24cdc53bc44877af6ebb02ba` | `R-213h` R1 `approve_with_notes` (0/0/4) | `B02`/`B04` 211 侧 + `N01`/`N04`/`N05`/`N07`/`N08`/`N10` |
| R2 (`AUDIT_REPORT_R2.md`) | **`213g`** | `wo/213g-wave2b-r2-transcript-extras-closure` | `2355094f1935e2abeaa4d791b237a61be436ee56` | `dc8e53eb37b788434373450c5e32d5bf0c40a038` | `R-213g` R1 `approve_with_notes` (0/0/4) | `B01`/`B02` 207/210 消费端 + `B06`/`B07`（332/332 × 3） |
| R3 (`AUDIT_REPORT_R3.md`) | **`213j`** | `wo/213j-wave2b-r3-leaf-domains` | `504e2d44ac444832caa578ea78a4ae35a3bfca7e` | `b095a482bf5ce897f840d436cab147c3369d73c9` | `R-213j` R1 `approve_with_notes` (0/0/5) | `C02` 211 侧 + `D06`~`D11`/`D13` |
| R3 (`AUDIT_REPORT_R3.md`) | **`213i`** | `wo/213i-wave2b-r3-bridge-cards-commands` | `32a108feb251e5d4d64e78ec3208367e1df18033` | `6451bb2058326dff85d5b44e34b67bdcc37eec6c` | `R-213i` R1 `approve_with_notes` (0/0/6) | `C01`~`C07` + `D12`（350/350 × 3） |
| R4 (`AUDIT_REPORT_R4.md`) | **`213l`** | `wo/213l-wave2b-r4-leaf-consumers` | `580b2afe2c93f25394c6c57ae4b764aebb4b7c02` | `c22ca03acb34eb7c02625a8fcf27b07188a96152` | `R-213l` R1 `approve_with_notes` (0/0/5) | `E03` + `F06`/`F07`/`F09`/`F10` |
| R4 (`AUDIT_REPORT_R4.md`) | **`213k`** | `wo/213k-wave2b-r4-bridge-cards-commands` | `b2e531a3c024d284edc12e9d447d8951217dc497` | `5e69f552b3ca39503d280ac9663b10867e81b292` | `R-213k` R1 `approve_with_notes` (0/0/8) | `E01`/`E02`/`E04`~`E07` + `F09`/`F11`~`F15`（364/364 × 3） |
| R5 (`AUDIT_REPORT_R5.md`) | **`213m`** | `wo/213m-wave2b-r5-batch-closure` | `505028b44dfd3ec3afb54db106b4e1f4b3b3dfd9` | `5ee841f5934f667ca992554c7dc4676336bdd257` | `R-213m` R2 `approve_with_notes` (0/0/2) | `G01`~`G07` + `H08`~`H12`（369/369 × 3） |
| R6 (`AUDIT_REPORT_R6.md`) | **`213n`** | `wo/213n-wave2b-r6-final-closure` | `a77ce6c46f3c38c93e82de69d0e34d5c907a769c` | `44054bb01c7a9909808180558d26dad771061c5f` | `R-213n` R1 `approve_with_notes` (0/0/4) | `I01`~`I04` + `J09`~`J14`（372/372 × 3） |
| R7 (`AUDIT_REPORT_R7.md`) | **`213o`** | `wo/213o-wave2b-r7-final-closure` | `233bac6121e28adcc4410f5af83760fad975b775` | `c99df9320ada109b0add5c827f96ce51e46e3949` | `R-213o` R2 `approve_with_notes` (0/0/3) | `K01`~`K04` + `L09`~`L14` + 92/92 `PumpDriver` 锁覆盖（375/375 × 3） |
| R8 (`AUDIT_REPORT_R8.md`) | **`213p`** | `wo/213p-wave2b-r8-final-closure` | `2a7c1ad4741f8b5a3d470b0f4d113ec9fbeddd34` | `5d63d67bef7840b3b84d1046bf2a71f5cb27adf4` | `R-213p` R1 `approve_with_notes` (0/0/4) | **`M01`~`M06` + `N09`/`N11` 终态守恒闭环（380/380 × 3）** |

---

## 3. `213p` 合入后全量串行实证（`feat/nsh-migration @ 5d63d67b`）

- `rustfmt --edition 2024 --check`（全部 7 份修改 `.rs` 文件）：退出码 **0**
- `cargo check -p workbench-app-nsh --bins --tests --locked`（`CARGO_BUILD_JOBS=2`）：退出码 **0**，`workbench-app-nsh` **0 告警**（仅有既有的 3 条 `workbench-core` `Reg*` 告警）
- `cargo test -p workbench-app-nsh --locked`（多线程连续 3/3 轮）：
  - Round 1：**380 passed; 0 failed**
  - Round 2：**380 passed; 0 failed**
  - Round 3：**380 passed; 0 failed**
- `cargo tree -p workbench-app-nsh --locked --prefix none`（按纯 crate 名 `($_ -split '\s+')[0]` 去重）：**321 个唯一 crate**，**0 GPUI crate**，**0 QuickJS crate**
- 与 Wave 2C 三路待命分支 `git merge-tree --write-tree 5d63d67bef7840b3b84d1046bf2a71f5cb27adf4 <branch>` 预检：
  - `wo/214-feature-settings-shell` (`f9fb7479b40a3a5aa52350ee54a6721a44b9ed9e`)：退出码 **0**（零冲突）
  - `wo/215-feature-settings-extra` (`50695787f4619d0958068a3805baa837139578b8`)：退出码 **0**（零冲突）
  - `wo/216-feature-platform` (`64fb7fbfe0cd6afb845b5520597b364ccf854612`)：退出码 **0**（零冲突）

---

## 4. 已就绪待命的 Wave 2C 三路分支（尚未合入，跨机同步务必一并推送/拉取）

| 工单 | 分支名 | HEAD SHA | 独立复审状态 |
|---|---|---|---|
| `214` | `wo/214-feature-settings-shell` | `f9fb7479b40a3a5aa52350ee54a6721a44b9ed9e` | `R-214` R2 **`approve_with_notes`** |
| `215` | `wo/215-feature-settings-extra` | `50695787f4619d0958068a3805baa837139578b8` | `R-215` R2 **`approve_with_notes`** (0 P0 / 0 P1 / 4 P2) |
| `216` | `wo/216-feature-platform` | `64fb7fbfe0cd6afb845b5520597b364ccf854612` | `R-216` R1 **`approve_with_notes`** |

> **跨机 Git 同步提醒**：
> - 旧机推送：`git push origin feat/nsh-migration wo/214-feature-settings-shell wo/215-feature-settings-extra wo/216-feature-platform`
> - 新机拉取：`git fetch --progress origin feat/nsh-migration wo/214-feature-settings-shell:wo/214-feature-settings-shell wo/215-feature-settings-extra:wo/215-feature-settings-extra wo/216-feature-platform:wo/216-feature-platform && git checkout feat/nsh-migration && git pull --ff-only origin feat/nsh-migration`
> - 建议在新机创建共享验证槽 worktree（例如 `git worktree add --detach ../gpui-harness-workbench.worktrees/_verify_slot HEAD`），配合 `$env:CARGO_BUILD_JOBS = "2"` 与 `$env:CARGO_TARGET_DIR = "<主仓绝对路径>/target"` 秒级复用编译缓存。

---

## 5. 另一台电脑新会话接棒后的严格下一步顺序

1. **首步立即发起 `F-Wave2B` Round 9 增量阶段终审（GPT 6.3 Astra Ultra）**：
   - 跨机后旧会话 ID 不可复用，直接通过 `& $env:SB_CLI_PATH delegate start --harness codex --model office/cpa/gpt-6.3-astra --thinking ultra --request-id f-wave2b-r9 --watch true --prompt $prompt --format compact` 派发（**严禁传 `--watch-timeout-ms`**）。
   - 审阅增量区间：`c99df9320ada109b0add5c827f96ce51e46e3949..5d63d67bef7840b3b84d1046bf2a71f5cb27adf4`（第二父 `2a7c1ad4741f8b5a3d470b0f4d113ec9fbeddd34`），严格对照 `.workorders/F-Wave2B/AUDIT_REPORT_R8.md` 的 6 项 P1（`M01`~`M06`）、`N09`/`N11` 与 §八 放行前最小复验集（1~7），以及 `.workorders/213p/{DISPATCH.md,DELIVERY.json,REVIEW_R1.md}`，输出 `.workorders/F-Wave2B/AUDIT_REPORT_R9.md` 并给出 `Verdict: go | no-go`。
2. **若 `F-Wave2B` R9 仍有任何残余 P1**：按「拆最小互不冲突闭环单 → `agy / gemini-4-neon / high` 修 → 主监督 `S` 串行验证 → `pi / office/group/deepseek-flash / high` `R-*` 复审 → `--no-ff` 合入 → `F-Wave2B` 复审」闭环直至 `Verdict: go`。
3. **`F-Wave2B` 正式 `Verdict: go` 后立即推进 Wave 2C**：
   - 将 `wo/214-feature-settings-shell`（`f9fb7479`）、`wo/215-feature-settings-extra`（`50695787`）、`wo/216-feature-platform`（`64fb7fbf`）三路依次 `--no-ff` 合入 `feat/nsh-migration`；
   - 执行全量 `rustfmt --edition 2024 --check` + `cargo check -p workbench-app-nsh --bins --tests --locked`（`CARGO_BUILD_JOBS=2`，`workbench-app-nsh` 0 告警）+ 连续 3 轮多线程 `cargo test -p workbench-app-nsh --locked`（关注 `R-216` P2 #3 `SLOP_HOOK` 是否有并发竞争，如有则开小修单闭环）+ 0 GPUI / 0 QuickJS 校验；
   - 落盘 `.workorders/{214,215,216}/DELIVERY.json` 并更新 `BOARD.json`（状态置 `human_check`，绝不置 `done`），立即派发 **`F-Wave2C`（`codex / office/cpa/gpt-6.3-astra / ultra`）** 阶段终审直至 `Verdict: go`。
4. **`F-Wave2C` `Verdict: go` 后进入 Stage 3 收官**：
   - **`217`**：全量行为回归测试 + 40+ 静态守护（含 UI 字号 `>= 15px`、零逐 token 整树订阅、生产代码零禁用调用）+ M0 回放 / M1 内存 / 60 tok/s 流式压测 + 真窗冒烟（过 `R-217` + `F-*`）。
   - **`218`**：切换主二进制 `sb` 至 NSH，清退 `crates/app` 与 `third_party/gpui-pre`，同步多平台打包/CI 脚本，全 workspace 编译单测与 0 GPUI/QuickJS 终验（过 `R-218` + `F-Stage3` `go` → `human_check`）。

---

## 6. 不可突破铁律（必须 100% 原样继承）

- **主监督 `S` 零直改业务源码**（哪怕 1 行 Rust/脚本/CI 源码都不直改；只做规划/派工/只读核查/串行编译测试/合入/维护 `.workorders/`；注意 `.workorders/` 在 `.git/info/exclude` 中，入库台账需 `git add -f .workorders/...`）。
- **严格模型路由**：
  - 施工 / 修 Bug：`--harness agy --model gemini-4-neon --thinking high`
  - 单单复审 `R-*`：`--harness pi --model office/group/deepseek-flash --thinking high`
  - 阶段终审 `F-*` 与疑难 GPUI 取舍：**仅允许 `--harness codex --model office/cpa/gpt-6.3-astra --thinking ultra`**
- **CPU 保护铁律**：严禁任何子代理运行 `cargo` / `rustc`；仅主监督 `S` 串行设置 `$env:CARGO_BUILD_JOBS = "2"` 编译测试。
- **SB CLI 与安全铁律**：统一通过 `$env:SB_CLI_PATH` 派发与监听；本地委派一律 `--watch true` 且**严禁传 `--watch-timeout-ms`**；严禁打印任何 `SB_SESSION_TOKEN` / `WORKBENCH_SESSION_TOKEN`；PowerShell 传多行提示词请用单引号 here-string `@' ... '@`。
- **人工唯一结单门禁**：AI 双审通过一律进 `human_check`，绝不越权置 `done`。
