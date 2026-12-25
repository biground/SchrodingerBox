# F-Stage1 里程碑增量终审报告 · Round 2

| 项目 | 复审结果 |
|---|---|
| Verdict | **block** |
| Checked Commit SHA | `380d701e56cc284269599a8a8a1cf2755fa95322` |
| 分支 | `feat/nsh-migration` |
| 增量 | `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e..380d701e56cc284269599a8a8a1cf2755fa95322` |
| 终审官与日期 | F-Stage1，2026-12-25 |
| 放行范围 | **暂不从该 SHA 派发 206 / 207 / 208 / 209 四路并发。** 未确认 P0，以下 7 组 P1 需要 S 在共享文件上串行收口。 |
| 证据边界 | 只读检查 Git 对象、磁盘字节、锁图、源码、测试源码、任务书及交付记录。本人未运行 Cargo、应用、GUI、单测、格式化器或基准，未改源码、清单、锁文件或 Git 状态，仅写本 R2 报告。 |

**放行决定**　205a 的平台和依赖前置项可以签收，205b 已修复一批直接缺口，上一轮第五节四组微调均能在源码定位。仍有可从调用顺序直接推出的失败路径。例如普通关闭最后一窗会触发框架自己的 Quit，写 A 耗尽后写 B 仍可先执行，远端创建成功会被当成旧会话打开事件，搜索、历史页和恢复回包也可能归错对象。这些问题分布在即将禁止修改的父文件，靠四个功能目录各自防御无法解决。修复量超出一次 ≤30 分钟微调，故不选 `go_with_prep_patch`。

下文行号均为目标 SHA，未纳入 Git 的工单按本次工作区版本引用。N = `crates/app-nsh/src/`，K = `crates/core/src/`，G = `crates/app/src/`，C = `third_party/nsh/nsh-core/src/`，W = `third_party/nsh/nsh-platform-windows/src/`，D = `.workorders/200/DECISION-MEMO.md`。K、G、C、W 的引用用于说明现行语义，未授权功能单修改这些文件。

## 一、冻结证据与集成边界

| 核验 | 独立结果 |
|---|---|
| 版本与合入 | 工作区分支、HEAD、冻结 JSON 中的分支和 headSha 一致。201、202、203、204、205、205a、205b 交付头均为目标 Git 祖先。S 所列脚本参数未含 204，本次单独核了其祖先关系。 |
| 205a 与 205b | 对同一 R1 基准取变更路径。205a `e57f7ad4f3e9eb2d80efe79a3505c6c82b10c36c` 共 695 个，205b `179514e52c814a3b3549d4cbc2ad229af4c38f34` 共 27 个，交集 0。合并后共 723 个，额外 1 个为 S 在 `aef362b` 更新的根 `Cargo.lock`。各单所属目录与其交付头逐一比较，未见合并引入额外差异。 |
| 父文件 | `.workorders/F-Stage1/FROZEN_BASELINE_SHA256.json` 的 **42/42** 个工作区原始字节 SHA-256 全部匹配，含 N 下 38 个共享文件、根清单与锁、应用清单与构建脚本。对照 Git blob，1 个原样一致，41 个磁盘 CRLF 与 blob LF 有别，统一换行后 42/42 一致。跨平台核验应注明是工作区字节还是 Git blob，不能把该清单直接当作 42 个 blob 的散列。 |
| 独占边界 | `third_party/nsh/README.md:35–42` 展开 7 个 core 文件、3 个平台输入文件、2 个 CI 文件、4 个打包文件，**16/16** 存在且由 Git 跟踪，与 42 个父文件交集为空。`N/features/mod.rs:7–64` 预接 11 个域，按 D:327–347 核对 11 个子树与上述附加路径，计划边界 55 对无重叠。未来实际交付仍要逐单核查新增、删除、改名两端与未跟踪路径。 |
| vendor 同源 | 比对本地上游参考仓 `ab16019f626539bd27e533b70adfb9a36e132335`。新增 core、Linux、macOS 分别 361、62、268 个文件，扣除 3 份展开后的 Cargo.toml，其余 688 个文件统一换行后相同。`Cargo.toml:55–60` 五项 patch 齐全，`crates/app-nsh/Cargo.toml:15–33` 预置 serde_json、base64 与 Unix libc，`crates/app-nsh/build.rs:1–12` 按 RELEASE_TAG 或包版本注入 SB_APP_VERSION。 |
| 锁图与旧端 | 将两版 Cargo.lock 按包名、版本、来源解析并遍历跨目标可达依赖，含根节点。旧 app、core、cli、relay 依次 820、232、233、131 个，集合无变化，四个旧目录本增量无改动。app-nsh 仍为 526 个，仅 3 个包的 git 来源变为本地路径。唯一 `nsh-core 0.11.0`，未发现 GPUI、QuickJS、rquickjs 或 nsh-js。见 `Cargo.lock:4471,4496,4609,4627,4655,8916`。运行回归由 217 验收。 |

