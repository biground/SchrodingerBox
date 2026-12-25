Verdict: no-go
P0: 0 / P1: 15 / P2: 8

# F-Wave2B · Native Shell 跨模块终审 R1

**本轮建议 S 暂停放行 Wave 2B。** 两个预检槽都已安装，合并优先级也正确。最直接的阻塞发生在出队时。带 Diff 批注的消息入队即清空输入框，异步校验却拿清空后的输入框与队列快照比对。即使磁盘内容完全没变，冷缓存下也可能永远等不到续验通知。另有两种 212 引用无法通过 210，Watch 目标在打开右栏后丢失，Ctrl+K 的 16 个跨域注册项只有派发没有接收。单功能审查和 S 的串行测试均不能排除这些问题。

本报告按可独立修复、可独立验收的根因计数。P0 需有足够证据表明已构成严重破坏或越权，本轮未发现。P1 包括关键交互无法完成、目标或内容错配、用户编辑可能被覆盖，以及明确违反流式更新要求的路径。P2 包括有回退路径的定位问题、受限边界及防护缺口。四份独审的观察项未机械相加。下文为静态路径推演，复验步骤均待执行，未把可能发生的结果写成已观测的生产事故。

## 1. 审计边界和证据

- 仓库 `D:\WorkSpace\Everything\gpui-harness-workbench`，分支 `feat/nsh-migration`。基线 `38fc7d967a2abb11e8d04185fbf9c75c38cd6c86`，终点与核查时 HEAD 均为 `b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb`。前波放行记录见 `.workorders/F-Wave2A/AUDIT_REPORT_R4.md`。
- 本人单会话只读比对两端、各合并第一父与第二父、工作树源码、派工书及审查记录。未派生子代理，未运行 cargo、rustc、编译、测试、格式化或桌面实机操作。唯一写入为本报告。既有工单元数据改动不属于本波提交差异。
- 行号均指终点。下文 `F/` 代表 `crates/app-nsh/src/features/`，`bridge/`、`store/`、`shell/`、`contracts/`、`theme/` 与 `platform_open.rs` 均相对 `crates/app-nsh/src/`。`K/` 代表 `crates/core/src/`，`N/` 代表 `third_party/nsh/nsh-core/src/element/`。

| 工单与目录 | 交付提交，即合并第二父 | 合并提交 | 文件 | 已读独审 |
| --- | --- | --- | ---: | --- |
| 210 `message_extras` | `257fad3af8ff6f3ff40e0f34097246a085a40d4c` | `ab3ca4faa9185306d1f23675568ca6d1c042f220` | 7 | `.workorders/210/REVIEW_R3.md` |
| 211 `workspace` | `b6eb99571e2803a3543a2d30e45b6c2db5372a31` | `4b5b0be930047c55bae758065dcc99601ff7821e` | 10 | `.workorders/211/REVIEW_R3.md` |
| 212 `auxiliary` | `5af8b17dde0d98a39ac5ecbaa7e14610a52c38a7` | `e37d485e8a8e7fde0ae4887b1b0684722cf04ea5` | 4 | `.workorders/212/REVIEW_R2.md` |
| 213 `commands` | `caa135ed3232c88696ee11c725aabafaf760b4de` | `b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb` | 4 | `.workorders/213/REVIEW_R2.md` |

**亲查结果。** `git log --first-parent` 的四次双亲合并与上表相符。逐次对第一父的增量只涉及对应目录，第二父该目录到终点均无差异。`git diff --name-only 38fc7d96..b818ff95` 仅列上述 25 个 Rust 文件，其中 21 个生产文件和 4 个 `tests.rs`，合计 +35,644 / −190。`git diff --check` 无输出。终点到工作树的 `crates/app-nsh/src` 无差异。四份独审均为 `approve_with_notes`，均记 0 P0、0 P1。

**冻结清单。** `.workorders/F-Wave2A/FROZEN_BASELINE_SHA256.json` 自身 SHA-256 为 `2209356c652cde9acc2844450c5a99c86483fbd884840c4d10d53d0ae29ee5dd`。清单内 `baselineSha` 为 `1afc7b479790415c34718660a87568a51ca3d530`，与本轮比较起点分开核对。42 个唯一路径的原始字节均匹配 `workingTreeRawSha256`，换行规范化为 LF 后均匹配 `gitBlobSha256`，本区间 42/42 未触碰。下文涉及冻结父层的缺陷按当前集成效果判定，不推断都由本波新引入。

**转引主监督 S 的合入后串行实证。** 25 个文件的 `rustfmt --edition 2024 --check` 退出码为 0。`cargo check -p workbench-app-nsh --bins --tests --locked` 中应用包 0 告警。`cargo test -p workbench-app-nsh --locked` 连续三轮多线程均为 252 通过、0 失败。`cargo tree -p workbench-app-nsh --locked` 统计 321 个唯一 crate，GPUI 与 QuickJS 均为 0，只有 `nsh-core v0.11.0`。这些是 S 提供的结果，本轮未重跑。

