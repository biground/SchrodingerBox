# F-Stage1 完整里程碑终审报告

| 审计项 | 结论 |
|---|---|
| Verdict | **block** |
| Checked Commit SHA | `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e` |
| 分支及范围 | `feat/nsh-migration`，201、202、203、204、205 合并后的实际行为与 206–216 共享文件边界 |
| 终审官 | F-Stage1，`codex / gpt-6.3-astra / ultra` |
| 审计日 | 2026-12-25 |
| 放行建议 | **暂缓从此 SHA 扇出 Wave 2A。** 未确认 P0。以下 8 组 P1 均涉及扇出后禁止功能单修改的共享文件，单次 ≤30 分钟微调无法覆盖。 |
| 证据边界 | 本次只读检查 Git 对象、源码、锁文件、上游定版源码和已有交付记录。未运行 Cargo、应用、GUI、测试或基准，未改源码、清单、锁文件或提交，仅写本报告。 |

**决定放行的关键证据**有四条。后台关闭主窗时会把托盘回调挂到即将销毁的窗口。现有输入意图没有完整的草稿写入路径，排队和普通发送走同一命令。搜索及尾页回包能改写错误的列表或活动会话。审批状态已变且行键不变时，行消费者收不到更新。即使 11 个目录从 Git 路径上完全分开，执行者也无法只靠改各自目录解决这些问题。先由 S 串行修正共享代码、冻结接口并复审新 SHA。

文中行号均对应本次目标版本。为避免与 200 中的 A 混淆，本报告使用下列路径缩写。

| 缩写 | 相对仓库根目录的路径 |
|---|---|
| N | `crates/app-nsh/src/` |
| G | `crates/app/src/`，现行 GPUI 行为对照 |
| K | `crates/core/src/`，只读契约 |
| W | `third_party/nsh/nsh-platform-windows/src/` |
| B、T | `third_party/nsh/nsh-base/src/`、其下 `text_view/` |
| C | `.workorders/nsh-upstream-ref/crates/nsh-core/src/`，核对上游 `ab16019f626539bd27e533b70adfb9a36e132335`，只作语义依据 |
| D | `.workorders/200/DECISION-MEMO.md`，尤其 125–142、155–166、170–243、245–361 行 |

## 一、A 项联合核验

| 范围 | 对合并结果的判断 |
|---|---|
| 201 启动与隔离 | 通过静态检查。独立 `sb-nsh` 启动 Rust Root，按 OS 选择平台。主订阅关闭，显式订阅在启动命令前建立，根取走一次。持久化主题、CLI 临时覆盖、backdrop、Watchdog 和禁用远端时的 StopPeerServer 已接入。首快照失败与启动状态见 F4、F6。 |
| 202 Windows | 原子插入、标题栏按钮、恢复时绘制、托盘菜单和 CJK 弹窗补丁均可定位。应用未打开双击选项，回调生命周期另有断点，见 F1。 |
| 203 TextView | 批注、双向映射、精确几何和表格包装器已导出。表格两个签名可以用薄适配衔接。207 与 210 还缺共同持有的消息宿主信息，见 F5。 |
| 204 Theme / 窗口 | 主题和偏好有落盘实现，平台打开入口、双窗及托盘描述可复用。字号、实际窗口状态、分域偏好写入、监控门控与退出流程未全部达标。 |
| 205 桥接 / 插槽 | 单订阅、按序分批、合流、尾刷、行级信号、11 个模块入口均已具备。回包归属、背压、退出、恢复及行更新有跨模块断点。现有首尾采样也不足以独立验收 60 tok/s。 |

### 1. 变更及依赖边界

- 相对 Stage 1 前基线 `45f594ac96f737bbb965667ce470257e9b14620e`，变更限于根 `Cargo.toml`、`Cargo.lock`、`crates/app-nsh/**`、`third_party/nsh/**`。对 `crates/{core,cli,relay,app}` 的 Git 差异均为空。经 Git 祖先关系核对，201–205 的交付头 `e96e25f`、`e0de562`、`28d18a5`、`50b7673`、`19b4d81` 均已包含在目标提交。
- 将两版 `Cargo.lock` 作为 TOML 读取，按包名、版本及来源解析依赖边，遍历含根节点、跨目标的可达包集合。旧 app、core、cli、relay 依次为 **820、232、233、131**，各自集合与基线相同。新 app-nsh 可达 **526** 个包，未检出 GPUI、QuickJS、rquickjs、nsh-js 或 libquickjs 包。旧应用仍保留 GPUI，符合 218 前双轨要求。由此可签署源码零侵入和锁图隔离，旧功能零回归仍须 217 运行验证。
- 证据为根 `Cargo.toml:26–30,50–57`、`Cargo.lock:4471,4496,4610,4629,4658,8904,8919`、`crates/app-nsh/Cargo.toml:11–28`、`N/main.rs:8–13,29–85`、`N/lib.rs:17–33`、`N/runtime.rs:161–186,201–209`、`N/bridge/ingress.rs:19–36,57–74`。现有 patch 只替换 base 与 Windows，图中只有一个 nsh-core。F8 说明 216 尚缺什么。
- 预审材料为 201/REVIEW_R2、202/REVIEW_R1、203/REVIEW_R2、204/REVIEW_R1、205/REVIEW_R3 及各自交付记录，另对照 200/DEEPSEEK-50FILE-AUDIT、205/DISPATCH 和路线图 73–92 行。既有记录中 201–205 分别为 10、8 项定向、273（另有 12 ignored）、32、57 项通过。它们仅证明各自记录的验证范围。本次新增判断基于合并后的调用顺序、生命周期和消费者要求。

### 2. 202、203 可复用部分

- Windows 的 `W/text_input.rs:2447–2468` 在可编辑且无组合输入时隔离撤销组。`N/window/mod.rs:511–536` 设置自绘控件，`W/shell.rs:957–962` 将最大化时的无边框状态纳入材质失效。`W/app_window.rs:922,1105,1157,1185–1190,1551` 核对尺寸、比例、链有效性和已显示帧，`W/gfx.rs:400,616,663`、`W/render.rs:2467,2508,3027,3068` 记录链与提交时序。托盘菜单 epoch、owner 和原子条目更新见 `W/chrome.rs:647–692,879–962,3219–3233`，触发分支见 `W/tray.rs:126–178,328–365`，弹窗见 `W/popup.rs:501–522`。这些源码能确认补丁存在，无法证明 Explorer 投递、透明恢复首帧和高 DPI 字形稳定。
- `B/lib.rs:261–269`、`T/view.rs:514,533–545`、`T/annotations.rs:798,840–864,870–935,956–984` 已提供实例级高亮、命中、映射、叶几何与 reveal。Markdown 构建须注入该实例，不能假定每种输入都有 SourceMap。`T/source_map.rs:798,946,1018,1096` 处理源字节和纯文本 UTF-16。外层列表复制坐标、业务原文到展示 Markdown 的变换仍由应用负责。
- `T/annotations.rs:94–121,858–859` 的 `Fn(Scroll, TableScrollContext) -> AnyElement` 和 `N/contracts/viewport.rs:13–35` 的 `fn(Scroll) -> Scroll` **不能直接赋值，可以组合**。207 创建同一 annotations 实例，210 在构建 TextView 前通过其 `on_table_scroll` 登记闭包，按块保留 `block_key/content_width/viewport_width/scroll_ref`，返回 `apply_table_viewport_hook(scroll).into_element()`。216 仅注册 Scroll 定制函数，未安装时恒等。不要改 203 签名或再套一层同轴 Scroll。
- `T/view.rs:1069,1216–1251,2540,2756,2816–2821,3048` 的常规表与流式网格均有包装路径。快速网格宽度可为空，按实测视口和滚动范围工作，保留并夹紧原横向偏移。流式工具放表外或完成后挂，完成前不新建批注。表格接口自身不构成阻断。

