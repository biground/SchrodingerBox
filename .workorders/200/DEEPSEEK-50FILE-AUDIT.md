AUDIT 200 OK

只读审计完成：未修改任何文件，未执行任何 cargo 命令（仅 read/grep/wc/git log）。基线 `main @ 45f594a`，`crates/app/src` 实测 50 文件 / 148,669 LOC。

---

## 1. 已核实完整覆盖的核心模块

- `main.rs`：`AppHostState` 全局宿主、双窗（主窗+独立设置窗）`on_window_closed` 按 WindowId 精确协调、`plan_dual_window_close`、`shutdown_host_resources` 幂等 teardown、`request_explicit_app_exit` 延迟退出、`AutomationConfig`（19 个 CLI 字段 + `resolved_db_path` M0/M1 判定）、`default_sqlite_db_path`、父进程看门狗（`--watch-parent-pid` / `SB_PARENT_PID`）→ **201/204/217 覆盖**。
- `window/tray.rs`：`Shell_NotifyIconW` / `CreatePopupMenu` / `TrackPopupMenu` / 隐藏消息窗 `GetMessageW` 事件驱动、3 项固定菜单、左键双击还原、动态 tooltip、`TaskbarCreated` 重新注册、`NIM_DELETE` 幂等清理 → **202/204 覆盖**。
- `theme/motion.rs`：有限时长动效原语（冷启动点火、按钮扫光、临界阻尼弹簧、popover 脉冲、回合起始扫光、peer 锁定反馈）、`reduce_motion` 0ms 收敛、`ShellMotionSnapshot` → **204 覆盖**。
- `layout/{mod,view,events,navigation,session_tabs,compose,transcript,palette,files,peers,import_sessions,scratchpad,automation}.rs` → **205~213 覆盖**（细节遗漏见下）。
- `sidebar/{mod,peer_panel}.rs`：四级委派树、进行中多活/运行指示器、Peer 配对/撤销/共享工作区白名单、主机分组与筛选 → **206 覆盖**。
- `thread/{mod,annotations,watch_notice,table,watchdog,prompt_rail}.rs`：虚拟化列表、流式推送、Watch 协作脉络卡、Watchdog 时间线、批注高亮/选区浮条/气泡、表格横滚 + 灯箱、Prompt Anchor Rail → **203/207/210 覆盖**。
- `composer/{mod,usage_bar,slash,prediction,mention}.rs`：悬浮输入坞、多行灰字预测、`/` 与 `@` 覆盖层、排队模式、执行计划条、用量上下文栏、模型/思考/模式 popover → **202/208 覆盖**。
- `cards/mod.rs`：Myers Diff、工具调用行/合并卡、过程折叠、交互卡片（审批/问答/计划）→ **209 覆盖**。
- `right_panel/{mod,files,btw,scratchpad}.rs`：4 永久 tab + 子段路由、跨会话审批、只读对照/Diff 编辑、Library 双列缩略图 + HTML 快照、Context token 明细、BTW 两阶段、Scratchpad → **211/212 覆盖**。
- `settings/` 13 文件：8 分区 3 分组、外观/引擎/工作区/归档/后台/Peers/Usage/Monitor、QR 编码器（`qr.rs`）、自动更新 → **214/215 覆盖**。

---

## 2. 遗漏点与隐蔽高风险耦合（附文件/行号 → 建议归单）

### → `201`（启动壳/CLI，路线图只写了 `AutomationConfig`）