## 2. 已接通的路径及边界

| 维度 | 终点已核实的行为 | 未通过的部分 |
| --- | --- | --- |
| 210 + 211 → 208 → bridge | `F/message_extras/mod.rs:276–280` 和 `F/workspace/mod.rs:1377–1383` 在安装期分别注册 `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`、`PREFLIGHT_SLOT_DIFF_ANNOTATIONS`。`contracts/ports.rs:187–245,265–285,299–385` 按槽名存储、按 Diff 前缀分流，缺少所需槽时拒绝。合并顺序为 `Blocked > StaleLocked > NeedPage > Loading > Ready`，双失效 ID 去重并保留理由。 | P1-01、02、08、09，P2-01、08 |
| 208 续验与最终提交 | `F/composer/mod.rs:106–114`、`preflight.rs:117–139,331–435,437–558,585–691` 订阅通知，校验请求与快照，仍等待时重新允许续验。`bridge/dispatch.rs:3186–3235` 重新预检。直接发送在草稿未变、异步回调完成、缓存仍有效时有正常路径。`F/workspace/diff_preflight.rs:39,1064–1090` 的 Ready 缓存窗口为 2 秒。 | 接收方有校验也需要生产方发出有效通知。 |
| 207 行与 210 渲染 | `F/transcript/row.rs:1247–1316,1347–1352,2068–2087,2362–2382` 把真实行标识、版本、同一 `TextViewAnnotations` 及回调交给 210。`F/message_extras/mod.rs:430–503`、`annotations.rs:93–147,320–395` 处理原文到展示的高亮，SourceMap 未就绪可延迟重试。 | P1-03、04、05，P2-02 |
| 表格与灯箱 | `F/message_extras/table_scroll.rs:409–500` 保留行内表格上下文和横向视口包装。`F/transcript/stream.rs:2426–2439` → `F/message_extras/mod.rs:359–387,438–440` → `lightbox.rs:360–439` → `shell/overlays.rs:136–159` 有全窗挂载与关闭路径，关闭时取出恢复焦点回调。 | 207 将参数缩为 item 和 source，210 用当前行重建目标及查询焦点句柄。`F/message_extras/mod.rs:173–186` 在行句柄缺失时回退到最近注册的句柄。未实测行卸载、原生焦点或物理滚轮。 |
| 211 工作区 | `F/workspace/shell.rs:51–75,97–122` 按区域响应，Session/Btw 和 Scratchpad 调用 212 端口。`review_pending.rs:85–97,177–206,477,815` 用请求所属目标委托 209。`files_tree.rs:79–157` 使用远端 host 与共享工作区，`mod.rs:1122–1138` 有本地根变化清理。 | P1-06 至 10，P2-03、05、07 |
| 212 旁白与草稿纸 | `F/auxiliary/btw.rs:590–613,846–911,1061–1152` 使用独立旁白请求与取消、请求归属表及原目标回插。事件携带 request 与 thread，host 来自本地记录。未见旁白问答自动进入 208 主队列或对话历史。`scratchpad.rs:1233–1335,2865–2890,3129–3175` 有磁盘冲突双选及发送冲突目标快照。 | 现有交付入口是右栏收集与会话两阶段，未将独立浮窗或主输入框字面 `/btw` 命令识别记为已验证。P1-02、04、08、11、15 |
| 213 与 206 | 实际枚举是 `SearchConsumer::Palette` 和 `SearchConsumer::Sidebar`。`F/commands/palette.rs:50,1155–1174`、`F/sidebar/tree.rs:2073–2084` 分别请求每页 20、50 条。`bridge/reducer.rs:548–628` 区分结果代次与容器，`bridge/dispatch.rs:2674–2686,2765–2766` 关闭时作废面板页。`shell/overlays.rs:106–134` 挂载同级遮罩与卡片。 | P1-12 至 14，P2-04、06 |

## 3. P1 阻塞项

### P1-01 · 带 Diff 批注的队列项在冷缓存下失去续验通知

**触发与影响。** 有效 Diff 批注随消息入队，等当前回合完成自动出队，或手动立即发。只要该项需要异步核验且实时草稿已被正常清空，核验成功也无法推进该项。用户继续编辑新草稿时同样存在。混合消息缺页时，收到补页通知也无法替代缺失的 Diff 结果。