## 二、Must-Fix Before Wave 2A

P1 表示会导致用户操作错误、丢失未确认工作、功能不可达，或按 D §6.5 必须在扇出前由单一集成人确定的公共契约缺口。每组列出最小修复范围和复审条件。文件属于后续 S 修复范围，本次终审未执行修复。

### F1 · P1　后台关闭后托盘可能只剩图标，Windows 双击开关未开启

**证据。** `N/main.rs:77–85` 仅传标题、应用 ID、尺寸和外观。`W/app.rs:266,295,353` 的 `tray_double_click` 默认 false，`W/tray.rs:328–365` 因而走单击激活分支。204 的接收端丢失问题已由 `N/shell/mod.rs:220–235` 和 `N/bridge/pump.rs:864–895` 修掉。菜单 1001/1002/1003、主激活、恢复信号与重建时 focus 可追到 `N/window/tray.rs:137–167,209–255` 和 `N/shell/mod.rs:289–292`。

**故障路径。** 主窗关闭 → `N/shell/mod.rs:263–278` 置隐藏并在关闭回调内重新设托盘 → 窗口分支释放。`C/element/desktop.rs:745–763,789–799,842–877` 和 `C/element/builder.rs:39–62` 表明监听器在该分支 owner 下调用，`C/element/flow.rs:107–110,135–158` 在分支替换时 dispose。`C/element/desktop.rs:1973–1978,2005–2051` 明确写明图标存留且回调随 owner 失效，最新一次注册还会替换原根回调。另一路是隐藏时执行 1002，`N/bridge/dispatch.rs:656–677` 移除托盘但不打开主窗，参照 `G/main.rs:1198–1205`。现有 `N/bridge/mod.rs:502–535` 的信号断言无法证明 OS 回调仍可达。

**修复与复审。** 在 AppOptions 中仅 Windows 加 `#[cfg(target_os = "windows")] tray_double_click: true,`。由 App 根持有 sender，按后台模式、是否隐藏和退出状态的变化统一设托盘及退出模式。收回窗口关闭回调、dispatch、`N/bridge/reducer.rs:1404–1409` 和 `N/bridge/pump.rs:884` 的竞争性注册。隐藏时关后台且未显式退出，先恢复主窗或保证重建，再撤图标。S 先验证真实关窗后从菜单恢复、隐藏时关后台、Settings 开关和完全退出。Windows 左单击恢复 0 次、双击 1 次、键盘 1 次、右键只开菜单。若 v4 实测收不到双击，交 202 依据消息轨迹修，避免凭推测改协议。

### F2 · P1　208 无法按单写者约束编辑和发送同一份草稿

**证据。** `N/contracts/intent.rs:19–36,121–147,198–227` 有发送快照、引用和 BTW 入口，缺少正文编辑、增删批注及附件、远端新建目标的完整模型更新入口。`N/contracts/ports.rs:342–370` 的 emit 返回空，`N/bridge/dispatch.rs:289–352,376–393,617–646,742–745` 只给部分意图分发 handler。发送 SaveDraft 只能请求 Core 保存，`N/bridge/reducer.rs:331` 忽略保存回执。208 若只在自己的输入框里编辑，随后拖引用、插入 BTW 或退出时会从旧模型取文本。直接写公开的 model 违反 D:327–329。

- `N/bridge/dispatch.rs:376–379,782–863` 将 SendDraft 与 SteerOrQueue 合并立即提交，本地一律 User。远端无 thread_id 时生成空串，未走 `K/command/protocol.rs:693–701` 的 CreateRemoteThread。`N/bridge/reducer.rs:382–400,1052–1055` 对远端回执只置脏。对照 `G/layout/events.rs:1887–1918`，普通发送成功只清匹配版本，来自队列的回执不能清除新草稿。
- `K/model/mod.rs:3514–3542,5858,8512–8757` 已有应用需要的 owner、版本、引用、批注、图片、文件和条件清除方法。`K/model/composer.rs:565–604` 的草稿包含全部这些字段。发前必须明确文件如何按旧规则转入实际命令，不得因 SendDraftPayload 少一个字段而悄悄丢弃。

**修复与复审。** 205 在 intent、ports、dispatch、reducer 中定义有类型的编辑操作，按目标键和期望版本调用既有模型方法，返回新版本及保存、提交状态。切目标、隐藏和退出前按脏 owner 刷取保存。208 管输入局部状态与队列，保留排队、引导、实际提交来源及回执关联，远端新建须有 host 和 shared workspace，缺参或不支持的附件应保留并报错。队列触发需要归约时记录前后状态和是否用户停止，现有 `N/bridge/reducer.rs:672–709` 已读前态，可复用。参照 `G/layout/events.rs:1011–1056`。

**批注阻断必须先定接口。** 按 D:129 在 208→210/211 预留异步发前复查，请求和结果携带 owner、草稿版本、请求 ID、批注 ID 及原快照。普通消息缺页进入 NeedPage/Loading。Diff 在后台复核 root、path、组别、old/new、行号、base 和原行。失配锁存 stale 并保存，损坏、不可读、错 owner、无可用复查器的相关载荷禁止发送，保留完整草稿。只允许显式重绑或删除解除。编辑后旧结果作废，直接发送和队列出队都要复查。用“输入中文 → 拖引用 → BTW 插入 → 切会话 → 旧回执晚到”、远端新建、队列等候时磁盘变化验证。普通无批注发送不依赖 210/211 已实现。

### F3 · P1　未受理写入可被越过或丢弃，退出没有等待确认

**背压。** `N/bridge/dispatch.rs:74–128,149–222` 中 A 被拒后进入暂存，新到的 B 仍直接 try_send，队列恰好腾空时 B 可先入队。达到上限的写操作只留 kind 和提示并 continue，手动重试拿不到原载荷。重试循环内部的 blocked 仅保护这一批。`N/bridge/pump.rs:650–670,740–742,772–795` 两个存回 UiStore 的闭包又强持有该 UiStore。首次重试可能由窗口回调触发，`C/element/ambient.rs:1658–1685` 的 spawn 随当前 owner 清理，取消时尾部清槽代码未必执行。