**沿用的验证记录**　S 提供合入校验 `verified (direct_ancestor)`、锁定依赖下 70 passed / 0 failed / 0 ignored、零告警、bins/tests 检查成功、唯一 nsh-core 及格式检查成功。`.workorders/205a/REVIEW_R1.md` 和 `.workorders/205b/REVIEW_R2.md` 都给出 `approve_with_notes`。本次接受这些记录覆盖的结果。下列反例把测试中分开的步骤连接起来，尤其检查了第八次失败之后、真正的最后一窗、创建成功后的回包，以及两个消费者同时在途的行为。

## 二、Round 1 逐项签收表

| 项目 | 状态 | 复核结论 |
|---|---|---|
| F1 托盘和隐藏恢复 | **静态通过** | `N/main.rs:84–85` Windows 双击已开。`N/shell/mod.rs:265–310,386–395` 由根维护托盘，隐藏先刷稿。`N/bridge/dispatch.rs:1233–1263` 与 `N/bridge/pump.rs:1239–1261` 接通隐藏时关后台恢复和托盘命令。真实 Explorer 消息与隐藏后重建仍需实机。正常退出另计 F3。 |
| F2 草稿与发送 | **部分通过** | `N/contracts/intent.rs:25–100,298–314`、`N/bridge/dispatch.rs:566–676` 已有类型化编辑、版本检查及保存。`N/store/mod.rs:619–669`、`N/bridge/reducer.rs:473–480,1343–1359` 已记回执水位和远端条件清稿。新建目标、显式空键和首发归属见 R2-03，队列和复查接入约束见第四节。 |
| F3 背压与退出 | **未清零** | 有根 owner、弱引用、可操作 Toast、耗尽载荷、全脏稿刷取、异步等待和后台关停。`N/bridge/pump.rs:943–1012,1140–1165` 可定位。最后一窗与耗尽项仍有绕行路径，见 R2-01、02。 |
| F4 请求与恢复 | **未清零** | 同批新 Lagged 作废旧待发命令、先处理前缀再 ack、首快照 6 s 看门狗、空白新建拒绝旧尾页、非活动尾页保护均有实现。跨批背压、真实恢复失败、同型回包与新建完成见 R2-03 至 05。 |
| F5 行与跨域宿主 | **父接口基本通过** | `N/bridge/reducer.rs:569–598,624–655,1264–1286,1449–1481` 按真实 item 更新。`N/store/mod.rs:713–818`、`N/store/rows.rs:97–154,177–241` 支持归档、已挂载行刷新、保护和驱逐。`N/contracts/ports.rs:456–571` 已有卡片来源、消息、Rail 和表格适配。207、210 的共享坐标与远端跳转限制见第四节。 |
| F6 标签、偏好和双窗 | **部分通过** | `N/shell/mod.rs:183–232,314–326,453–540`、`N/bridge/dispatch.rs:943–975,1206–1210,1406–1529`、`N/bridge/reducer.rs:165–237,762–795` 接通真实空库、首次补页、字段补丁、Settings 实窗聚焦与拦截、5 s 门控和摘要去重。标签内存与持久化仍不一致，见 R2-06。 |
| F7 父壳和交互 | **主要项通过，有条件交接** | 640–759 右抽屉、CLI 初始页、1560/pending 一次性判断、三主槽稳定挂载、全窗层与守卫已接。见 `N/shell/layout.rs:58–98,215–232,308–378`、`N/shell/overlays.rs:32–154`、`N/shell/esc_stack.rs:60–72`、`N/bridge/mod.rs:2052–2080,2136–2275`。未再检出 R1 的 11 处直接低字号。窄屏左栏、缩放后的焦点与真实挂载验证见第四、五节。 |
| F8 平台与观测 | **205a 通过，应用侧未清零** | 同源、白名单、版本和依赖已就绪。`N/platform_open.rs:704–873` 有本地时间入口。`N/contracts/viewport.rs:39–159,176–334` 有呈现与流式导出类型。满批让出、时间和可见内容归属见 R2-07。真实呈现生产者仍待验证，不能据此宣称首帧和延迟已达标。 |

## 三、Must-Fix Before Wave 2A

以下均为 **P1**。每组给出可复查的事件顺序与验收断言。它们是静态推演，未把潜在的旧数据覆盖或退出丢稿描述为已实机发生。

### R2-01 · F3　最后一窗的自动 Quit 可以抢先结束正常退出

