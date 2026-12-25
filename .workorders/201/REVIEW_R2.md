REVIEW 201 e96e25fb10bb58456249210c78d93ae5516c30a9 approve_with_notes

## 第 2 轮复审结论

**P1-1 已闭环**：Windows 上 `CoreRuntime` 的优雅关闭现在能真正执行，关闭路径的整条链路可静态验证。本轮只核验该修复与直接回归，未发现新的 P0/P1。

---

## P1-1 闭环核验（`git show e96e25f`）

1. **钩子注册位置正确，且挂载时不会 panic**：`crates/app-nsh/src/lib.rs:22-26` 在 `App()` 内调用 `on_app_quit(|| { let _ = shutdown_core(); async {} })`。`App()` 的调用点是 `nsh-core/src/core/components.rs:2440-2442` 的 `mount_root`：它先执行 `let _entered = self.components.runtime.enter();`，再调用 `root.element()`。因此组件体内的 `Owner::current()`、`graph()`、`ambient::executor()`（`expect("the core sets the executor")`）全部满足，不会在挂载期 panic；`cleanup(drop(subscription))` 在无 owner 时也只走 `on_cleanup` 的 `Err` 分支，不 panic。
2. **钩子确实在 `std::process::exit` 之前同步执行完**：退出链路为 `LocalEngine::quit()`（`nsh-engine/src/lib.rs:4950-4956`）→ `Core::start_quit()`（`nsh-core/src/core/components.rs:2687-2706`，其中 `caught(|| listener())` **同步**调用监听器）→ 本闭包在返回 `async {}` 之前已完成 `shutdown_core()`；随后 `Engine::drop`（`nsh-engine/src/lib.rs:3078-3103`）在 `host.shutdown` 之后执行无界的 `thread.join()`，因此 `nsh-platform-windows/src/app.rs:728` 的 `std::process::exit` 只能发生在拆解完成之后。`QUIT_TIMEOUT=200ms` 只约束异步 future，而本实现是同步完成，不受该上限截断。
3. **`shutdown_core()` 幂等，且不改变监听语义**：`runtime.rs:198-216` 首次调用会取走 `INITIAL_CORE_HANDOFF` 与 `BOOTSTRAP` 中的 `core`，执行 `shutdown_sync()`（撤销凭据 / 关闭控制管道服务端 / 发送 `UiCommand::Shutdown` / join worker），然后返回 `true`；重复调用时两者均为空，于是直接返回 `false`，不会阻塞。注册 app-quit 监听器不影响 quit-request 行为（`SetQuitOnRequest` 只由 `on_quit_request` 触发），也不改变窗口关闭策略。
4. **无死锁**：`shutdown_sync()` 在 nsh 引擎线程上 join CoreRuntime worker；worker 侧发出事件时走 `emit_event` → `EventSubscriptionRegistry::publish`（`crates/core/src/command/mod.rs:1079-1096`，发生背压时按滞后处理，不会阻塞等待消费方），并且 `workbench-core` 不依赖 nsh，不存在跨线程互等；`BOOTSTRAP` 的 `MutexGuard` 在 `shutdown_sync()` 之前已释放，不存在锁嵌套。
5. **`main.rs:64-66`** 保留 `let _ = shutdown_core();` 作为 Unix 或 `App` 未挂载就提前退出的兜底；钩子先跑过之后，这里调用即无操作，注释与实现一致。

## 直接回归核验

- **白名单**：本次提交只改动 `crates/app-nsh/src/{config,lib,main,runtime}.rs` 4 个文件；未触碰 `Cargo.toml` / `Cargo.lock` / `third_party/**` / `crates/app` / `crates/core`；`git status --porcelain` 为空。
- **弱断言修复**：`config.rs:559-568` 由近乎恒真的 `ends_with("workbench.db") || ends_with("workbench.db")` 改为分别断言 `file_name == "workbench.db"` 与父目录名 `== "gpui-harness-workbench"`（macOS 两个分支都落在该目录名下，跨平台成立）。
- **格式**：独立复跑 `rustfmt --check --edition 2024 crates/app-nsh/src/*.rs` → **exit=0**（上一轮的 5 处漂移全部消除）。
- **测试隔离与新增覆盖**：`runtime.rs:219-222` 的 `test_bootstrap_lock()` 被两个会改动进程级 `BOOTSTRAP` 的测试（`lib.rs` 的 bootstrap 测试与新增的 `runtime.rs` 测试）共同持有，从而消除并行测试竞争；新测试 `shutdown_core_is_idempotent_with_live_in_memory_runtime` 使用真实 `CoreRuntime::spawn_in_memory`（API 存在，`crates/core/src/command/mod.rs:747`）覆盖了 `is_running()` 由真变假、首次 `shutdown_core()==true`、`take_initial_core()` 只能取一次、重复调用返回 `false`、`bootstrap_snapshot()`/`shared_core()` 清空。
- 主监督实测 `cargo test -p workbench-app-nsh` 10/10 passed，与新增 1 个用例相符（上轮 9 个 + 本轮 1 个）。

---

## P2 提醒（不阻断，按需收口）

1. **返回值语义与文档精度**：`shutdown_core()` 的文档称“只有首次调用会 claim `CoreHandle` 并执行 `shutdown_sync`，后续调用返回 `false`”，但当 bootstrap 以 `core: None` 安装（M0 回放模式）时，**首次**调用也返回 `false`（状态仍已清除）。建议把文档改为“仅当确实 claim 到活跃 `CoreHandle` 时返回 `true`”；相应地，`lib.rs:166` 的 `assert!(!shutdown_core())` 实际断言的是 `core: None` 路径，建议加一行注释说明，避免被误读为幂等性断言。
2. **关闭动作现在位于 nsh 引擎线程**：`shutdown_core()` 同步阻塞在 `on_app_quit` 监听器体内（上界约为 `send_timeout(2s)` + `join`），超出 200ms 的 `QUIT_TIMEOUT` 预算。当前无实际风险（`Engine::drop` 的 `thread.join()` 无界），但 204/205 再注册 quit 监听器时会被串行排在其后，需要留意预算。
3. **提交信息**：本次提交已符合本仓 `fix(scope): 中文说明` 惯例；前两条 `wo(201): ...`（英文、非 Conventional 前缀）仍在历史里，合入前 squash 即可消除。
4. **上轮其余 P2 仍未变化，也不属于本轮修复范围**（按上一轮结论继续跟踪）：`LaunchConfig.backdrop` 只解析未应用；`shortcut_label` / `is_fullscreen_shortcut` 无生产调用方；持久化主题加载、`with_watchdog_config` + `SetWatchdogConfig`、`StopPeerServer` 三项启动契约差异归 204；`flume` 为 205 预留；`App()` 使用非响应式快照；未做 GUI 冒烟运行验证。

## 未验证范围

按红线未运行任何 `cargo` 命令，编译与测试结论引用主监督实测证据，本次仅以静态证据（上游源码链路、API 存在性、锁序分析）复核；未修改任何文件。