**退出。** `N/bridge/dispatch.rs:233–285,680–685` 用 active_thread_id 取单份草稿，遗漏独立远端键和其他脏目标。try_send 成功后新线程 sleep 250 ms，调用侧随即 desktop::quit。`N/shell/mod.rs:238–249,272–284` 终止监听先释放行、返回空 future，背景隐藏分支不刷草稿。`C/element/quit.rs:29` 和 `C/element/desktop.rs:1252–1263,1285–1295` 指明终止回调只有共计 200 ms。更重要的是，`W/app.rs:696–735` Windows 正常运行路径直接 process::exit，无法依赖 `N/main.rs:90`。因此 R-205 的退出 P2 升级。这里确认的是缺少保存保证，未声称每次都会丢稿。

**修复与复审。**

1. 未受理写操作保留完整载荷并按因果顺序发送，后续相关写操作不得插队。耗尽后转可见待处理状态，允许按原载荷重试或取消，停止自动空转。Queued/Coalesced 只表示已受理，禁止重发未确认的一次性操作。断开时保留脏数据。重试任务由根启动，回调用 Weak 或显式解绑，退出清槽。
2. 正常关闭、菜单/快捷键退出和托盘完全退出共用一次异步收尾。用根的 quit request、可拦截关窗或受控退出模式先保活，封新业务命令、刷流、发送脏草稿，在泵存活时按 `K/command/protocol.rs:1044–1049` 的 draft_key、version、applied 等待匹配确认。250 ms 是草稿等待上限，超时或失败须显式处理且不得报已保存。后台隐藏只刷稿并继续消费。
3. 撤托盘，向 Core 请求结束，非 engine 路径执行 `N/runtime.rs:260–279` 的一次性 shutdown_sync 并回传完成，再终结窗口与应用。系统强退仅做限时兜底。确保退出 flush 不在仍借用 PumpDriver 时重入，释放行在最后一次发布之后。
4. 容量 1 下验证 A 被拒、B 后到、耗尽、手动恢复、实际执行顺序与次数。用有 Core 的本地/远端、延迟保存、未应用回执、未连接和重复退出回放，检查最终持久化版本与 worker 结束。`N/bridge/mod.rs:758–804` 只覆盖封口和内存尾刷。

### F4 · P1　搜索、历史页、选中回复与恢复命令没有统一归属

| 可构造的顺序 | 现有代码及后果 | S 要冻结的行为 |
|---|---|---|
| 206 搜索 A → 213 面板搜索 B → B 或已过期的 A 返回 | `N/bridge/reducer.rs:297–301` 无条件 apply_search_page。`K/model/mod.rs:6238–6301` 会改搜索集合、线程摘要及保留范围。 | 在归约前记录并核对消费域、query、inbox、页号和有效请求。面板结果只进面板，关闭或改词后丢旧页。沿用 `G/layout/events.rs:386–419`、`G/layout/palette.rs:27` 的 20 条面板约定，不能单靠页大小猜归属。 |
| 211 资料库和 207 同时取旧页，或 A 回退后用户已切至 B | `N/bridge/reducer.rs:256–317,928–962` 直接套用页面。回退也能产生 ThreadTailPageLoaded，见 `K/command/agy.rs:4605`。`K/model/mod.rs:6470–6532` 会驱逐其他缓存并写 active_thread_id。 | 记录最新选择意图，覆盖本地、远端、标签和跳页。归约前分流 inspector 与 transcript，非活动回退只更新摘要或标记重载，不抢焦点。对照 `G/layout/events.rs:297–306,329–375,420–454`。 |
| 同批 InitialStateLoaded(代 2) → Lagged(代 3) | `N/bridge/pump.rs:116–145,409–461,728–735` 先积累旧 hydrate/select，随后 ack 并发送新快照，最后仍发送旧命令。`N/bridge/mod.rs:1256–1277` 忽略返回的命令，只验最终阶段。 | 每项恢复请求携带本地代和目标，入队前、重试前都检查，新代作废旧请求。只过滤过期的恢复工作，不吞同批正常业务副作用。断言实际发出的完整序列。 |
| 恢复中从 A 切到 B，或快照/补页失败 | `N/bridge/recovery.rs:181–237,244–265,272–340,346–374` 捕获旧目标，收包时读当前代，任一非空目标也能 finish。错误只到 `N/bridge/reducer.rs:1350–1356` 的 Toast。缺失回执可持续隔离该域。 | 切换即时更新目标，先验归属再写模型，只有当前目标可结束隔离。错误、断连和超时有可见失败、有限重取及退出路径。恢复还要重取需要的审批、锚点、展开项目和设置数据。 |

**边界。** `K/command/dispatch.rs:1743–1778` 等路径没有通用请求号。仅在 UI 给响应贴当前代无法识别同型旧包。对无法区分的同型请求保持单飞，旧请求排清后按最新目标补取，保留未确认操作的待核验状态。D:300–306 要求仅在真实 Lagged 前缀处理完后 ack，正向跳号不得盲 ack。现有 `N/bridge/pump.rs:116–185,728–735` 的这两点应保留。

**启动。** `K/command/driver.rs:1113–1126` 的开库错误可能早于订阅，`K/control/subscription.rs:248–269` 的订阅持有 registry，不能只等通道关闭。`N/bridge/ingress.rs:57–74`、`N/bridge/pump.rs:636–641,678–695` 需一次性首快照超时，检查 is_running，存活时有界重取，已退出明确报启动失败。用首帧缺失、容量 1/2、连续两次 Lagged、目标改选、恢复错误和跨 host 同名 ID 验证。无需为本单修改 Core 或承诺任意断流的逐事件重放。

### F5 · P1　稳定行键下内容可能不刷新，207、209、210、211 缺少共同的消息身份

**可以直接从代码推出的反例。** 同一条审批从待处理变成已处理，`K/model/mod.rs:7242–7270,5651–5675` 原位改卡片并返回索引。`N/bridge/reducer.rs:439–455,1140–1166` 只判断 is_some 后请求重建键列表。`N/store/mod.rs:392–470` 和 `N/store/rows.rs:147–163` 对相同 keys 不通知，也没有该行 meta/content bump。严格只订阅行的 207/209 会保留旧按钮。当前外壳偶然整树刷新可能掩盖问题。`N/bridge/reducer.rs:988–1005,1368–1375` 对远端 interaction 更新也取不到 item_id。