**路径**　`N/window/mod.rs:63–75` 令 DesktopCoupled 使用 `QuitMode::Platform`。`N/shell/mod.rs:290–306` 进入 closing 后只撤托盘并返回。普通 X 见 `N/shell/mod.rs:378–402`，显式退出见 `N/bridge/dispatch.rs:1265–1269`，两路都先将窗口开关置为 false，再启动异步收尾。`C/element/desktop.rs:789–799,855–877` 把关闭传给窗口回调。最后一窗从树移除时，`C/core/windows.rs:225–283` 的 `flush_windows` 直接压入 `DesktopCommand::Quit`，`C/desktop.rs:55–64` 明确 Platform 对 Windows 和 Linux 返回 true。Windows 端 `W/chrome.rs:575,1109–1114` 直接投递 PostQuitMessage，`W/app.rs:732–735` 会退出进程。

**后果**　自动 Quit 不经过应用的异步等待。`N/shell/mod.rs:335–352` 的 on_quit_request 不能拦住这条直接命令，on_app_quit 返回空 future，重复进入 `N/bridge/dispatch.rs:425–435` 又会提前返回。`N/bridge/dispatch.rs:444–541` 虽已等待回执最多 250 ms、后台关停最多 1500 ms，延迟保存时仍可能被框架截断。未发送和未确认的草稿在退出时记入 transient.startup_error，窗口已关，未见后续读取该字段并呈现或持久化退出诊断的路径。后台隐藏原本使用 Explicit，不能用其测试证明 DesktopCoupled 路径安全。

**S 修复**　由根在移除最后一窗之前保证 Explicit 已生效，最简单的是启动即受控，分别实现普通关闭、后台隐藏和系统退出规则。封新业务、刷流、核对各脏键的版本与 applied，确认或明确处理失败后再撤托盘、结束 Core、由唯一出口发 Quit。等候期间保留根、泵及回执接收，超时、线程启动失败和未确认要有可核查结果。区分无数据库与真实 worker。系统强退另作限时兜底。

**最小回归**　使用真实 NSH 根和桌面命令记录，模拟最后一窗 X、设置窗并存、菜单或快捷键、托盘完全退出、重复退出。分别延迟 150 ms、超过 250 ms、返回 applied=false、拒收。断言确认或显式失败前没有 Quit，关停只执行一次，最后才有一个 Quit。`N/bridge/mod.rs:804–853` 只测封口和刷流。

### R2-02 · F3　写 A 耗尽后，写 B 仍能越过 A

**路径**　复用 `N/bridge/mod.rs:1666–1730` 的容量 1、A = SetBackgroundHostMode(true)、B = SetBackgroundHostMode(false)。A 被拒后 B 已会暂存。第 8 次自动重试失败时 `N/bridge/dispatch.rs:237–290` 将 A 移至 exhausted，B 留在 pending。下一轮 `N/bridge/pump.rs:1103–1105,1152–1163` 自动重试，若已有容量，B 会先执行。此时点“重试”才由 `N/bridge/dispatch.rs:317–337` 送 A，最终后台状态反转。若 B 此时才到，`N/bridge/dispatch.rs:116–149` 也只检查 pending。入口已达到上限的分支在 247–251 行直接 continue，甚至同轮就能发送 B。现测把 A 预置为上限后仍让发送器返回拥塞，随后取消 A，未覆盖恢复容量。

**S 修复**　保留一个有序写队列，把耗尽项标为等待手动处理，或让 exhausted 的未决前驱同样阻挡后写。阻断期间停止无效定时重试。仅允许对明确未受理的原载荷重试，取消后再释放后继。Queued / Coalesced 不重放，Disconnected 停止自动投递并保留未决状态。`N/bridge/dispatch.rs:382–393` 的草稿强刷另走 core.try_send，需纳入顺序规则或证明同键版本合并不越过有因果关系的写入。退出封口后不得把被拒稿当作已保存。

**最小回归**　让 A 真实连续失败到上限，恢复容量，触发定时器、下一批泵和新写 C。人工处理前 B/C 发送次数为 0。重试后观察 A、B、C 各一次，取消后仅 B、C。断连、批量重试、同键 SaveDraft 与一次性审批另外覆盖。

### R2-03 · F2 / F4　新建目标没有完成从草稿到会话的转换