**证据。** `F/composer/dock.rs:516–542` 走入队分支，`queue.rs:333–378` 保存完整 payload 再发 `ClearIfVersionMatches`。`bridge/dispatch.rs:2039–2044`、`K/model/mod.rs:8740–8753` 将实时草稿替换为空内容。`queue.rs:449,513,809–819` 仍用队列 payload。`F/workspace/diff_preflight.rs:563–566,619–640,1050–1104,1130–1166` 以异步为默认模式，未命中缓存时返回 `Loading`。`904–942` 强制比对实时草稿的版本和 Diff 指纹，即使版本相同，空指纹也与队列不符，直接返回，`955–975` 的缓存与 `PreflightRevalidateNotice` 均不会发生。`F/composer/preflight.rs:227–255,339–396` 已保留队列 ID 和快照，却等不到该通知。

**修复与验收。** 分别用实时草稿和不可变队列项的身份核验。保留原有旧版本拒绝及暂停、停止、移除保护。覆盖手动与自动、冷缓存、继续编辑、混合缺页两种返回顺序。不同 owner 同时等待还要覆盖 `F/composer/state.rs:180` 的单一 pending 槽。有效项只发一次，失效项不发且有明确终态。

### P1-02 · 212 生成的两种引用均被 210 当作正文消息查找

`F/auxiliary/btw.rs:38,572–596,1158–1162,2707–2717` 生成 `btw-conclusion`，`scratchpad.rs:43,1415–1438,2386,2772` 生成 `scratchpad-note`。`F/composer/dock.rs:304–333` 保留批注。`F/message_extras/preflight.rs:37,105–145` 只单列文件预览和 `workbench-btw-conclusion`，其余进正文校验。`185–205,279–315` 下，新会话缺 thread 被拒，有历史的普通会话可能先补无关页，找不到目标后被拒。纯文本插入不受此错配影响。

**修复与验收。** 生产和校验共用合成引用类型及来源、区间校验，避免给任意未知消息 ID 放行。分别点击旁白结论引用、笔记引用，经过 208 和 bridge 二轮检查，在新会话和已有会话均可发送。真实损坏的消息批注仍须被拒。

### P1-03 · Q 引用和 A 批注丢失原选区，重复文本会绑错位置

`F/transcript/coords.rs:900–954`、`stream.rs:1983–1997` 保存行内 UTF-16 端点，但 `stream.rs:375–388` 的 Q 固定写 `0..selected_text.len()`，`409–427` 的 A 仅发 `item|text`。`F/message_extras/annotations.rs:1032–1096` 用首次 `find`，失配时从 0 猜测区间，`895–918` 保存该结果。`116` 的 `plain_range_to_raw_ranges` 未接入这条生产路径。`abc def` 只选 `def` 按 Q 会拿 `abc` 复核，`preflight.rs:234–276` 可锁为失效。`foo xx foo` 选第二个 `foo` 按 A 可静默绑定第一个。高亮正向映射无法修正已写错的锚点。

**修复与验收。** 传真实 RowKey、内容版本和端点，经 SourceMap 反算原文区间并保留跨段信息。未就绪或映射失败时明确拒绝或等待，并同步回收浮层标记。覆盖重复词、中文、代理对、Markdown 链接和跨段选区，保存后再高亮及发送都指向同一摘录。

### P1-04 · B 键可能收集最后一条消息，批注浮层的旁白入口会丢失选文

`contracts/ports.rs:591–605` 向全部处理器广播，`F/mod.rs:53–62` 安装 207 和 212。`F/transcript/stream.rs:1246–1249,429–438` 及 `F/message_extras/annotations.rs:829–838` 派发 `auxiliary / send_selection_to_btw` 和纯文本。`F/auxiliary/mod.rs:37,228–235,254–266` 解析的是 `aux-212 / enqueue_btw_selection` 和结构化数据。原始快捷键还会进入 `182–214`，生产路径未填入 `pending_selection` 时，`464–484` 回退到倒序第一条非空正文的截断片段。选旧消息 A、尾部为 B 时，可能收集 B。浮层只派发自定义动作时连该回退也没有。

**修复与验收。** 一个动作携带准确归属、选区与引用文本，由一个消费者入队一次。无选区不得推测别的正文。用真实 B 键和浮层各测一次旧消息选区，断言引用只属于 A，且用户未发问前不启动旁白或主会话请求。

### P1-05 · 远端切换没有使 Prompt Rail 的旧会话快照失效

`F/message_extras/prompt_rail.rs:452–478` 能组装真实远端 host、共享工作区和 thread。问题发生在该函数何时重新执行。`shell/layout.rs:256–266,303–326` 的外层只订阅 rail 版本及布局信号。`prompt_rail.rs:734–763` 在内层 dynamic 外解析数据，可以直接返回空，内层只捕获这次的 anchors 和 target。`store/signals.rs:245–251,345–357`、`store/mod.rs:2568–2607` 分开提交活动会话与 rail 更新。`bridge/reducer.rs:2417–2429,2557–2578` 的远端打开、重同步、关闭没有同步标记 `dirty.prompt_rail`。