- **行更新。** 用返回的索引取得真实 transcript item ID，精确发布 meta 或 content，不能把卡片 ID 当行 ID。同步处理 `N/bridge/reducer.rs:402–415,1010–1035` 的停止工具和同键权威页替换。对已挂载的同键变更行按版本或差异刷新。只有插入、删除和换序才改 keys。对照 `K/model/mod.rs:7200–7237`。
- **驻留边界。** `N/store/mod.rs:401–414` 只从 threads 找本地行，归档查看实际落在 `K/model/mod.rs:3475–3481,6511–6516` 的 viewing_archived_thread。应按展示目标取行。模型驱逐见 `K/model/mod.rs:4613–4648,6479`，同步回收旧列表和 RowSlot。`N/store/rows.rs:91–120` 的 bump 会为无人消费的历史行建槽，改为按访问建槽，保护正在流式输出及有效锚点。验证反复跨会话后槽数有界。
- **209 卡片。** `N/contracts/ports.rs:294–297` 只收 cx 与 card/item，`K/model/cards.rs:1151–1158` 的 InteractionCard 不带所属线程，`N/contracts/intent.rs:39–62` 提交却需要 host、shared workspace、thread、interaction。给 207 和 211 同一个带来源的卡片参数或等价的有类型局部上下文，209 只用卡片所属目标作答。验证查看 B 时批准 A、两台主机同 ID、重复点击只提交一次。
- **207→210 消息宿主。** `N/contracts/ports.rs:301–314` 只能为给定 thread/item 返回元素，Rail 只有 cx。`N/contracts/intent.rs:71–78,198–203` 与 `N/bridge/dispatch.rs:602–615` 的 reveal 缺远端来源。`N/shell/layout.rs:203–210,447–455`、`N/shell/overlays.rs:34–40`、`N/features/message_extras/mod.rs:52–58` 已有 Rail 和灯箱挂点，尚无从行到这些挂点的定位和打开协议。**207 开工前**约定 RowKey、正文版本、同一 TextViewAnnotations、外层选区端点及复制坐标映射、列表可见区与加载/展开/定位、灯箱来源和归还焦点、请求 ID 与取消。可通过具名参数或 `C/element/reactive.rs:1445–1459` 的作用域上下文实现，跨兄弟节点的共享句柄须放在共同上层。只返回一个相邻元素不能配置已建成的 TextView。
- **复审。** 仅观察目标行时审批按钮立即失效，其他行无刷新。替换同 ID 页、查看归档、跨页选中、反选、回收后跳回、用户滚动取消及跨 host 同 ID 均有确定结果。分别用空 209/210 和实际替身接入 207，父文件不再变化。

### F6 · P1　会话恢复、双窗偏好和设置生命周期未闭合

**会话与偏好。** `N/shell/mod.rs:163–170` 在真实数据库路径用 empty_state 再手置 persistence_backed。按 `K/model/mod.rs:2581–2591,2671` 应直接使用 empty_for_persistence，避免等待或开库失败时显示演示数据。启动命令见 `N/bridge/ingress.rs:42–74`。对照 `G/layout/mod.rs:1561–1594`，对已配置的引擎默认值、归档列表、活动标签和首个内存样本补齐适用的同步或明确定义按需触发入口。

- `N/bridge/reducer.rs:186–212` 在首屏后立即裁剪，hydrate 后只再次裁剪。例子是持久化标签 A 位于首屏外，第一次 reconcile 删除 A，hydrate 返回 A 后内存 tabs 已无 A。`N/shell/session_tabs.rs:50–89,93–104` 不会自动补回。创建、选择、远端打开在 `N/bridge/reducer.rs:238–275,928–952` 仅 open_tab，和 `N/bridge/dispatch.rs:529–555` 的关闭/撤销写回不对称。
- S 应在首屏前按现有偏好同步 `K/model/mod.rs:6039–6080` 的本地固定、远端固定和标签保留集合。待必要补页成功再统一校准 tabs，按 `N/theme/preferences.rs:2306–2351` 写回打开、活动、顺序、关闭、恢复及归档/撤权清理。同样处理首次提交建会话和重连，区分“未加载”和“已删除”。不要在恢复期间把空页写回磁盘。
- `N/bridge/dispatch.rs:636–655` 将整份 UI 偏好覆盖权威副本并总是发送 Watchdog 配置。若设置表单保留旧副本，保存外观可覆盖主窗刚开的标签、未读或宽度。基于最新值做字段级变更，批量发布新快照并按变化调用已有专用 setter/副作用。`N/theme/tokens.rs:1002–1118` 的主题全局修订和 `N/store/signals.rs:57` 的 theme_mode 要有同一更新来源。现有 current_theme 可订阅全局修订，单独读后者会过时。

**设置窗口。** `N/shell/mod.rs:311–338` 已有独立 Normal 非模态窗及 Settings scope。`N/contracts/ports.rs:265–290,323–326`、`N/features/settings_shell/mod.rs:17–26` 已把 Peers、Usage、Monitor 交给 215，不必再改父路由。缺的是 `N/bridge/dispatch.rs:417–438` 把 Spawn、Coalesced 和 FocusAndSwitch 全当作信号写入，实际打开前即 finish_open(true,true)，没有保存 Settings 的 current_window。已有最小化设置窗再次打开相同页时信号可完全不变。由窗口 content 确认挂载/失败，保留可见 WindowRef，重复请求只切页、restore/show/focus，含程序性关闭在内的清理释放引用、计时器和协调器状态。`N/shell/mod.rs:346–368` 对 Esc、mod+w 只看共享 IME，给 214 预留窗口内优先处理子弹层、输入组合和未完成操作的路径，见 `G/settings/mod.rs:3661–3720`。214/215 应使用传入的 Settings scope，不能在根 install 时假定已进入设置窗。

**轮询与静止。** `N/bridge/dispatch.rs:48` 只给 SampleMemoryTelemetry 分类，当前没有生产采样发起点。`N/bridge/reducer.rs:561–580` 即使显示摘要相同也无条件置 monitor/settings 脏。S 固定窗口活动和自动化标志、按展示数据变化发布的通道、顶栏采样及可见消费者的共享边界。215 可独立实现页面计时器，无需往泵里增加周期轮询。按 `G/layout/mod.rs:98–101,2147–2195,3057–3060,3122,3217–3246` 和 `G/settings/mod.rs:70–123` 区分以下需求。

| 消费者 | 周期与停止条件 |
|---|---|
| 主窗顶栏 | 5 s 本地采样，主窗活动、摘要可见且运行监控未接管。隐藏、非活动、单次自动化不做展示采样。 |
| Settings Monitor | 用户主动启用且开窗、位于 Monitor 才按 5 s 请求，切走重置开关，关窗或 owner 释放取消。重开无重复任务。 |
| 运行监控 / 已展开远端 | 按各自可见性分别约 2 s / 2.5 s。关闭展示任务时保留必要后台同步。 |

**复审。** 在设置页编辑期间从主窗增删标签再提交，重启和再次 InitialStateLoaded 后检查顺序、活动项、置顶、未读和主题。最小化 Settings 重复打开同一页必须聚焦。相同样本不刷新静态页面，关窗无挂起展示任务。