**远端首发**　`N/contracts/intent.rs:268–271` 的 NewThread 只有工作区和 harness。`N/bridge/dispatch.rs:744–767` 写入 LatestSelectionTarget::NewThread，未同步恢复目标，也未绑定远端 host 与共享工作区。`K/model/mod.rs:3535–3541,5858–5915` 已有远端新稿模型，N 未接入。`N/bridge/dispatch.rs:1584–1621` 能构造 CreateRemoteThread，但没有登记这次待创建的身份。`K/command/driver.rs:622–640` 成功后转去打开远端线程，`K/command/remote_views.rs:940–970` 发回 RemoteThreadOpened。这条成功链不发带草稿键的 RemotePromptSubmitted。`N/store/mod.rs:146–179` 只让 Thread 匹配，`N/bridge/reducer.rs:1194–1205` 就会把合法的首个 Opened 当成旧包，仅置侧栏脏。`N/bridge/pump.rs:564–568,595–607` 却仍会按该事件绑定远端流。另有一处载荷丢失，1613–1621 行创建命令没有 references，非空引用也未拒绝或转换。

**本地首发**　`N/bridge/reducer.rs:262–283,533–568` 在 ThreadCreated 或首次 PromptSubmitted 后更新模型及标签，未将 latest_selection 从 NewThread 转为真实 ID。`K/model/mod.rs:7101–7135` 会选中新线程。此后该线程即使就是当前线程，`N/bridge/reducer.rs:339–375` 仍可能把合法回退尾页归为非活动页。反向时序也要处理，发起创建后已切到 B，迟到的创建结果不应重新占用活动视图。

**草稿键**　`K/model/composer.rs:581–584` 将本地无会话草稿序列化为空字符串，模型内部使用 None，见 `K/model/mod.rs:8506–8537`。`N/bridge/dispatch.rs:573–581` 对显式 Some("") 先过滤再取当前 owner。若空白新稿的延迟编辑到达时已经切至同版本的 B，版本检查也挡不住写错目标。

**S 修复**　区分“取当前 owner”和“显式本地新稿”，在边界完成空串到模型 None 的转换。让创建登记来源、选择代、host、共享工作区、草稿键和版本。按真实回包可区分程度串行处理未决创建与打开，不能仅凭相同 host 认领任意 Opened。成功且意图仍有效才同时更新 latest、模型、流、标签与恢复目标，按版本清理原稿。切走、失败和不明确的结果保持可核验，不重发创建。协议不能表达的引用须在发送前明确阻止并保留，或按已确认规则无损转换。不要让 208 直接修改模型。

**最小回归**　补“空白新稿编辑 → 切 B → 同版本迟到编辑”、“本地首发 → 同 ID 回退页”、“远端新稿 → 创建 → Opened → 首个增量”、“创建时切走 / 失败 / 新编辑 / 非空引用”。`N/bridge/mod.rs:1547–1601` 只断言创建命令字段，2277 行起的测试覆盖空态拒绝旧尾页，均未覆盖上述成功转换。

### R2-04 · F4　搜索和分页各有一个最后请求槽，跨域同时在途会串包

**搜索**　`N/store/mod.rs:127–141` 与 `N/bridge/dispatch.rs:768–834` 每发一次就覆盖前一请求。`N/bridge/reducer.rs:388–420` 仅比较 query、inbox、page，未比较 page_size，未使用 generation。按先后发送 213 面板 20 条与 206 侧栏常规页大小的同词第 0 页，面板结果先返回时会按侧栏请求调用 apply_search_page，`K/model/mod.rs:6287–6301` 可裁剪线程集合。即使不同词，另一域仍有效的结果也可能被忽略。`N/bridge/dispatch.rs:977–991` 关闭只清结果，不使旧请求失效，重开后仍有回填窗口。

**历史页**　`N/bridge/reducer.rs:421–458` 按最后一个 PageConsumer 决定写入位置。207 和 211 对同一线程取不同游标的旧页，先回的正文页可被送入 LibraryInspector，逆序时检查器页可写正文。不同线程时也可能丢合法页。`K/command/dispatch.rs:1743–1778` 不提供通用请求号，LoadTranscriptUntilSeq 同样返回 OlderTranscriptPageLoaded。

**S 修复与回归**　按消费域维护有效代和取消状态，记录实际受理的请求及可核对的查询、页大小、目标、方向、游标和 limit。回包无法区分时同型单飞，或仅在 Core 保证顺序时按受理顺序关联。先验归属再改模型，关闭、改词或换目标作废各自代。覆盖同词异页长、异词、关闭重开、相同线程双游标、正反方向及失败后重试。断言两域各收自己的结果，旧面板页不改侧栏，检查器不写正文。`N/bridge/mod.rs:1734–1872` 未覆盖两个同时在途的同型请求。

### R2-05 · F4　恢复代只保护到首次派发，仍可接受旧回复或无限等待