**后果与验收。** 宽屏、尺寸不变，先打开有轨道的本地 A，再单独接收远端 B 打开事件。若没有其他更新碰巧重挂轨道，`prompt_rail.rs:939–940,990–998,644–675` 仍能对 A 派发 `SelectThread` 和 `RevealAnnotation`。反向场景可能一直无轨道。让外层订阅完整活动身份和锚点变更，点击前复核归属。覆盖本地与远端同 ID、两远端同 ID、远端重同步和关闭，全程不靠调整窗口触发刷新。

### P1-06 · 207 Watch 打开 Pending 后没有选中指定审批

`F/transcript/watch_notice.rs:763–791` 先打开 Pending，再发 `cards / inspect_approval`，携带 host、workspace、thread、interaction。`bridge/dispatch.rs:2566–2591` 的路由本身不含这四个字段。生产源码中没有对应动作的接收方，`F/cards/mod.rs` 未接此动作，`F/workspace/mod.rs:1390–1507` 只接自身域。`review_pending.rs:269–300` 优先显示已有 `pending_compare.primary`，找不到还会沿用已选快照。

**后果与验收。** 查看 X 后点击 Watch 的 Y，仍可能显示 X，详情按钮也继续绑定 X。没有证据显示点击 Watch 本身会自动批准。此前等待 211 的接收端已进入本波范围。应让 Pending 精确消费四元组，目标过期时清空旧选择并提示。用两个会话中同名交互、本地与远端交叉、目标已解决三组数据验证详情标题、正文及最终决定目标一致。

### P1-07 · 209 卡片和 211 审批详情各自防重，回执前可再派决定

`F/cards/approval.rs:107–136` 以 `InteractionSubmissionKey` 调用 `begin_submission`。`F/workspace/review_pending.rs:1133–1155,1196–1218` 独立构造 `ResolveApproval`，`F/workspace/mod.rs:444–462` 使用另一个 `pending_submitting`，本地派发后立即清锁。`bridge/dispatch.rs:2846–2849,4421–4448` 将决定转换为命令，未在两入口之间提供同一把锁。审批目标未从模型消失时，可以先从详情提交再从卡片提交，或反过来给出相反决定。

**修复与验收。** 两个入口复用同一目标键和提交状态，失败才允许重试。延迟本地或远端回执，在详情和正文交替点击批准与拒绝，对同一交互只允许一个在途命令，不同交互可独立处理。此项判定限于 UI 重复派发风险，未证明后端会重复执行。

### P1-08 · 草稿纸保存、HTML 预览和 Git 首次刷新依附于会被重绘销毁的 NSH 区域

**共同机制。** 根 `Cargo.toml:27,56–60` 与 `crates/app-nsh/Cargo.toml:20` 确认项目使用本地修补的 NSH。`N/builder.rs:39–63` 的监听器保存创建时的 Owner，回调在其作用域执行。`N/host.rs:933` 的输入监听使用该机制。`N/flow.rs:101–131` 为 dynamic 每次运行创建独立 Owner，重跑清理上一轮。`N/ambient.rs:1680–1705,1768–1776` 将 spawn 的取消动作登记到当前 Owner，定时器也经 spawn 实现。下列三个入口都会使创建监听器的区域失效，同时把仍需完成的工作交给该区域。

| 路径 | 可定位的触发与结果 |
| --- | --- |
| 212 防抖保存 | `F/auxiliary/scratchpad.rs:40,1604–1610,2209–2226` 的输入回调改动已订阅的 `local_rev`，随后 `1560–1590` 直接安排 450 ms 定时器。区域先重绘时，保存回调会被取消。`F/auxiliary/mod.rs:499–514` 只在外层挂载时补排，内层重绘不保证补排。静置后可能仍为 dirty，手动保存或重新挂载可能补救。 |
| 211 HTML | `F/workspace/shell.rs:97–122` 订阅 `local_rev`。`files_library.rs:1805–1824` 点击后，`mod.rs:977–1015,1045–1089` 先置 loading 并更新版本，再在原回调内 spawn。耗时截图尚未回传时，区域已可销毁，详情可能一直加载。 |
| 211 Worktree Git | `F/workspace/review_diff.rs:304–308,377–383` 在读取模式的区域切换模式。`mod.rs:662–668,695–740` 置 refreshing 并启动任务。`shell.rs:51–75` 的 effect 通过 `mod.rs:652–658` 看到相同 scope 已在途便跳过。旧任务取消后缺少归零路径。 |

**修复与验收。** 使用能覆盖操作全程的稳定 Owner，沿用已有 `F/commands/palette.rs:1230` 的做法并保留版本、scope 和任务代次校验。取消、失败均须释放对应等待状态。`F/workspace/diff_preflight.rs:1140–1162` 也依赖调用处 Owner，且只在 blocking 成功时回调，需一并验证。使用真实 NSH 监听器，输入一次后静置并检查磁盘，再让截图和 Git 延迟跨过重绘。验证完成、失败、切走、切回和销毁窗口。此项基于框架生命周期和调用点判定，未推断每次都会丢稿或卡住。