### F7 · P1　父壳布局、子树寿命与模态优先级不一致

1. **可达性。** `N/window/mod.rs:30–33` 允许宽 640。`K/layout.rs:32,484–489` 在小于 760 时只看 active_drawer。`N/bridge/dispatch.rs:394–415,460–466` 只写 user_open 和信号，导致 640–759 区间 OpenRightRoute 已把信号置真，`N/shell/layout.rs:197–210` 仍不挂 211/212。另一端 `N/store/mod.rs:278–305` 的 None 映射为信号 false，`K/layout.rs:58,551–562,672–685` 的默认值却允许宽 ≥1200 自动展示。`N/shell/layout.rs:102–109` 的 1560 且有 pending 条件没有生产调用。`N/config.rs:173–176` 的初始 tab 也没有进入 `N/runtime.rs:32–44`。
2. **修复。** 在真实 viewport 和空态上驱动 `K/layout.rs:785–803` 的 ensure_right_panel_visible、close_right_panel，统一实际可见性、路由、F6 与 Esc。无覆盖时初始关闭，在数据就绪后只做一次 1560/pending 判断。CLI 与用户选择优先。保留 `N/shell/layout.rs:36–96` 的 1280 停靠转换、440 抽屉、56 rail、784 内容预算及停靠夹紧。核对 640/759/760/1199/1200/1279/1280/1559/1560 和用户关栏后缩放，补齐窄屏侧栏入口。
3. **子树寿命。** `N/shell/layout.rs:183–210,401–471` 的同一个 dynamic 读布局并直接调用顶栏和所有主槽。`N/shell/topbar.rs:26–39`、`N/store/selectors.rs:148–151` 又读 sidebar_rev、workspace_rev、偏好、内存和更新提示。`C/element/flow.rs:107–133` 为每次 dynamic 运行创建独立 owner，旧 owner 由 cleanup 释放。无关摘要变化也能让同层创建的输入、几何、计时器失去原 owner。将顶栏和各槽拆到稳定宿主，尺寸用局部绑定，只有真实开关/路由变化才换对应子树。不能据此静态断言每次都会失去原生焦点，需用 owner 计数和输入组合验证。
4. **模态。** `N/shell/overlays.rs:23–76` 将命令、灯箱和 Toast 放在普通 view 内，外层为列布局末子节点。没有明确全窗覆盖或空层穿透约定。为 210/213 约定独立全窗宿主或原生 modal，空层不挡点击，打开时屏蔽背景滚动及全局动作。`N/store/mod.rs:170–223`、`N/shell/shortcuts.rs:13–25`、`N/shell/esc_stack.rs:30–52,156–171` 与 `N/shell/mod.rs:560–605` 的 F6、快捷键和 Esc 看到的阻断集合不同。灯箱与 Scratchpad 冲突层进入 F6 守卫却未进入通用守卫和 Esc 输入，导入也缺 Esc 处理。统一窗口内顶层 modal、IME、菜单、抽屉和选区的消费顺序，关闭后还焦点，F6 用实际可见区域且必须有真实 focus 消费点。
5. **共享字号。** `N/theme/tokens.rs:29–33` 的最小字号助手不能拦住直接写 px。静态可定位 11 处低于 15 的直接调用，`N/shell/topbar.rs:140,169,193,214,245,274,293,376,388`、`N/window/mod.rs:654`、`N/features/sidebar/mod.rs:38`。S 在冻结公共文件时按字号令牌修前十处并复算标题预算，206 替换最后的占位行。表示图标时用图形或明确合规字体。参照 `G/theme/mod.rs:5177–5266`，UI 正文下限 15 DIP，行内代码按独立 13 DIP 规则。217 负责守护全量扫描，不能留给 217 回改已冻结标题栏。

**复审。** 在中文输入组合、长消息滚动、按压拖动期间分别更新顶栏、侧栏、设置样本。验证输入 owner 稳定、焦点和选区不丢、无背景滚动、一次 Esc 只关闭最上层。分隔条实机捕获细节另见第五节。

### F8 · P1　平台源码所有权与可观测接口还不能冻结

**216 白名单。** D:210,327,345 要求预置同源 C、Windows、Linux、macOS。根 `Cargo.toml:55–57` 和 `Cargo.lock:4496,4610,4629` 显示当前 core、Linux、macOS 来自 git，仓库没有可独占修改的相应 vendor 路径。S 在分支前按相同 rev、feature、许可证及来源记录串行接入三者、统一更新 patch 与锁图，复查唯一 nsh-core 类型实例和无 GPUI/QuickJS。不要让 216 编辑 Cargo 缓存、上游参考目录或自行更改锁文件。

- S 列明 `third_party/nsh/nsh-core/src/{input,props,ops,core/props,element/host,drag,core/drag}.rs` 及 `third_party/nsh/nsh-platform-{windows,linux,macos}/src/input.rs`，另列实际存在的打包脚本与 CI 独占路径。仅有证据需要时，Windows 绘制标记由 202 先接，216 只增列 Linux/macOS 对应绘制文件。核对 208 用量的本地时间实现（`G/composer/usage_bar.rs:1081–1160`、`crates/app/Cargo.toml:26–36`）和 214 版本源（`G/settings/updater.rs:10` 的 SB_APP_VERSION 来自 `crates/app/build.rs:5–12`，app-nsh 无同等构建脚本）。优先复用已有 API，确需直接依赖或构建入口就由 S 现在确定。不能依赖传递包自动可用，也不要把 GPUI build.rs 整份迁过来。
- **预测与呈现。** `N/contracts/viewport.rs:37–70` 有 GhostPresentKey 和回调，未找到实际绘制成功后的调用。`W/render.rs:2472–2508,3032–3060` 未带该令牌。`C/element/ambient.rs:1883–1888,1917–1930` 的 after_render、next_frame 均不能单独证明已显示。先冻结从 208 可见裁剪结果到窗口帧、成功显示后回 engine 的传递约定，允许先以宿主真实帧验证标准路径。若无法保证首帧前不吃 Tab，落实 D:160 的条件补丁和路径白名单。未验证时不能把候选存在当 painted，不应无条件扩大 vendor。
- **217 采样。** `N/bridge/pump.rs:109,467–598` 在批处理开始才记录 enqueued_at，强制 flush 和静默尾刷绕过采样。`N/contracts/viewport.rs:72–124` 限 2048 条，按 through_seq 回填，未发现生产 mark_render_latency_presented 调用。必须统一普通、边界和尾刷的序号覆盖及最早时间，区分接收、归约、绘制、对应窗口实际 Present。由受控回放生产者记录真实入队时刻并按 seq 对齐，无法取得时只报接收后延迟。按窗口与可见内容关联，避免 Settings 或旧帧代签。在 217 长跑中持续导出或流式汇总，报告未采到和丢弃数，不能只取末尾 2048 条。**本轮要修接口和接线，实测数值留 217。**
- **预算。** `N/bridge/pump.rs:678–755` 的 128 帧或约 2 ms 只量到收集阶段，随后整批 apply。D:290 要求包括应用时间。分段归约并将尚未处理的帧留在本地 FIFO 最前，预算耗尽主动让出，隐藏时仍能工作。不得在 ack 前遗失已取前缀。复审时提供慢 reducer、单 token 后静默、final upsert 与两窗交错的采样和顺序证据。