- `window/mod.rs:181-273` `LaunchConfig::from_env_and_args/parse_args`：**11 个非自动化 CLI 参数** `--theme/--width/--height/--native-titlebar/--custom-titlebar/--tab/--sidebar-collapsed/--right-collapsed/--right-open/--lifecycle-mode/--watch-parent-pid`，`--theme` 还需与持久化主题偏好做「显式覆盖不落盘」分支（`main.rs:1277-1290` `apply_theme_mode_ephemeral`）。
- 环境变量 3 个：`WORKBENCH_NATIVE_TITLEBAR`（`window/mod.rs:183`）、`WORKBENCH_BACKDROP` / `WORKBENCH_MICA`（`window/mod.rs:53-54`）。路线图完全未列环境变量面。
- `main.rs:77-126` `AutomationConfig` 19 字段与 `resolved_db_path()` 的 M0/M1 判定规则（`scenario_explicit|replay_stream|sample_memory_out|replay_bench_out` → 无 DB）必须 1:1 复刻，否则 `--stress-*` 与 replay 行为漂移。
- `main.rs:99-120` `default_sqlite_db_path` + `macos_data_dir`（macOS `~/.local/share` → `~/Library/Application Support` 迁移规则，单测 `wo_072`）。
- `main.rs:159-187` `open_workspace`（Shift+click 终端）与 `layout/navigation.rs:3803-3938` `terminal_command_candidates/folder_command_candidates` 是**两套重复且不一致的平台启动逻辑**（`open_workspace` 在 Windows 忽略 `terminal` 参数，未用 `wt.exe`）。建议 201 收敛为单一平台启动模块，否则 201/216 各写一半。
- `main.rs:137-145` `is_fullscreen_shortcut`（F11 / macOS `Cmd+Ctrl+F`）与 `main.rs:127-133` `shortcut_label`（`Ctrl+` → `⌘+`）。
- `main.rs:518-530` `clear_cli_lifecycle_override`：用户运行期改过后台模式后，CLI `--lifecycle-mode` 不再覆盖；非 Windows 强制 `DesktopCoupled`（`main.rs:1319-1323`）。

### → `202`（Windows 平台补丁，5 项之外）

- `window/mod.rs:600-690` `render_window_controls/caption_button`：Windows 11 **Snap Layouts** 依赖 `WindowControlArea::Min/Max/Close` → `HTMINBUTTON/HTMAXBUTTON/HTCLOSE`；非 Windows 才用 `on_click` 手工最小化/缩放/关窗。补丁清单未提命中测试保真。
- `window/mod.rs:417-447` `attach_drag_behavior`：非 Windows 自绘标题栏的双击最大化/全屏、`start_window_move`、右键 `show_window_menu`。
- `main.rs:1` `windows_subsystem = "windows"`（release 无控制台）+ `navigation.rs:3880-3900` / `layout/mod.rs:4180-4186` `CREATE_NEW_CONSOLE` 回退。

### → `204`（主题/窗口壳/托盘）

- `theme/mod.rs:720-771` `UiPreferences`：**45+ 字段的 `.conf` 持久化 schema**（`pinned_threads/detached_threads/hidden_workspaces/unread_threads/session_tabs/session_nav_mode/remote_access_enabled/peer_share_channel/custom_public_addr/humorous_process_copy/prompt_prediction_enabled/watchdog_*/default_approval_mode/new_session_model_policy/manual_default_models/last_used_models/default_thinking_levels/last_new_session_modes/main_content_width/sidebar_width` 等）+ `theme/mod.rs:2521+ UiPreferencesState` legacy 兼容/clamp。路线图只写「Theme 令牌/15px/动效」，未把**偏好持久化层**列为交付物；它是 204↔206↔208↔211↔214↔215 的共享状态源。
- `theme/mod.rs:3631-3670` `FocusRingRegistry` / `with_neutral_focus`（键盘焦点环体系）无 ticket 承接。
- `theme/mod.rs:3484-3640` `ToastController/ToastItem/ToastTone`（含 `show_with_action` 撤销 Tab、`active_key/active_seq` 去重）**实际位于 theme/mod.rs 而非 cards/mod.rs** → 209「告警去重 Toast」与 204 撞文件。
- `window/mod.rs:389-415` `effective_chrome_mode` / `secondary_window_needs_custom_titlebar`：Linux Wayland/GNOME CSD（`Decorations::Client`）强制自绘 chrome；设置窗也要 `render_secondary_window_titlebar`（458-514）+ `render_client_resize_handles`（517-590，8 向边角缩放）。216 只写 Linux 毛玻璃，**CSD 自绘标题栏/缩放边未归单**。
- `window/mod.rs:35-58` `Backdrop::{Acrylic,Mica,Opaque}` 三态 + `appearance_for`（Win Dark→MicaAlt / Light→Mica；Linux 默认 Opaque；`mica_enabled()` 还决定 `theme/mod.rs:1936/2004/3387/3883` 与 `view.rs:3448/4083` 的 6 处着色）。`WORKBENCH_MICA` 为 legacy 开关。
- `layout/view.rs:2622-2650` `render_pipeline_label()` / `dual_kawase_status_label()`：渲染管线诊断标签 + `GPUI_FILTERS=1/0`（Linux 3 槽金字塔）—— 路线图 200/216 均未提 UI 中有此开关展示。
- 托盘细节：`tray.rs:186 build_tray_tooltip`（随后台模式/窗口隐藏变化）、`WM_LBUTTONDBLCLK`、`TaskbarCreated` 重新注册 —— 204 描述过粗，建议在单内列验收项。