### P1-09 · Git 刷新可以用旧副本覆盖用户刚编辑或移除的批注

`F/workspace/mod.rs:691–720` 在后台工作前复制批注，`725–737` 只核对 Git 请求代次和工作区。`757–787` 遇到 stale 时克隆该副本并用 `expected_version: None` 做 `UpsertAnnotation`。`bridge/dispatch.rs:1994,2021–2029` 不会为缺省版本追加同一性校验。这条刷新路径独立于发前预检的版本检查。

**触发与验收。** 同一会话、目录和刷新代次内，开始刷新后先改备注、删除、重新绑定，或把消息入队清空草稿，再让旧检查报告 stale。迟到的更新可能复活批注或覆盖新备注。回写前核对当前版本、批注 ID 及锚点，基于当前值只改失效标记，冲突时丢弃或重验。四种操作均应保留用户最新选择。

### P1-10 · Library 在同 ID 的本地与远端会话之间复用历史资源及 HTML 详情

`F/workspace/files_library.rs:1343–1369` 发起本地历史读取时明确使用 `PageConsumer::LibraryInspector`。`bridge/reducer.rs:689–708,824–851` 对检视器和主流区分写入，未见检视器页直接 prepend 到主对话。风险出在检视器自己的存储和读取。

`F/workspace/mod.rs:937–964` 仅用 thread ID 和 earliest seq 识别页。`files_library.rs:1394–1420` 在远端也传入该页集合，`1022–1039,1056–1065,1279–1285` 按裸 thread ID 筛页并用当前来源扫描。`K/model/mod.rs:2059,3502–3506` 的显示线程 ID 未携带宿主。`F/workspace/mod.rs:301–329,996–1003` 的 HTML 清理也只看 thread ID，`files_library.rs:1380–1383` 有详情时优先返回。

**修复与验收。** 本地 T 先加载历史并打开 HTML，切到同名远端 T 或其他宿主的 T，可能看到旧资源或详情。未发现能证明文件已外传的证据。按来源、host、共享工作区或本地根、thread 隔离页、详情与迟到任务。远端不得扫描本地检视器页。做双向切换并检查主流条数和滚动位置不变。

### P1-11 · 草稿纸替换遗漏已确认的斜杠命令，推荐保存路径还会舍弃批注和引用

`F/auxiliary/scratchpad.rs:559–568,584–613` 的冲突条件包含已确认命令，实际快照却固定 `has_confirmed_slash: false`。`1343–1366,1463–1519` 的替换只更新模型草稿。`F/composer/slash.rs:478` 存放在 208 独立映射中的命令仍在，`dock.rs:298–307` 会把它与新文本组合。只剩命令标签时可跳过冲突确认。此处需要用户后续发送才会提交。

`F/auxiliary/scratchpad.rs:3051–3063` 的“保存当前内容为草稿并替换（推荐）”经 `570–572,697–723,1397–1409` 只保存正文、图片、文件，`1485–1500` 随后移除批注和引用。仅有批注或引用时甚至不创建旧稿。参考旧实现 `crates/app/src/layout/scratchpad.rs:620` 与 `crates/app/src/right_panel/scratchpad.rs:1087` 的命令清理及提示。

**修复与验收。** 由 208 提供完整目标快照和替换操作。替换时清该目标的旧命令。不能保留的字段须在确认前明确说明，避免用户误以为全部已保存。覆盖仅命令、仅批注、仅引用、混合附件、弹窗期间切会话与取消，检查旧稿可恢复范围及下一次实际 payload。

### P1-12 · Ctrl+K 中 16 个注册命令可见但不能执行

| 注册端 | 数量 | 代表 ID |
| --- | ---: | --- |
| `F/sidebar/mod.rs:281–324` | 5 | `sidebar.toggle`、`sidebar.focus_search` |
| `F/workspace/mod.rs:1757–1825` | 8 | `workspace-211:open_review_git`、`workspace-211:open_files_tree` |
| `F/auxiliary/mod.rs:141–164` | 3 | `aux.open_btw`、`aux.open_scratchpad` |

`F/commands/palette.rs:567–602,1521–1535` 聚合后统一关闭面板，再发送域 `palette`、动作 `spec.id`、载荷 `category`。`bridge/dispatch.rs:2143–2161` 未转译该组合。`F/sidebar/mod.rs:189`、`F/workspace/mod.rs:1395`、`F/auxiliary/mod.rs:232` 均不消费该域。注册列表与筛选通过不能代表 Enter 后执行成功。`palette.rs:1409–1423` 通过类型化路由打开 Pending、Diff、Library 的内建项仍可工作。