## 三、B 项 Stage-2 Wave 2A–2C Guidance

### 1. 观察者、灰字和消息定位的直接答复

**206、207、208 均无需订阅原始 token。** `N/bridge/pump.rs:253–395` 将本地与远端的正文、推理（区分 summary）、工具增量交给 coalescer。`N/bridge/stream.rs:14–20,138–191,343–358` 为本地 16 ms / 256 B、远端 16 ms / 4096 B 并隔离来源。遇异类先刷，`N/bridge/pump.rs:797–853` 为静默尾段设一次计时。空闲等待 recv_async。非驻留行按 `N/bridge/reducer.rs:62–145` 发出需要补页的状态。应保留这条路径。

- **206** 读取 sidebar、peers、active、偏好和专用摘要。`N/store/selectors.rs:204–211` 当前摘要仅有数量和工作区，允许在本域按修订取只读的树数据。现有 `N/store/signals.rs:75–89,111–123` 足以驱动基础展示。需要一次性响应时再登记非流事件。
- **207** 用每会话有序 keys 和挂载行的 content_rev/meta_rev，配合 prompt_rail_rev、needs_page_reload_rev。新增消息计数只随新 key 增长，离尾追加只标尾部变化。F5 修复前不要通过监听整个 sidebar/workspace 掩盖漏刷。
- **208** 需要有序的预测生命周期回执。`N/bridge/reducer.rs:159,1322–1343,1363–1365,1414–1415` 与 `N/bridge/pump.rs:207–235` 表明非合流事件复制后按序通知，回调读到的是整批提交后的模型。一批多次 NextPromptsReady 只剩一份最终快照。用 register_event_observer 逐一消费事件本身，按 `G/composer/prediction.rs:87–161` 处理提交、选择、截断、停止、归档和候选轮次。需要前态的排队决策由 F2 的归约结果驱动。禁止二次订阅、用最后一个 Signal 代替事件队列，或为每个 token 广播整份 CoreEvent。注册一次，避免闭包反持整份 FeatureCtx 形成循环。

**208 能在自身子树实现多行预览和原子插入，完整发送与可见帧保证依赖 F2、F8。** `C/element/host.rs:951–983` 有 selection、caret、composition 事件，实际插入 API 位于 `C/element/element_ref.rs:579–586`。同一裁剪区内放非命中预览，按真实字体、字素和可见行测量。正文末端按 UTF-16 核对，文本前缀验证后才切 UTF-8。仅 owner、版本、候选轮次、选区、布局代、焦点和已画出键都吻合才接管 Tab。先使键失效，再一次插入完整后缀，on_change 回写，不能插省略号。预检长度，避免 `W/text_input.rs:2454–2459` 的 fit 造成部分采纳。组合输入、菜单、遮挡和失焦撤销绑定，IME 优先，多个可见候选才接上下键。按 D:164–168 用条件化窗口绑定，验一次撤销/重做、未绘制不吞 Tab、中英 emoji、多行与 125%/150% DPI。

**207、210 分工。** 207 管消息与虚拟列表、R 原文到 D 展示 Markdown 变换、外层 selectable 复制坐标 V 与纯文本 UTF-16 P 的端点表。210 通过 F5 提供的同一实例管理 D↔P、批注与灯箱。起点 Downstream、终点 Upstream，反选归一，跨消息分段，重复歧义拒绝保存。验证 `A😀中` 源边界 0/1/5/8 对应 0/1/3/4，`**中**` 字节 2..5 对应 0..1。缺页先取页、展开和挂载，再 reveal_precise，表格先横滚，按扣除顶栏及输入坞的可见区居中，至多重测校正一次。新请求、滚动、换会话取消，回收的 ref 不可复用。按照 D:127–142，气泡误差 ≤1 DIP，非边界中心误差 ≤2 DIP，失效时不得跳第零字。

### 2. 逐单接口与授权矩阵

以下 11 行均在 **F1–F8 通过后**执行。可写子树均相对 `N/features/`，另仅 216 有 F8 白名单。当前 `N/features/mod.rs:7–55` 已声明全部模块、构建 ports 并安装，platform 首装。占位实现本身符合本阶段分工，不据此判缺陷。

| 波次 / 工单 | 独占子树 | 接入方式、前置及最小验收 |
|---|---|---|
| 2A · 206 | `sidebar/**` | 依赖 F4、F6、F7。四级委派树、多活 B4 和 Peer 摘要按域更新。经 SelectThread 与受控搜索发意图。只从 `N/contracts/drag.rs:13–43` 创建 thread_drag_value。用 4 类来源到 208 两个落点验证点击、取消、去重和目标切换。 |
| 2A · 207 | `transcript/**` | 依赖 F4、F5、F7。稳定键虚拟行持有消息 ref，预接 cards、extras 和 Rail。过程/工具、Watch、回退重跑、thread:// 跳转均按目标核对。首版就保留跨页、原文映射、选区和焦点通路，210 不改此目录。 |
| 2A · 208 | `composer/**` | 依赖 F2、F3、F7、F8。灰字按上节，/ 和 @ 优先。空态与底坞 drop 时重新读取可写 owner，按类型 downcast，只有新引用才保存。外部文件走文件事件。覆盖附件、用量、队列、执行计划、重试和切目标。等 210/211 实现前，用复查替身验证拒发。 |
| 2A · 209 | `cards/**` | 依赖 F3、F5。实现 CardRenderPort 两个入口。审批、问答含多问、Myers Diff、计划用卡片身份。提交回执前阻止误重复，错误可恢复。告警去重借用 204 Toast，不能再挂全局 Toast 层。 |
| 2B · 210 | `message_extras/**` | 依赖 F2、F5、F7。实现 MessageExtrasPort、RailSlotPort 与批注复查。表格复用原横滚及可见滚动条，表格灯箱分轴。图片全屏拦截滚轮，Shift+纵轮按原 dy 缩放，纯横轮只拦截。Rail 在有锚、viewport ≥820、main ≥480 时启用，固定命中带、右端 ScaleX、减少动态时直接定位，离屏无持续 RAF。 |
| 2B · 211 | `workspace/**` | 依赖 F2、F4、F5、F7。按 RightPanelRoute 进入 Review、Files、Session、Scratchpad。复用 209 跨会话审批和 212 面板，隔离只读对照与资料库分页。Diff 复查可在检查器关闭时运行。缩略图、HTML 快照、Git 和文件读取放后台，绑定请求和版本。 |
| 2B · 212 | `auxiliary/**` | 依赖 F2、F7。`N/features/workspace/mod.rs:23–25` 已消费 AuxSlotPort。`N/bridge/reducer.rs:1276–1315` 以 request_id 维护 BTW，另验 thread 和完成态。Scratchpad 保留独立草稿与冲突处理，经绑定目标的意图插回，不能误插入切换后的会话。 |
| 2B · 213 | `commands/**` | 依赖 F4、F7。`N/contracts/ports.rs:128–159` 是静态命令元数据，执行走具名意图，动态域按请求构建。使用现有 Ctrl+K、OpenPalette、导入开关和扫描/导入回执，不另绑根快捷键。面板关闭、旧搜索晚到、导入失败与 Esc 逐层返回要验。 |
| 2C · 214 | `settings_shell/**` | 依赖 F1、F6、F7、F8。保留现有 215 转发。外观、引擎、工作区、归档、后台和自动更新按最新偏好字段变更。校准版本源、持久化失败提示与重试。打开背景中的已有窗只切页并聚焦。 |
| 2C · 215 | `settings_extra/**` | 依赖 F6。提供 Peers、QR 配对、授权、Usage、Monitor 工厂，按页持有倒计时和 live 任务，按 peers/usage/monitor 修订更新。关窗清展示任务，后台协议状态留在根。一份 UI 订阅。 |
| 2C · 216 | `platform/**` | 依赖 F8。`N/features/platform/mod.rs:10` 注册横滚和拖动钩子，保持其他控件默认值。按白名单处理三端命中、GTK4、macOS、打包与 CI。条件绘制回执按证据启用。不得改 208/210、公共导出、清单或锁。 |