### → `205`（骨架/桥接，遗漏最多）

- `layout/view.rs:213-301` `ShellShortcutGuard` + `decide_global_shell_shortcut`：**capture 相位单点全局快捷键**（`Ctrl+,` / `Ctrl+K` / `Ctrl+N` / `Ctrl+Shift+N` / `Ctrl+O`，12 个 guard 阻断条件）。205 未列。
- `layout/view.rs:332-412` `decide_main_window_esc_action`（**18 层 Esc 优先级栈**）+ `view.rs:574-586 has_blocking_modal_overlay`（11 个阻断层）+ `view.rs:3480-3500 TextSelection::activate_scope` 模态选区隔离。
- `layout/compose.rs:4745-4790` 会话标签模式快捷键：`Ctrl+Tab` / `Ctrl+Shift+Tab` / `Ctrl+1..9` / `Ctrl+Shift+T` 恢复关闭标签（要求 composer 未聚焦）+ `SessionTabMenuState::ChildDropdown` ↑/↓/Enter/Esc（4718-4741）。
- `layout/compose.rs:4778-4790` + `view.rs:421-450 collect_visible_f6_regions`：F6 / Shift+F6 区域焦点循环（空态不挂 Transcript）。
- `layout/view.rs:4279-4310 / 4361-4400`：分隔条键盘可达（聚焦后 ←/→ 步进 16 DIP、Home 复位）+ 双击复位；`layout/mod.rs:5767-6010` 中间栏宽度分隔条（`wo_063` 安全缓冲/静默透明度）。205 只写「外移防误触拖拽线」。
- `layout/view.rs:1115-1185`：无输入聚焦时 `Ctrl+C` 复制窗口选区 + 单键 `Q`（引用）/ `A`（批注）/ `B`（送 /btw）。
- `layout/view.rs:90-135 shell_metrics` + `153-210 compute_header_plan`：响应式断点 `DRAWER_WIDTH=440 / TREE_WIDTH=248 / RAIL_WIDTH=56 / MIN_CANVAS=784 / DOCK_MIN_WIDTH=1280`，右栏 <1280 变抽屉、侧栏自动折叠、顶栏预算逐级降级（`compact<900`、隐藏 workspace/search/memory 标签、隐藏零计数信号）、冷启动 `vw>=1560` 且有 pending 自动开右栏（`view.rs:3381-3390`）。
- `layout/view.rs:3443-3520` **渲染期全局状态总线**：每帧 `cx.set_global` 10+ 个临时全局（`ComposerAgyModeState / ComposerUsageMetricsState / ComposerLongSessionState / ComposerCodexRateLimitsState / ComposerQuotaVisualState / ComposerModelSyncState / ComposerPopoverViewportState / MentionMenuOverlayState / SlashMenuOverlayState / ConfirmedSlashCommandState`）供子渲染读取。这是 205 信号桥重构的最大隐蔽耦合，NSH 下必须改为 props/signals。
- `layout/mod.rs:548-600 MainShellBridge` + `main.rs:560-700` 跨窗 `cx.defer` 桥（monitor live gate、default harness、session nav mode、theme、background host、peer unpaired cleanup、new thread in workspace）。
- `layout/view.rs:3399-3420` 真实 render cadence / delta-to-paint 埋点（`--replay-bench-out`）属于 205/217 交界，需明确归属。

### → `206`（左侧栏）

- `sidebar/mod.rs:430-600` **Needs You 置顶收件箱投影**（`NeedsYouSource`、`NEEDS_YOU_PINNED_LIMIT=3`、`UncertainRemoteHost`、`remote_host_pending_truth_label`）。
- `sidebar/mod.rs:712-1008` 工作区可见根懒加载分页（`WORKSPACE_DEFAULT_VISIBLE_ROOTS=5`）、`SIDEBAR_RECENT_CHILDREN_LIMIT=5`、`select_visible_children`、`classify_descendant_progress`（进度桶）。
- `sidebar/mod.rs:81-215 ThreadDragThresholdTracker` + `7454/8637/8965/9335 on_drag(DraggedThreadRef)` + 右键「引用到草稿」`attach_draft_reference`（6 DIP 阈值、拖拽抑制 click、drop 不切会话）。路线图仅在 200 疑难项 5 提 `DraggedThreadRef`，**206 交付清单里没有**。
- 6 个侧栏/顶栏菜单：`sidebar/mod.rs:9599 render_thread_context_menu`、`10864 render_workspace_context_menu`、`10573 render_add_workspace_menu`、`10709 render_new_thread_harness_menu`，`thread/mod.rs:3691 render_workspace_quick_menu`、`4086 render_header_more_menu`；状态机字段在 `layout/mod.rs:1424-1432`。
- `navigation.rs:1084-1335` 未读/置顶/脱离父子（detach）/隐藏工作区（`hide_workspace_from_sidebar`）语义。