同类失配还包括 `palette.rs:1376–1400` 的模型、思考和 agy 菜单动作与 `F/composer/mod.rs:510–538`，以及 `palette.rs:1590–1608` 的 `open_file_preview` 与 `F/workspace/mod.rs:1458` 的 `preview_artifact`。后者可打开文件树但没有定位到预览。`F/workspace/session_background.rs:138–140,217–219,293–295` 的 `jump_tool_item` 和 `session_context.rs:1058–1059` 的 `focus_locate` 同样未找到生产接收端。

**修复与验收。** 让注册项绑定可执行的类型化动作，或在统一入口准确解码到实际消费者。对上述 16 项逐个从真实命令面板列表用键盘或点击执行并断言可见结果。额外验证三类菜单、文件预览和右栏定位。缺少能力的项应有明确禁用状态。

### P1-13 · 导入未送达时可锁住整个导入弹窗

`F/commands/import_modal.rs:359–385` 看到 core 存在便设 `importing`。`bridge/dispatch.rs:3177–3179` 丢弃派发结果。若此时发送端已断开，`1028–1057` 处理断连、清读请求并提示，但没有交给 213 的导入失败事件。`1348–1370` 的背压耗尽也只挂起命令并暴露重试或取消入口。`F/commands/mod.rs:358–401` 依赖导入完成或对应 Core 错误解锁，`434–441` 与 `import_modal.rs:462–476,635,972,1157–1163` 又限制了导入期间的 Esc、关闭按钮和遮罩。

**影响与验收。** 在扫描成功后断开传输，再点击导入，可出现根本没有已受理请求却无法退出的模态界面。独审列作观察项，本轮结合父层断连分支和全部关闭入口，将其列为阻塞。应为未受理、已受理、排队、取消、断连建立可观察终态。逐一验证断连、重试耗尽后取消、Core 错误和正常完成。未送达可退出并重试，真正在途时不能重复提交。

### P1-14 · 侧栏事件可让命令面板提前消费旧页，搜索错误也跨域共享

**旧页复用。** 先让面板 A 第 0 页成功，输入 B 再改回 A。`F/commands/palette.rs:879–918,1215–1246` 新建含 generation 和 dispatched 的等待记录，应用页时只核 query、页码和当前模式。`F/commands/mod.rs:249–257,341–349,504–508` 遇到任意 `SearchResults` 或 overlay 重同步会再次读取保留的 `transient.palette_search_results`。侧栏在途结果若恰好在此时落地，就可让旧 A 清空新等待。真正的新 A 结果随后因没有等待项被忽略。这里复用的是面板旧数据，未发现侧栏结果行直接写入面板容器。

**错误串扰。** `bridge/reducer.rs:3142–3159` 给任一 `SearchThreads` 错误写同一个 `coord.last_error`。`F/sidebar/mod.rs:345,527–540` 下次渲染会读取它，`bridge/dispatch.rs:480` 派发另一域请求又能清掉它。成功页分容器仍不能满足零串扰。

**修复与验收。** 每个消费者独立持有结果、代次、错误和消费状态。只允许当前已派发请求消费一次与之匹配的新回执。让首个 A 和第二个 A 返回不同结果，交错侧栏成功、失败及 overlay 刷新。最终只显示第二个 A，侧栏只显示自己的结果和错误。再测关开面板及追加页。

### P1-15 · 每次旁白增量可引起整个辅助面板重建

**已通过的部分。** `bridge/reducer.rs:75–161` 的主会话增量以行级更新为主，`F/message_extras/mod.rs:444–454` 遇到 streaming 提前返回，本波未见在该路径为每个增量重新解析整张表格或全部批注。

**未通过的部分。** `bridge/reducer.rs:2916–2935` 每个 `BtwExplainDelta` 标记 `dirty.aux`，`store/signals.rs:249–251` 提交共享辅助区域版本。`F/auxiliary/mod.rs:114–129` 每次应用增量还更新共享本地版本。`btw.rs:1345–1402,2178` 在顶层同时订阅，复制当前队列和整份会话，再遍历消息构建界面。若切到草稿纸，`scratchpad.rs:1604–1641` 订阅同一组版本并克隆全部笔记。事件批处理可能合并重绘，静态证据仍足以确认按增量触发整域失效的路径。未测量帧率，也未假设一个 delta 恰好等于一个 token。

**修复与验收。** 用请求或消息级信号更新当前回答，结构变动才刷新列表，分开草稿纸版本。保持一段长旁白持续输出，分别显示旁白、草稿纸及其他会话，用计数验证其他笔记、历史消息和无关区域不会因每次增量而重建。

## 4. P2 观察与整改项

### P2-01 · 消息补页有两个发起方，单次发送的总页数上限不稳