### 3. 零冲突能证明到哪里

本次核对到 11 个实际目录，各自含 mod.rs。按上述目录作为前缀比较，**计划路径 55 对交集为空**。没有 11 份已完成的 Stage 2 分支差异可供验收，不能给出实际 55 对零冲突的证明。当前 216 路径缺失和 F2/F5 共享类型空缺已经足以否决直接扇出。

S 修复后公布一个冻结提交、公共文件散列、依赖清单和白名单。各工单用该基线独立验证，后波需要前波实装时由 S 明确已集成的前置提交并复核公共文件散列。锁定 `N/{lib,main,runtime,config}.rs`、`N/{contracts,store,bridge,shell,theme,window}/**`、`N/platform_open.rs`、`N/features/mod.rs`、所有父模块、导出、清单、锁及白名单外 vendor。每单枚举相对基线的新增、删除、修改、重命名前后和未跟踪路径，统一分隔符、大小写与路径规范后核对白名单子集及 55 对交集。分别替换 206/208、207/209/210、211/212、214/215 的空实现，证明无隐式互改。合并和验证由 S 串行负责。

## 四、C 项 95%–97% 视觉与交互底座

**结论为具备可复用的视觉基础，尚无依据签署 95%–97% 实测还原度。** 当前仍有占位内容，窗口控件状态、字体、窄屏路由和输入生命周期可直接影响高频操作。D:5,361 要求以真实场景验证，不能把局部工程估计平均成总分。

| 核查面 | 证据、偏差和验收重点 |
|---|---|
| 主题、偏好与持久化 | `N/theme/preferences.rs:620–671,1275–1439,1443–1662` 与 `G/theme/mod.rs:720–771` 对照，UiPreferences 实有 **35 个具名字段**，名称和顺序一致，默认值及编解码逻辑相符。按 to_conf_string 里不同的键名字面量统计为 **43 个**，含按引擎展开及条件键，不计重复行。任务书“45+ 字段”没有同口径源码证据，不能按此宣称通过，也未据此认定漏迁字段。主题模式另存。`N/theme/preferences.rs:1786–1812,1851–1909,2023–2049` 先临时文件替换，失败可退到直接写入，全程原子性无保证。214 要展示未落盘状态、允许重试。 |
| 主题令牌与动效 | `N/theme/tokens.rs:138–216,991–1045,1086–1109`、`N/theme/focus.rs:13–23,118`、`N/theme/motion.rs:22–35,484,541–615` 已有色板、圆角、焦点、减弱动态和 B4。206/208/210 用已有令牌，离屏和静止停动画。current_theme_untracked 通过 effective_reduce_motion 仍可能跟踪系统值，属于小范围订阅风险。 |
| 平台材质 | D:170–190 明确批准 GTK4 磨砂色替代，Dock、Palette、Monitor、Drawer 深/浅 alpha 依次为 .92/.94、.94/.96、.94/.96、.93/.95，blur=None，禁透明为实色。仅此类面板原估计 90%–94%。不新增 Dual Kawase。`N/window/mod.rs:116–138,179–193` 的 GTK4 · Backdrop 诊断和 CSD 选择需按真实路径校准。`N/shell/layout.rs:234–245` 的抽屉直接使用 panel 背景，S 应确保冻结前能消费 Drawer 令牌，216 只调平台实现。 |
| 窗口与交互 | `N/window/mod.rs:30–37,511–536,571–599` 有 44 DIP 顶栏、46 DIP 控件，自绘与系统控件互斥。`N/shell/topbar.rs:156,297–299,375–376` 的拖动区已接，但激活/最大化传常量，标签显示原始 key。应绑定当前窗状态、解析可读标题并保留 ID 作键。分隔条规范见 `N/shell/splitter.rs:26–30`。应核验输入坞悬浮时正文底部留白、Rail 位置、标题缩退和触达区。 |
| Toast 与平台打开 | `N/theme/toast.rs:13–19,143–175,202–229,322–356` 有去重、时长、56/92 顶偏移和 action。`N/shell/overlays.rs:40–65` 要求文本按钮和类型动作同时存在，背压路径 `N/bridge/dispatch.rs:99–112` 只设后者，且 prune_expired 未见生产调用。F3 需确保可重试，展示层用到期时间和序号保护单次定时器，续期不误删。统一打开入口 `N/platform_open.rs:211–233,280–316,511–532,571–585,693` 与 `N/bridge/dispatch.rs:721–740` 可复用，211/214 不另写系统命令层。 |

## 五、D 项残余分诊

### 必须随共享文件修复

- R-202 双击开关及 R-204 托盘生存期归 F1。R-205 的 250 ms 退出、旧代命令、开标签不回写分别归 F3、F4、F6。它们有跨模块可达的失败路径。真实数据是否已丢失、某台机器是否已出现焦点丢失没有运行证据。
- R-205 关于原始增量观察的 P2 采用第三节的消费者约定即可，不补逐 token 广播。重试 hook 生存期归 F3。对 217 必需的时间戳和序号覆盖归 F8。R-201 的启动主题、backdrop、Watchdog 和 flume 预留已接好。shutdown_core 返回 false 也可能表示根本没有活跃 Core，验证要区分无 DB 与真实 worker。
- `third_party/nsh/nsh-base/Cargo.toml:90` 和 `third_party/nsh/nsh-platform-windows/Cargo.toml:163` 各有独立 workspace。本次未见其下独立 Cargo.lock。后续 S 每次独立验证后检查 vendor 未跟踪文件及 target，避免误收生成锁，不删除来源不明的本地文件。无需为这个风险扩大功能单权限。