### → `207`（主对话流）

- `layout/events.rs:982-1008` + `layout/compose.rs:188-212` `DisconnectBannerState::{PendingCheck,RetryPrompt}` 断连横幅（中断回合的「检查中/重试」提示）。
- `thread/mod.rs:1696-1750 DetachedUpdates` / `1993 jump_to_bottom_label`、`layout/transcript.rs:3357/3383` 上/下边界**自动双向历史分页**、`thread/mod.rs:2165 show_load_earlier_banner`、阅读锚点快照/恢复（`top_anchor_snapshot/restore_top_anchor_snapshot`，分页 prepend 时迁移展开状态 `migrate_expanded_tool_groups_for_prepend`）。
- `thread/mod.rs:3212-3240 QuickStartMode` + `6330 parse_pi_not_signed_in_notice`（Pi 未登录 CTA → `layout/mod.rs:4211 launch_pi_login_terminal`，各平台终端候选 `layout/mod.rs:3907-3965`，macOS 用 `osascript`）。
- `thread/mod.rs:6659 can_show_user_message_edit_button`（用户消息编辑重跑）。
- `thread/mod.rs:343-500 is_hidden_background_task_settlement_notice`（隐藏后台任务结清提示）+ `8630-8655` 运行中页脚计时文案。
- `layout/events.rs:20-60 apply_sequenced_event_batch` + `event_seq_guard`（序号去重/丢失重同步）——60 tok/s 桥接的接收端语义，207/205 需明确归属。

### → `208`（输入坞）

- 附件/引用/批注 chips 全组：`composer/mod.rs:3652 render_annotation_shelf`、`4306 render_annotation_cards_slot`、`4478 render_image_chips_slot`、`4603 render_file_chips_slot`、`4703 render_confirmed_slash_chip_slot`、`4810 render_reference_chips_slot`；剪贴板文件/图片粘贴（`layout/compose.rs:5598 ClipboardEntry::ExternalPaths`、`compose.rs:4919-4928 Ctrl+V` 图片拦截）、OS 文件拖入（`composer/mod.rs:2424`、`thread/mod.rs:2375`）。
- `composer/mod.rs:1229 render_permission_mode_chip`（Codex 权限模式 / agy 执行模式 chip）+ `5011-5760` 五个 popover（Plus/Harness/Model/Thinking/AgyMode）+ `1823 toggle_composer_menu`。
- `composer/prediction.rs:76-82 alt_cycle_step` + `layout/compose.rs:4910`：**Alt+[ / Alt+]** 循环采纳预测；建议表按 owner 隔离、尾延迟重置、生命周期水位线（`observe_lifecycle`）。
- `composer/slash.rs` 的**提示词模板管理器模态**（3 字段头 harness/model/thinking、新建/编辑/删除、`pending_slash_template_delete_confirm` 危险确认）与 `settings/pages/engines.rs:1238` 的模板管理是**同一份 `slash_templates` 的两个编辑入口**（双向同步 `SlashTemplatesUpdated`），208/214 均未写此约束。
- `composer/mod.rs:600-612 build_composer_placeholder`（running/queued 动态占位，macOS Cmd vs Ctrl 变体）、`619-810 DockCapKind/build_dock_cap_presentation` 排队顶盖、`950 format_composer_status_strip`、`630-660` 执行计划状态 + `ComposerLongSessionState`（长会话策略由 214 配置、208 渲染）。
- `composer/usage_bar.rs:1475-1860` 五个 popover 的 `capture_any_mouse_down` 互斥 + 外部点击关闭 + 抗重开顺序；`1081-1160` Codex 5h/周窗口标签与 **Windows `FileTimeToSystemTime/SystemTimeToTzSpecificLocalTime` / unix `localtime_r`** 本地时间换算。

### → `209`（卡片）