`F/message_extras/preflight.rs:279–309,375–420` 先检查在途状态并发起补页。`F/composer/preflight.rs:200–218` 在本地 `NeedPage` 再发同一游标。`bridge/dispatch.rs:3953–4017` 按消费者与方向递增代次，`bridge/reducer.rs:676–708` 可能丢弃已在途的老代回执。另在 `F/message_extras/preflight.rs:41,473–545`，达到 32 页或游标未推进时发续验，`F/composer/preflight.rs:534–547` 仍允许等待，重新进入 210 会重建页计数。建议由一个入口负责同游标去重，按原提交请求累计预算。验证原地游标、超限、无历史和远端补页均有终态。

### P2-02 · 已挂载行的精确定位可能停在行首，Rail 高亮也未接实时视口

`F/transcript/stream.rs:443–450,2024,2037` 和 `pagination.rs:472–476` 有取消路径，补页、展开和粗定位见 `stream.rs:494–601`。已挂载行先收到 `0..0`。`row.rs:1407–1436,2068–2084,2362–2379` 创建行时抓取请求 ID，外层未直接订阅 pending reveal。`F/message_extras/mod.rs:485–497` 的内层虽订阅变更，仍复用旧 host，`annotations.rs:435–478` 要求 host 已有请求 ID，读取 pending 时只比 item。原行未重建时可能没有精确调用。`prompt_rail.rs:762–770` 的自动高亮传入固定 `None, true`。建议按当前完整 RowKey 和请求 ID 驱动命中，并接入实际可见范围。对已挂载长行先后跳两个批注，再滚轮取消和切换同名会话，不能跳回旧目标。

### P2-03 · 检视器与主流的观察器仍会互相清理分页状态

`F/transcript/stream.rs:718–775` 见到同 thread 的旧页事件即清 `pending_older`、`pending_until_seq` 并重算投影，不核页归属。`F/workspace/mod.rs:1709–1729` 在没有检视器页时也清 Library loading。数据落点已隔离，等待和 reveal 状态仍可串扰。建议观察器只消费属于本请求、方向和代次的回执。对同一线程并发请求两类页，交换返回次序并插入错误，验证对方 loading、滚动和等待不受影响。

### P2-04 · 导入来源不足以区分空白与远端目标，关闭后的焦点尚待验证

`F/commands/import_modal.rs:372–377` 只记录本地 `active_thread_id`。`F/commands/mod.rs:358–385` 在完成时取走来源，仅当无失败、有导入且 ID 相同才跳首个本地结果，普通本地 A 切 B 的保护成立。但 `K/model/mod.rs:5714` 下远端和本地新建态都可为 `None`。`F/commands/mod.rs:387–400` 错误分支与 `import_modal.rs:172–177` 的关闭没有清来源，`162` 重新打开时才清。建议用完整目标和批次标识匹配回执，所有终态回收。普通态 Esc 有 IME 和在途保护，`palette.rs:1825–1836` 的接受动作还可能回焦即将卸载的输入框。未找到足以保证每条关闭路径恢复原焦点的证据。复验远端 A 切 B、空白目标、错误后重开、IME、Esc、遮罩、关闭按钮和成功跳转后的实际焦点。

### P2-05 · 211 已读状态绕过统一模型写入入口

`F/workspace/shell.rs:51–69` 的 effect 进入 `mod.rs:474–522`，直接 `model.borrow_mut().mark_thread_changes_read`，手动递增 workspace 和 sidebar 版本，随后再发 `MarkChangesRead`。这是功能域直接写共享模型的例外，未证明存在跨线程数据竞争。建议把乐观变更、通知和失败收敛放回唯一写入路径，验证断连后的已读状态与后端一致。

### P2-06 · 导入界面两处中文标签可按 13 px 绘制

`theme/preferences.rs:264,386,677` 下默认代码字号为 13。`F/commands/mod.rs:54–55` 只给代码字号设置 13 下限。`import_modal.rs:803–807,1190–1194,1236–1241` 将“当前工作区过滤”和“样本”连同路径整串使用代码字号。拆开普通标签与路径，或整行使用至少 15 px，分别检查默认和最小字号。全局 UI ≥15 px 暂不能签通过，代码和行号保留 ≥13 px 要求。

### P2-07 · HTML 重任务已移出 UI 线程，路径检查与元数据仍同步执行

`F/workspace/mod.rs:1045–1061` 通过 blocking 执行有界骨架读取和截图。但 `files_library.rs:422–454,1805–1824`、`mod.rs:977–993` 与 `platform_open.rs:571–581` 在启动异步任务前仍有路径解析、canonicalize、文件类型和缓存指纹访问。慢盘或网络挂载可能拖慢点击响应。建议将文件系统访问与现有检查整体移入后台，保留规范化路径的可信范围校验。延迟文件访问并验证 UI 可响应，未实测卡顿时长。

### P2-08 · Diff 校验没有把编码的根与当前可信工作区根重新绑定