### 可选的一次集中微调，合计上限 30 分钟

只在 P1 串行修复后、正式冻结前由 S 做一次。下面的时间是工作预算，未实测。不把它当成解除 block 的充分条件。

| 预算 | 精确文件 | 限定改动 |
|---|---|---|
| 10 分钟 | `N/shell/mod.rs:574–588`、`N/shell/shortcuts.rs:226–252` | 无可用选区或有遮挡时撤掉 q/a/b 绑定，有效时才消费。保持输入框编辑和原生复制。`C/keymap.rs:490–495,813–824` 的 Auto 已保护通常的输入场景，空回调仍可吞非输入区按键。 |
| 10 分钟 | `N/shell/topbar.rs:297–299,369–388`、`N/window/mod.rs:583–599` | 传真实激活/最大化状态，标题从会话解析，稳定 key 不变。保持 window_control 单一执行路径。 |
| 5 分钟 | `N/window/mod.rs:116–138`、`N/shell/layout.rs:234–245` | GTK4 诊断反映实际 tint/opaque，抽屉只消费一份既有材质，不新增渲染链。 |
| 5 分钟 | `third_party/nsh/README.md:26–27`、`N/runtime.rs:260–279` | 修正 202/203 仍标为待落地的记录，以及无 Core 时 shutdown_core 返回值说明。 |

### Deferred to 216 / 217

**216 平台与适配**

- 只对标记的表格视口做 Shift 换轴一次、横轴等量优先、无溢出 Pass、有溢出到边缘 ConsumeEdge、纵轴占优回父级。验证精密/离散、惯性、换窗和嵌套输入。图片灯箱与表格灯箱按第三节分开。仅会话 DragValue 设置 6 DIP，未装钩子时上游仍用 4 DIP，不能在 drop 后补判。测 3.9/4/5.9/6/7 DIP，其他拖动保持原行为。
- GTK4 Wayland/X11、CSD、暗浅与不透明、分数缩放、无 GPU，正文对比度 ≥4.5:1，面板几何差 ≤1 DIP，额外截图/下载/专用 tick 为 0。macOS 校对目录、快捷键、Dock 与 DesktopCoupled 最后关窗行为。`N/window/mod.rs:63–75` 的 Platform 在 macOS 可留驻，205 的显式退出路径须一并验证。补 Linux/macOS 编译、平台打开和 CI 打包预适配。需动已冻结壳时由 S 在 F8 先留安装点。
- 条件性补齐非 Windows 绘制回执，跨平台输入撤销联测。全屏 F11、Cmd+Ctrl+F 及系统退出键走框架保留路径，见 `C/keymap.rs:453–469`、`C/element/ambient.rs:2131–2133`，重复注册会 panic。

**217 整体验收，实测失败由原文件所有者经 S 收口**

1. **流与故障。** `N/bridge/mod.rs:200–318` 的既有对照是 1101 事件、模拟步长 4 ms。按 D:353–357 实跑 60/s × 120 s，7200 个有效增量交错两会话、跨 host 同 ID、中文/emoji、推理、工具、审批和终帧。同步逐事件基准对照字节、顺序、状态、副作用次数，正常 gap/lagged 均零。记录设备与刷新率，60 Hz 可见帧建议 p95 ≤50 ms、p99 ≤100 ms。再做容量 1/2、再次溢出、重连、快照失败、命令满和最后一个 token 静默。快照对齐不代表缺失事件逐条重放。
2. **窗与静止。** Settings 开关 50 次、后台全隐藏 30 s 后恢复，确认一条订阅、快捷键一次只执行一次。`C/element/ambient.rs:2134–2170` 按 owner 注销，重复注册目前是待验证风险。静置 30 s，区分系统曝光、光标与真实样本变化，桥接引发的 RAF、周期接收轮询、脏提交和重绘增量均为 0。核验退出后 owner、任务、托盘、订阅与 worker 回收。
3. **Windows。** 补最大化与系统按钮、Snap、透明窗口最小化/恢复 100 次、prepared_size 在不可绘制时被 take 的重绘影响、Explorer 重启、菜单更新中切换 owner、CJK 弹窗与高 DPI 帧录像。R-202 记录的第二次 EM_STOPGROUPTYPING 为预防性边界，保留已测行为，三端复核“输入 A → 采纳多行 → 输入 B”逐步撤销和重做。F1 的基本关窗恢复和关闭后台不可等到这轮。
4. **分隔条。** `N/shell/splitter.rs:165–197` 每次 render 新建起点，`N/shell/layout.rs:279–308,323–343,359–387` 捕获渲染宽度，侧栏/正文 move 还写偏好。F7 完成后先做一次连续拖动冒烟，217 测越界、失焦、缩放、滚动条和 Rail 抢占。若断拖或重复累加，以稳定 owner 保存按下时 x 和宽度，始终按总 dx 计算，结束/取消时释放，落盘合并到结束。当前无实机复现，单独列 P2。
5. **TextView。** 对照 R-203 R2:60–76，207/210 先处理流式无宽度、样式 inset、跨叶 hover、空 alt、重挂首次点击和块首 affinity。217 压测 annotations 下长列表延迟渲染、每叶/表信号、脚注流式重建和 O(L·H) 注册。原生 math、Custom fallback 只有启用相应输入才补映射回归。vendor 格式噪声由 S 独立处理，功能单不整树格式化。
6. **整体质量。** 迁移旧 layout 关键行为、M0 回放、M1 内存、UI 15 DIP/代码字号守护、三桌面截图和无障碍键盘流程。核对 11 个入口均有生产实现、全部实际变更集与 55 对交集、旧应用回归。218 的主程序切换和 GPUI 清退保持独立。

## 六、E 项复审放行条件

1. S 先解决 F1–F4 的托盘、草稿、退出、背压与回包归属，给出实际命令/回执顺序和最小反例回归结果。
2. 完成 F5–F7 的行刷新、消息与卡片宿主、双窗、偏好、布局和输入优先级。用独立替身证明 2A 不依赖 2B 已完工，且 2B/2C 不用修改 2A 或父文件。
3. 完成 F8 的平台路径、依赖、采样和条件回执决策。由 S 串行验证，发布新的精确 SHA、文件白名单、散列与验证记录，重新进行 F-Stage1 增量终审。
4. 复审确认 P1 清零后再派发 206/207/208/209。216 的平台细节与 217 的长跑、压力和视觉取证可按计划延后。**本次裁决仅针对所列 SHA，保持 block。**