1. **再派发丢代。** `N/bridge/pump.rs:139–185,265–270,1085–1095` 已正确取消同批旧命令并在首次派发前检查。但派发时只传 rcmd.command。`N/store/mod.rs:237–241`、`N/bridge/dispatch.rs:152–160,219–272` 暂存与重试的只剩 UiCommand、幂等标记和次数。例子是代 2 的 SelectThread(A) 背压，用户选 B 或代 3 再次 Lagged，队列恢复后旧 A 照发。幂等请求达到上限后也没有向恢复协调器报告失败。
2. **目标和回包可错配。** `N/bridge/pump.rs:848–859` 开始恢复时从已加载模型取目标，可能落后于在途的最新选择。`N/bridge/recovery.rs:237–258` 仅在恢复中更新，`N/bridge/pump.rs:961–964` 借用冲突时跳过，NewThread 又无对应调用。`N/bridge/recovery.rs:264–279` 放行快照类事件，`N/bridge/pump.rs:570–641` 先 reduce，再把 current_generation 传给协调器。旧代同型快照能被新代认领，旧包也可先改模型。仅精确匹配当前线程不足以识别两次相同请求。
3. **错误与超时。** `N/bridge/recovery.rs:486–505` 对 operation 作固定字符串匹配。`K/command/remote_views.rs:889–896,1039–1051` 实际发出 `OpenRemoteThread(host/tid)`、`RemoteThreadStream(host/tid)`。通用 Toast 可能显示，但不会触发当前恢复的失败出口。RecoveryTimeout 只有匹配分支，未找到产生它的运行路径。`N/bridge/ingress.rs:19`、`N/bridge/pump.rs:878–931` 是启动期 6 s 一次检查，首快照已收到时立即返回，不能替代运行期恢复超时。相反，无关的同名错误也不应解除当前隔离。

**S 修复**　恢复元数据保留到真正受理，每次重试前检查代、阶段和目标。最新用户意图优先于旧模型，借用冲突时记下待处理目标，空态也要撤销旧重载。按 D:302–305 对不可区分的请求单飞，先判归属再执行归约、流绑定与完成判定。旧结果有疑义时排清后补取最新目标。每个等待阶段使用可取消的有界 deadline，按真实操作和目标识别失败，断连、超限、超时后显示可重试失败，停止错误等待，未对齐页继续标为待重载。保留先处理前缀、真实 Lagged 才 ack、普通业务副作用不被清空的修复。

**最小回归**　事件与命令容量 1/2，断言实际发送序列。覆盖同批快照再 Lagged、跨批背压后再 Lagged、A→B 与 A→新稿、两次同型快照、同 ID 不同 host、真实格式远端错误、无回复超时和启动重取仍无回复。旧命令发送数为 0，旧响应不推进新代，无永久隔离，不重发已受理写操作。

### R2-06 · F6　标签的显示顺序、容量及恢复校准有两套结果

**确定性反例**　`N/theme/preferences.rs:30,1174–1188,1214–1222` 对新标签默认尾插，满 64 时拒绝，活动键必须已在列表。`N/shell/session_tabs.rs:50–56,93–104` 却头插并截尾。`N/bridge/reducer.rs:271–274,322–325,555–560,1221–1224` 先改偏好，再独立调用内存 open_tab。`N/store/mod.rs:602–606` 只刷新偏好及模型保留集合，不统一 tabs。由空开始顺次开 A、B，`N/shell/topbar.rs:388–393` 读到 [B,A]，偏好为 [A,B]。重启或重新载入偏好后顺序改变。第 65 个标签更会导致可见集合和活动项不一致。`N/bridge/dispatch.rs:1084–1110` 的撤销也重复该分歧。

**恢复缺口**　`N/store/mod.rs:525–529,561` 仅在构造时决定 pending_initial_hydration，`N/bridge/reducer.rs:195–235` 在第一次补页后清为 false。`N/bridge/recovery.rs:375–390` 再次请求 hydrate 时没有重设保护。若恢复首屏缺少某个未驻留标签，内存可先裁掉它，随后仅做 retain 无法从偏好补回。`N/bridge/reducer.rs:1525–1539` 归档时只将标签标脏，未同步清理标签和活动键。`N/bridge/ingress.rs:61–78` 启动没有按有效活动标签取正文，`K/model/mod.rs:4661–4702` 的首快照也不担当这一步。须对照 `G/layout/mod.rs:1561–1594` 的适用条件，避免有高亮无正文，同时保留应显示新稿的启动方式。

**S 修复与回归**　统一一处开、关、恢复、活动与容量规则。使用一次权威变更的返回结果同步内存、偏好与 retention，保留独立关闭栈。每轮恢复按当前 hydrate 计划设保护，补页完成再校准，确定归档或撤权时同步清理。启动的引擎默认值、归档和首次内存样本明确由入口或具体可见消费者请求。补 A→B→关闭→撤销→重启、64→65、第二次首屏缺页后补回、归档活动项、设置编辑与主窗开标签交错。逐步比对顺序、活动键、正文与保留集合。`N/bridge/mod.rs:1934–2010` 只覆盖一次补页与一个字段补丁。