- `cards/mod.rs:990-1257 ToolGroupKind/ToolGroupAggregateStatus/summarize_tool_call_group` + `2142-2349 TurnProcessSummary/summarize_turn_process/render_turn_process_card`：**聚合统计与趣味文案池** `pick_humor_quip/HumorCopyPool`（受 `humorous_process_copy` 偏好控制，174 条文案）。209 只写「审批/问答/Myers Diff/计划/Toast 去重」。
- `cards/mod.rs:171-208 plan_diff_render_lines(max_lines)` 折叠 + `3193-3230 approval_target_supports_session_allow / session_approval_submission_note`（会话级放行粒度）。
- `cards/mod.rs:5192/5231` 两条静态结构守护（禁重壳、SVG 必须 tinted、focusable 行禁重复 `.on_key_down(`）——属 217 静态守护清单。

### → `210`（表格/灯箱/批注/Rail）

- `thread/annotations.rs:1169 parse_legacy_xml_annotations_for_display`（旧版 XML 批注兼容）+ `31-207 AnnotationReachability / DiffAnchor / has_stale_annotations / blocked_diff_target` + `navigation.rs:647 rebind_diff`（失效批注锚点重绑）。
- `thread/annotations.rs:2483 render_anchor_jump_pills` + `1950 render_selection_action_pill`（与 205 的 Q/A/B 单键联动）。
- `thread/table.rs:338-400 decide_inline_table_wheel` + `606 transcript_table_markdown_extensions`（因 gpui-base 内置表格无滚动条且忽略 Shift+Wheel 才自研）+ `815 TableLightbox`。
- `thread/prompt_rail.rs:59-160 PromptAnchorTickState/should_show_prompt_anchor_rail/compute_active_prompt_anchor_id`。

### → `211`（右侧 440 DIP）

- `right_panel/mod.rs:219-239 SessionSubTab::{Context,Btw,Background}`：**「会话→后台」子页**（`render_background_page`，`AgyBackgroundTaskItem/AgyBackgroundSubagentItem`、`bg_running_count`，WO-149 后台任务/监听结清）。211 只写「Context」。
- `right_panel/files.rs:2962-3230 RemoteFileBrowserState/RemoteFilePreviewMeta`：**远程主机文件树与只读预览**（`layout/files.rs` 有「remote-session guard 绝不读本地盘」）；`1490 extract_at_file_mentions` 资产聚合。
- `right_panel/files.rs:1047-1280 detect_headless_browser/build_headless_screenshot_args` + `914-990 html_thumb_cache_dir/html_snapshot_cache_path/file_cache_fingerprint`：HTML 快照依赖**本机无头浏览器探测 + 磁盘缓存指纹**（跨平台外部进程依赖，应并入 216 核对）。
- `right_panel/files.rs:1281-1490 build_reveal_command_spec/open_file_in_os/reveal_file_in_os` + `strip_windows_verbatim_prefix`；`layout/files.rs` 右键 `@` 路径引用（带 IME guard）；`layout/files.rs:1-12` 懒加载单层目录 + 512 KiB 预览上限 + 二进制检测。
- `right_panel/mod.rs:718-1040 ContextTokenBreakdown/MountedContextItem/collect_mounted_context_items/compute_context_token_breakdown` + `739 MountedContextAction` + `825 context_dismiss_scope_key`。
- `right_panel/files.rs:49 GitGroup` + `navigation.rs:496-650 refresh_git/more_diff_lines/edit_diff/finish_diff/remove_diff`（Git 子页与 Diff 行批注编辑）。

### → `212`（BTW / Scratchpad）

- `right_panel/btw.rs` 两阶段队列/会话 + `layout/transcript.rs:802-1390` 全部 btw 方法（`cite_btw_conclusion_to_main_composer` 结论回填主输入坞、重试/停止/清空、`bind_scope/matches_scope` 按 host+thread 绑定作用域、`active_btw_queue_key`）。
- `layout/scratchpad.rs` + `right_panel/scratchpad.rs`：**三向冲突模态** `scratchpad.send_conflict`（Esc 栈/阻断层之一）、`global_scratchpad_drafts` SQLite 表、剪贴板文件/图片粘贴（`scratchpad.rs:418 ClipboardEntry::ExternalPaths`）。

### → `213`（Ctrl+K / 导入）