`F/workspace/diff_preflight.rs:343–409,455–505,714–759,769–855` 处理编解码、线程、相对路径、分组、侧别、行、基线及原文。生产校验读取的是锚点记录的 root，结构层只比 thread，`1051–1057` 没有用 UI 当前工作区根参与核对。线程迁移或历史草稿携带旧 root 时可能检查旧目录。建议核对目标的规范化可信根，变更后要求重绑或明确拒绝。另测 `904–917` 的 epoch 变化和 `F/workspace/mod.rs:1730–1735` 的刷新同时发生时，旧结果不能解锁，当前等待项仍须收到重试或终止信号。

## 5. 红线、测试边界与复审建议

| 检查项 | 结论 |
| --- | --- |
| 目录、依赖及冻结边界 | 本区间通过。未修改父层、依赖清单或锁文件。依赖树结论引用 S。 |
| 生产代码显式失败调用 | 对本波 21 个生产文件检索直接调用，未检出 `.unwrap()`、`.expect(…)`、`panic!`、`todo!`、`unimplemented!`。`F/commands/palette.rs:1424` 有一个 `unreachable!()`，同一枚举值已在 `1300–1310` 之前返回，未发现可达路径。该扫描不等于证明所有依赖和运行时均不会 panic。 |
| 零逐增量整域重算 | 主流抽查通过。旁白与草稿纸共享失效信号，见 P1-15。 |
| UI ≥15 px、代码及行号 ≥13 px | 发现普通中文标签使用 13 px 的反例，见 P2-06。 |
| 单写者与并发回写 | 直接修改共享已读状态见 P2-05。Git 检查虽经意图回写但缺版本条件，见 P1-09。未发现据此可断言发生内存层跨线程数据竞争的证据。 |
| 期外豁免 | Wave 2C 的 214、215、216 与 Stage 3 的 217、218 均未计入阻塞。未要求本波实现后续平台能力。已交付模块间可明确定位的接收、身份、回写和更新问题仍列入本波。 |

**为何仍需跨模块回归。** `F/message_extras/tests.rs:505–516` 使用固定 Ready 的模拟 Diff 审查器。`F/workspace/tests.rs:682–707` 使用替代消息槽和确定性验证器。`F/composer/tests.rs:1017` 使用双桩。`F/auxiliary/tests.rs:618–657` 直接给 `pending_selection` 赋值。`F/commands/tests.rs:191,1005,1176` 覆盖注册聚合、搜索错误和导入来源的部分场景。上述用例不能替代真实 207 选文、已清空实时草稿的异步出队、实际注册命令执行，或 NSH 回调所属区域被重绘的时序。本轮未执行任何新增用例。

### 建议交给 S 的复验矩阵

| 优先顺序 | 操作与观测点 | 放行所需结果 |
| --- | --- | --- |
| 1 · 发送 | 真实安装 208、210、211 和 bridge，组合消息与 Diff，交叉置换 Ready、两类拒绝、缺页、异步到达顺序。再测出队、暂停、移除、换稿、超时和两个并发 owner。 | 记录请求 ID、队列 ID、版本、两个槽的结果及最终命令数。有效项恰好一条，失效项零条，等待有终态。 |
| 2 · 选择与定位 | 207 真实行选择 → Q、A、B 或浮层 → 210/212 → 回插 → 208。切换本地与远端同名会话，多表横滚、开关灯箱、Rail 补页、用户滚动取消。 | 端点、原文、回插目标和焦点一致。旧回调无权滚动新会话。两个引用入口可完成发送。 |
| 3 · 审批及检视器 | Watch 从 X 跳 Y，卡片与详情交替操作。主流与 Library 同时翻页，切换同名来源。Git 检查中编辑或删除批注。 | 目标四元组准确，每项最多一笔在途决定。历史、详情、加载状态互不污染，旧回写不能覆盖新编辑。 |
| 4 · 真实 NSH 生命周期 | 输入后静置超过 450 ms，延迟 Git、HTML、Diff 回调并反复重绘。制造外部笔记冲突，分别执行保留和重载。旁白增量期间切换面板。 | 磁盘可读回最终版本，冲突选择有效，异步任务成功、失败或取消后释放状态，非目标区域没有整域重建。 |
| 5 · 命令、搜索和导入 | 真实执行注册项。交错 A → B → A、侧栏回复与错误。导入中断连、背压取消、切换来源、部分失败、完整成功和 IME/Esc。 | 所列命令能执行，搜索代次与错误隔离，导入取消或失败后可退出，仅在原目标未变时自动跳转，关闭后焦点可用。 |

**终审决定。** 维持 `no-go`。优先修复队列续验、引用与选区、审批目标和草稿回写，再按矩阵回归其余 P1。涉及冻结父接口的修改由 S 统一协调，本轮不改源码。下一轮须提供各 P1 的修复差异和对应验证证据，P2 按编号跟踪。当前判定不依赖未合入的后续工单。