### R2-07 · F8 应用侧　满批没有必然让出，延迟样本可归错区间或帧

**预算**　`N/bridge/pump.rs:40–44,118–137,257–280` 已包含逐帧归约计时并返回剩余帧。`N/bridge/pump.rs:1022–1079,1117–1118` 每批最多取 128，仅当本地 overflow 非空才让出。若 128 帧恰好均在 2 ms 内处理完且订阅中还有帧，本地余量为零，下一轮 recv_async 可立即就绪。连续整批就没有明确让出点。恰好最后一项超时同理。`N/bridge/mod.rs:2052–2132` 将 5 帧交给上限为 2 的处理器验证余下 3 帧，没有覆盖生产循环每次最多只取 128 的场景。

**样本时间**　`N/bridge/pump.rs:137,357–372,653–669` 在归约循环才给帧打时间。A 尚未刷出时 B 到来，`N/bridge/stream.rs:151–183` 可刷出 A 并保留 B 为新段，watermark 仅在 pending 为空时清除，B 会沿用 A 的时刻。`N/bridge/pump.rs:690–699,726–735` 将 enqueued_at 直接填为 received_at，窗口固定 workbench。`N/contracts/viewport.rs:287–316` 会把同窗所有 seq ≤ through_seq 的未呈现样本一起回填，无法单凭窗口区分隐藏会话、不可见行或未绘出的内容。当前 N 中未见实际成功帧调用者。导出器、计数器与尾刷接线已经有价值，不能据此推算入队到可见帧的分位数。

**S 修复与回归**　处理结果显式返回是否命中帧数或时间预算，存在积压时即使本地 FIFO 为空也要让出，保持隐藏窗可运行与空闲阻塞等待。取出帧时记录接收时刻并随 FIFO 保留，按每个合流段的 min_seq 记录首时刻，切段即换。真实入队由回放生产者按 seq 对齐，未知值明确标为未知。冻结可见内容到窗口帧的对应规则，能区分未显示、跳帧和失败，不允许用一帧为全部较早后台内容背书。用 128×3 个快速事件、慢归约、A/B 交替、单 token 静默、final upsert 与相同窗口不同会话验证调度、顺序、时刻和回填。**本次先修共享预算和采样语义，实际 120 s 长跑及分位数留 217。**

## 四、Stage 2 任务书指导

### 先由 S 写入 2A 四单的公共约束

- **从复审通过的新 SHA 同时分出。** 只写各自 `N/features/<域>/**`，测试放本域。禁止改 42 份父文件、其他域、vendor、清单及锁。缺共享能力立即交 S 串行补齐并重发基线。每单须能独立替换占位入口，在其他域仍为空时用替身验收。
- **观察和所有权。** 一个 Core 订阅，模型只经有类型的 intent 和父归约更新。206、207、208 均不新增原始 token 订阅。普通显示使用 DomainSignals、selector、行 content_rev / meta_rev。必须逐次处理的离散事件才用具名 EventObserver。`N/shell/layout.rs:215–232` 三主槽只 mount 一次，各域在内部建立局部 dynamic / computed，不能照抄占位入口的一次读取。用真实焦点句柄注册 `N/contracts/ports.rs:653` 的消费点，卸载时失效。验中文 IME、选择、滚动与焦点不会因无关摘要或设置发布丢失。
- **队列不可依赖单值前态。** `N/bridge/reducer.rs:955–961,1681–1682,1741–1742` 只保存最后一个 last_thread_transition，`N/bridge/pump.rs:280–324` 在整批归约后通知。208 须按线程逐事件保留前态和用户停止标志。若现有事件无法还原，S 在冻结前让前态随每个事件交付。用同批 A 结束、B 运行、A 用户停止验证只出队符合条件的项。
- **复查器只有一个。** `N/contracts/ports.rs:131–204,635–638` 安装会替换旧实现，`N/bridge/dispatch.rs:1352–1392` 对 NeedPage / Loading 只提示重试，没有自动续发。S 指定 208 持有待发快照及唯一组合入口，210 提供普通消息复查、211 提供 Diff 复查，二者不得互相覆盖。约定补页或后台结果如何回到 208，按 request_id、owner、键、版本、批注 ID、原快照重新核验，失败或已编辑时不发，stale 仅重绑或删除解除。无批注可直接发送，有批注而复查器缺席时拒绝且保稿。若采用自动续发，回包只触发一次并在真正发送前重验，不能把一次 Loading 当成功。先用两个替身验明无须 2B 回改 208 或父文件。

### Wave 2A 四张工单的独占路径和验收