- `layout/palette.rs:57-230` 23 条 `PALETTE_COMMANDS` 规格 + 五域搜索（标题/正文 FTS5、`>` 命令模式、Tab `cycle_palette_scope`、IME guard）；`layout/import_sessions.rs` 扫描/勾选/批量幂等导入/去重键 + `wo_006_palette_and_shortcut_guard_cover_import_modal` 守护。
- 注意：新增任何用户功能都要在 `PALETTE_COMMANDS` 登记，属跨单共享登记表（见 §3）。

### → `214`（设置主壳）

- `settings/mod.rs:3661-3720` 设置窗快捷键：capture 相位 Esc + **`Ctrl/Cmd+W` 关设置窗**（同时 `stop_monitor_live_polling` + 清 `pairing_countdown_task`）；`3708 decide_settings_esc_action` 五层（IME→危险确认→未保存回滚→Toast→关窗）。214 未列。
- `settings/pages/background.rs` 实际含三块：DesktopCoupled/BackgroundHost 模式、**长会话策略**（阈值 650/750/800 + 自动续接 2/3/5 + fact 开关）、**看门狗**（超时 60..900s、judge 引擎/模型、自动唤醒父会话）+ 设置窗内「彻底退出」按钮（`settings/mod.rs:3286 request_explicit_quit`）。
- `settings/state.rs:253-350 DraftFieldGuard<T>`（字段级保存/脏检查/防抖）+ `591-1047 SettingsSnapshot` + `1146-1390 should_forward_core_event/filter_core_event_for_settings`（明确排除高频流事件）+ `1391-1500 plan_settings_open/plan_dual_window_close`。
- `settings/updater.rs:10 env!("SB_APP_VERSION")` + `main.rs:1355-1370` 启动 5 秒静默检查 + `layout/view.rs:2195/3952 format_update_pill_label` **主窗顶栏更新 pill**（205↔214 跨窗可见 UI）。
- `settings/pages/appearance.rs:25-395` 实时排版预览（正文 150-240 / 代码 130-220 数值输入 + clamp + 「当前生效」状态）+ 密度/减弱动态/趣味文案/预测/会话导航模式/自动更新开关。
- `settings/pages/engines.rs:1238` 引擎路径探测/重置、默认模型策略（manual/default）、默认思考档位、默认审批模式、**`/` 提示词模板管理**（与 208 双入口）。

### → `215`（Peers / Usage / Monitor）

- **双配对协议**：`sbpair2:`（一次性、带权限签名、QR）与 `sbpair1:`（桌面本地写库）+ 旧版 `wbpair2:/wbpair1:` 兼容（`settings/pages/peers.rs:781-890`、`settings/mod.rs:387/3357` 明确「桌面消费框仅支持 sbpair1」）。215 只写「QR 配对/授权粒度」。
- `settings/state.rs:352-430 PeersSettingsTab/PeerShareChannel`（relay/lan/tailscale/custom）+ `peers.rs:279-335 validate_custom_public_addr/resolve_channel_pairing_transport` + `peers.rs:39-75` sb-relay 中文部署提示文案（与 `crates/relay` CLI 参数强绑定）。
- `SettingsEvent::McpBridgeStatusUpdated`（**MCP 桥接状态**）、`PeerRelayConfigUpdated/PeerRelayStatusUpdated`、`SharedWorkspaceToggled`（共享工作区白名单）在 Peers 页可见，215 未列 MCP 桥。
- `settings/pages/usage.rs:313-360` 5h/周窗口回算公式（`estimate_quota`，与 `composer/usage_bar.rs` 同公式两处实现）+ 本地窗口花费采样；`monitor.rs` 5 秒采样仅在页可见时运行 + 进程树峰值/回收门禁原因（`ProcessReclaimReport`）+ `layout/mod.rs:548 MainShellBridge.monitor_live_gate` 与主窗内存轮询联动。

### → `216`（跨平台）

- macOS：`layout/navigation.rs:2277 WorkbenchShell::launch_workspace`（osascript）、`layout/mod.rs:3907-3965` pi 登录 macOS `osascript`、`navigation.rs:3846-3858` iTerm/Ghostty/Terminal 探测、`right_panel/files.rs:1350-1360` `open` / `open -R`、`composer/mod.rs:225-228/599-604` Cmd 文案、`settings/mod.rs:191-232` 与 `composer/usage_bar.rs:1104-1160` Windows `GetLocalTime`/`FileTimeToSystemTime` vs unix `localtime_r`、`theme/mod.rs:3822-3833` Linux 字体栈偏好测试。
- Linux CSD：`window/mod.rs:389-415` 强制 custom chrome + `517-590` 客户端缩放边 + `458-514` 设置窗自绘标题栏 —— 216 未列。
- `layout/view.rs:2622-2650` `GPUI_FILTERS=1/0` 环境变量与管线标签 —— 216 未列。
- Windows 专有：`navigation.rs:3880-3900 CREATE_NEW_CONSOLE`、`right_panel/files.rs:91/1237/1392 strip_windows_verbatim_prefix`。