| 工单 | 任务书必须写清的接线与最小场景 |
|---|---|
| **206** `sidebar/**` | 委派树、Peer 摘要使用域信号，搜索走 SearchConsumer::Sidebar，切换只发 SelectThread / 修订后的新建意图。通过 `N/contracts/drag.rs:13–43` 的 thread_drag_value 输出 DraggedThreadRef，覆盖四类来源到 208 空态和底坞两个落点，取消、切目标和重复引用不误写。`N/shell/layout.rs:87–96,567–585` 在窄窗固定 56 DIP 且裁剪，`N/bridge/dispatch.rs:937–941` 只切侧栏标志。206 须用可越过裁剪的独立弹层或等效入口，在 640/759 DIP 证明会话、搜索、Peer 可达。若必须用父层抽屉，S 应在重新冻结前留挂点。 |
| **207** `transcript/**` | 按 origin/host、thread、item 建稳定行，挂载 ensure_slot，流式行和有效锚点 protect_row，结束、取消、换目标与回收时释放。分页用 PageConsumer::Transcript。给 209 传实际 CardTargetContext，给 210 传同一 TextViewAnnotations、RowKey、版本、可撤销定位及焦点回调。先约定外层选择与复制坐标、原文到展示 Markdown、纯文本 UTF-16 端点和列表可见区的共享方式。`N/contracts/ports.rs:503–507` 薄适配忽略 TableScrollContext，需在丢弃前保留表格身份与横滚句柄。用空 209/210 及替身验同键更新、归档、跨页反选、回收后跳转和滚动取消。 |
| **208** `composer/**` | 编辑走 MutateDraft，带明确目标与期望版本。拖入、BTW、附件、发送用同一草稿。`N/bridge/dispatch.rs:875–896` 在无人接管时会立即提交，install 必须消费 QueueDraft、SteerDraft、SteerOrQueue 并返回 true。出队才实际发送，保存队列 ID 和原快照，直接发送与出队均复查，迟到回执不清新稿。使用本地时间助手。多行灰字按 D:157–160 测量裁剪，核对 UTF-16 末端、焦点、IME、候选键、窗口和真实帧，未绘制不抢 Tab。一次 insert_text 插入完整后缀，验长度限制与一次撤销，候选省略号不入正文。 |
| **209** `cards/**` | 实现 `N/contracts/ports.rs:538–550` 两个卡片入口。按卡片目标 host、shared_workspace、thread、interaction 发 ResolveApproval 或 SubmitQuestion，禁止从当前活动会话猜来源。覆盖查看 B 审批 A、跨 host 同 ID、多问、计划、Myers Diff、重复点击和拒收。已受理待回执不重发，错误可恢复。只复用已有全局 Toast 层。 |

### Wave 2B 与 2C

| 工单 | 交接要求 |
|---|---|
| 210 `message_extras/**` | 共用 207 的消息实例和坐标，SourceMap 用于展示文本与纯文本映射。先补页、展开、挂载再定位。表格横滚与图片缩放分开。`N/shell/layout.rs:244–255` 的 Rail 回调硬编码 host_id=None，远端必须从实际目标补齐 host 后走类型化路径，不能用同名本地目标。若要通用回调，S 先补目标参数。 |
| 211 `workspace/**` | LibraryInspector 单独接收页，复用 209、212。Diff 发前复查在页面关闭时仍可运行，后台核 root、path、组别、old/new、行号、base 与原行。维护请求版本，旧结果不解锁。 |
| 212 `auxiliary/**` | BTW 按 request_id 和所属会话核对，Scratchpad 独立保存与冲突处理。回插用原目标，切走后不写新会话。 |
| 213 `commands/**` | 搜索使用 Palette 消费域，关闭、换词、重开作废旧代。复用主窗 Ctrl+K、导入入口和 Esc 顺序，命令源不重复注册根快捷键。 |
| 214 `settings_shell/**` | 使用 Settings scope 和实际窗口，复用 215 转发与关闭拦截。按字段发 UpdatePreferencePatch，主题走 SetThemeMode，禁用 `N/bridge/dispatch.rs:1212–1221` 的旧整份覆盖入口。版本取 SB_APP_VERSION。 |
| 215 `settings_extra/**` | Peers、QR、Usage、Monitor 按页响应。启用且在 Monitor 页面才每 5 s 请求，切页或关窗取消并复位。与主窗内存、运行监控和已展开远端刷新分开。 |
| 216 `platform/**` | 只附加 README 的 16 条路径。`N/features/platform/mod.rs:10` 是待实现安装点，注册表格和拖动钩子。白名单不含绘制文件，平台需要新绘制标记时先由 S 按 D:160,345 决策并明确授权。 |

## 五、上一轮第五节微调与延后项

### 四组可选微调已在代码落实