### → `217`（测试/静态守护）

- 路线图只写「15px 静态守护」，实际存在 **约 40+ 处 `include_str!` / `CARGO_MANIFEST_DIR` 源码扫描型守护测试**，与 GPUI 源码写法强耦合，迁 NSH 后会失效或假绿，必须单列退役/改写清单：
  - `theme/mod.rs:5078 collect_app_prod_rs_files` / `5177 find_sub_15px_font_violations` / `5266 wo_003_app_source_contains_no_sub_15px_font_sizes`（硬断言 `files.len() >= 30`，并对 `Input::new/Textarea::new/TextView::new` 检查 `.inline_code_style`）。
  - `cards/mod.rs:5192/5231`；`composer/mod.rs:6684/6855`；`composer/usage_bar.rs:3710/4340/4482`；`layout/session_tabs.rs:2589/2603/2786`；`layout/import_sessions.rs:1533`；`layout/tests.rs` ≥15 处（`3548 r_073_n1_single_point_shortcut_guard…`、`5433 wo_005_f1_shortcut_guards…`、`5912 wo_005_r005_p0_enter_guards_f6_bindings…`、`6485/6886 lightbox modal keys` 等）。
  - 平台专属测试：`layout/tests.rs:5325/5410`、`layout/mod.rs:3997+` pi 登录防注入、`main.rs:1460+`（macOS 数据目录 / 全屏快捷键 / CLI 解析）。
- 自动化无窗早退分支：`main.rs:1250-1300 --stress-generate-only`（生成后直接 `return`，不建窗口）——217 需覆盖。
- `layout/automation.rs`：M0 replay 流式、M1 stress、`sample_current_process_memory`、`ActiveReplayBench`（与 205 的 render cadence 埋点配合）。

### 文档/盘点漂移（建议 200 阶段刷新）

- 路线图「50 文件 141,956 LOC」与实际不符：实测 **148,669 行（+6,713）**。`main.rs` 1,678（表 1,593）、`sidebar/mod.rs` 15,869（15,226）、`thread/mod.rs` 10,896（10,511）、`theme/mod.rs` 5,687（5,210）、`layout/tests.rs` 8,409（7,785）、`right_panel/files.rs` 8,329（7,955）、`settings/mod.rs` 5,076（4,791）、`settings/pages/peers.rs` 7,557（7.3k）、`composer/mod.rs` 7,053（6,844）、`cards/mod.rs` 5,304（5,096）、`layout/mod.rs` 4,252（4,035）、`layout/compose.rs` 5,892（5,641）、`layout/events.rs` 2,556（2,541）、`layout/navigation.rs` 4,176（3,989）、`layout/session_tabs.rs` 2,798（2,712）、`layout/transcript.rs` 3,391（3,209）、`composer/usage_bar.rs` 4,493（4,260）、`right_panel/mod.rs` 4,477（4,312）。工作量估算偏低。

---

## 3. Stage 2 并行拆单文件冲突预警