| R1 预算 | 复核 |
|---|---|
| 10 分钟 | `N/shell/mod.rs:109–115,765–785` 按有效选区、输入、IME、模态条件绑定 q/a/b。各域需发布 overlay_rev 使条件重算。 |
| 10 分钟 | `N/shell/mod.rs:426–438` 从 WindowRef 取状态。`N/shell/topbar.rs:28–76,95–96,365–369,415–421` 传激活及最大化状态、显示可读标题并保留键。 |
| 5 分钟 | `N/window/mod.rs:136–138` 已区分 GTK4 Tint / Opaque，`N/shell/layout.rs:323–373` 抽屉采用既有 GlassRole::Drawer。 |
| 5 分钟 | `third_party/nsh/README.md:30–31` 更新 202/203 状态，`N/runtime.rs:264–273` 准确说明离线或已提取时 shutdown_core 返回 false。 |

以上是实现核对，未测工作用时。另查 `N/shell/topbar.rs:116,400`、`N/window/mod.rs:654`、`N/features/sidebar/mod.rs:38`，R1 直接小字号已处理。现有视觉底座可复用，无法据占位视图签署 95%–97% 实测还原度。

### P2 与 Deferred to 216 / 217

- **S 重新冻结时优先顺带确认。** `N/shell/layout.rs:58–65`、`K/layout.rs:785–793`、`N/shell/mod.rs:414–420` 的组合仍可能使 680 DIP 打开的右抽屉拉宽后关闭，而 F6 和 Esc 继续读旧 right_panel_open。保存显式打开意图，随尺寸同步真实可见性，测 680→760→1280 和反向缩放。`N/platform_open.rs:834–873` Unix 仍手写 RawTm 和固定 i64，而 205b 任务书第 81 行指定 libc::localtime_r。已具备直接依赖，建议 S 改用 libc 的 tm、time_t 与范围检查，避免 ABI 假设。S 同时核对 vendor 许可证正文、独立 workspace 的 Cargo.lock 和 target，避免误收生成物。
- **208、202 与 216 的呈现边界。** `N/contracts/viewport.rs:39–105` 的回执含 window_id 和 frame_id，但 tracker 仅按 key 匹配。208 先核工作窗、帧和可见裁剪，旧代、失焦、遮挡、跳帧、失败全部失效。`C/element/ambient.rs:1883–1888,1917–1930` 的 after_render 或 next_frame 单独不足以证明已显示。先验证标准宿主。若无法保证首帧前不采纳，由 S 安排 202 收束 Windows，再按实证给 216 增列 Linux/macOS 绘制路径。任何人不得把现有接口当成真实 Present 已接通。
- **216 平台。** 仅目标表格 Shift 换轴一次，无溢出放行，有溢出到边界消费。会话拖动阈值 6 DIP，其他控件沿用默认。测三端输入撤销、GTK4 Wayland/X11、缩放、材质、无 GPU、macOS Dock 与最后关窗、打包和 CI。无授权不改 vendor 其他路径。
- **217 整体验收。** 按 D:353–357 跑 60/s × 120 s = 7200 个增量，对照同步归约的字节、顺序、状态和副作用，正常 gap / lagged 为 0。给出设备、刷新率、入队、接收、归约、绘制和可见帧覆盖率及丢样数，60 Hz 建议 p95 ≤50 ms、p99 ≤100 ms。单独验容量 1/2 故障、双窗开关 50 次、隐藏恢复和静置 30 s、Explorer 重启与双击、IME、跨 DPI、分隔条拖出边界与失焦、长列表批注、热点行和无障碍。正常恢复只能证明可重建状态对齐。旧端回归、视觉截图、全部入口有实现和 55 对实际交集也在此验收。

## 六、重新放行的最短路径

1. **S 先修共享文件。** R2-01、02 先解决退出与发送顺序，再一起处理 R2-03、04、05 的请求登记、回包与恢复，最后收口 R2-06、07。多项同改 dispatch、pump、reducer、store，按文件所有者串行合入。205a 无需重做。
2. **提交可复核证据。** 附上述七组最小回归的实际命令、事件、显示目标和失败结果，尤其最后一窗的桌面命令序列、A 耗尽后的 B、创建成功的 Opened、同型旧包及无响应退出。用独立替身证明 206 的窄屏入口、207→210、208→210/211 与 209 跨会话目标可在白名单内接入。无需提前完成 217 长跑。
3. **重新冻结。** 由 S 串行复验合入、锁图、测试、检查和格式，公布新精确 SHA、父文件 SHA-256 及换行口径、独占清单和验证记录。再做 F-Stage1 增量复审，确认 P1 清零后从同一个新 SHA 扇出。

**本轮最终裁决为 block，限于 `380d701e56cc284269599a8a8a1cf2755fa95322`。**