- **`theme/mod.rs`（5,687 行）是最大冲突面**：`UiPreferences` schema + `ToastController` + `FocusRingRegistry` + 15px 扫描器 + theme tokens + `mica_enabled()` 6 处着色。204 独占但 205/206/208/209/211/214/215 都要增删 `UiPreferences` 字段或读 `GpuiTheme`。→ 204 先冻结「`UiPreferences` 字段 + `.conf` 序列化契约」，其余单只读；209 的 Toast 改动与 204 串行。
- **`layout/mod.rs`（4,252 行）`WorkbenchShell` god struct**：`1258-1560` 含 6 个菜单字段、`drag_tracker`、`focus_rings`、`bench_state`、btw/annotation/scratchpad 状态、`MainShellBridge` 注册。205 拥有该文件，206/207/208/210/211/212/213 都要加字段/方法 → **Stage 2A/2B 并发必冲突**。建议 205 先把 shell 状态拆成按域子结构（`SidebarState/ComposerState/RightPanelState/ThreadState`）或强制各单只新增独立 `layout/<domain>.rs`，不碰 `mod.rs` struct 字面量。
- **`layout/view.rs`（4,732 行）`render()` 单函数编排**：顶栏、三栏、overlay 栈、渲染期 `cx.set_global` 总线、Esc 栈、快捷键守卫、resizer 键盘、Toast 顶部偏移、update pill 全在一处（`3368-3520`+）。205/206/207/208/209/210/213 都会改 render 顺序 → 建议 205 拆成分域子渲染后再扇出。
- **`layout/compose.rs`（5,892 行）**：208 拥有，但 205（F6/Ctrl+Tab/`ShellShortcutGuard` 字段）、207（`editing_user_message`）、212（scratchpad 发送冲突）、213（palette 打开态）都改同文件；`ShellShortcutGuard`（`view.rs:213`）字段被 205/206/207/210/213 共同扩展，`decide_main_window_esc_action` 18 参签名与 `MainWindowEscAction` 枚举（`view.rs:308-412`）每加一个弹窗都要改 205。
- **`layout/events.rs`（2,556 行）单一 `CoreEvent` 订阅者 `apply_core_event`**：207（对话流/断连横幅）、208（usage/quota/plan）、211（审批/对比/Git/后台任务）、212（btw）、215（peers/relay/MCP/monitor）都往同一函数加分支 → 强建议按事件域拆文件，否则 2B 5 单并发必冲突。
- **`layout/navigation.rs`（4,176 行）**：206（右键菜单/会话标签/重命名/归档/隐藏工作区）、211（diff 编辑/rebind/审批决定 `decide`/`review_request`）、205（session tab 快捷键/路由 `open_right_route`）。
- **`layout/session_tabs.rs` + `sidebar/mod.rs`**：205（标签栏）与 206（侧栏树）共享 `SessionNavMode` 与 `pinned/detached/unread/session_tabs` 偏好字段。
- **`layout/transcript.rs`（3,391 行）**：207 拥有，但 208/212 的 btw 队列/会话方法全部写在 `802-1390`，210 的批注/缩略图缓存也在此 → 建议 212 把 btw 逻辑迁回 `right_panel/btw.rs` 或独立模块。
- **`composer/mod.rs`（7,053 行）**：208 拥有，但 212（草稿按钮 + `COMPOSER_SCRATCHPAD_BUTTONS_EXTRA_WIDTH` 217）、210（批注 shelf/cards slot）、207（引用 chips / `DraggedThreadRef` drop）。`composer/usage_bar.rs`（4,493 行）与 `settings/pages/usage.rs` 共享回算公式（`estimate_quota` 两处实现）。
- **`settings/state.rs` + `settings/mod.rs`**：214 与 215 共享 `SettingsSnapshot/SettingsEvent/DraftFieldGuard`，peers 页事件量巨大（`SettingsEvent` 30+ 变体）→ 214 先冻结骨架或把 peers 事件拆分到 215 独立文件。
- **`right_panel/mod.rs`（4,477 行）**：211 拥有 Review/Files/Context，但 212 的 Btw 挂在共享枚举 `SessionSubTab::Btw` 与 `RightPanelRoute` 上。
- **跨单共享登记表**：`layout/palette.rs PALETTE_COMMANDS`（23 条，213 拥有但 206/208/211/214 新增功能需登记）、`ShellShortcutGuard` / `MainWindowEscAction` / `has_blocking_modal_overlay`（205 拥有，全员扩展）、`layout/mod.rs:1424-1432` 菜单字段（205/206/207 共享）。
- **双入口/跨窗功能**：`settings/pages/engines.rs` ↔ `composer/slash.rs`（slash 模板两处编辑）；`settings/updater.rs` ↔ `layout/view.rs` 顶栏 update pill；`settings/pages/background.rs` ↔ `composer` 长会话状态；`settings/pages/peers.rs` ↔ `layout/peers.rs` ↔ `sidebar/peer_panel.rs`（三处 peers UI + 共享 `SettingsEvent`）。
- **平台启动/探测逻辑四散**：`main.rs:159-187 open_workspace`、`layout/navigation.rs:3803-3938 terminal/folder candidates`、`layout/mod.rs:3907-3965 pi 登录终端`、`right_panel/files.rs:1281-1490 open/reveal`、`right_panel/files.rs:1047-1280 无头浏览器探测`、`window/mod.rs:389-590 chrome/CSD` —— 202/204/211/216 四处交叉，建议先收敛为单一平台能力模块再由各单调用。
