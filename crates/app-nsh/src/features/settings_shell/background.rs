//! Background Host, Tray Close Policy, Watchdog 2.0, Long-Session Auto-Maintenance, and
//! Explicit Process Exit controls (`SettingsSection::Background`, `WO-214`).
//!
//! Dispatches `UiIntent::ToggleBackgroundMode`, `UiIntent::UpdatePreferencePatch(WatchdogConfig)`,
//! `UiIntent::DispatchCore(UpdateLongSessionPolicy)`, and `UiIntent::ExplicitQuit`.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::{UiCommand, WatchdogConfig, WatchdogJudgeConfig};
use workbench_core::model::{HarnessKind, LongSessionPolicyConfig};
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, UiIntent, UiPreferencePatch};
use crate::theme::{MIN_DANGEROUS_HIT_SIZE, NshTheme, ToastTone, with_neutral_focus};

use super::shell::{
    render_choice_pill, render_inspector_row, render_inspector_section, render_kv_row,
    render_segmented_tray, ui_font_px,
};
use super::state::SettingsShellState;

pub fn render_page(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
) -> AnyElement {
    let ui_font = ui_font_px(theme);
    let bg_enabled = cx.store.signals.background_host_mode.get();
    let prefs = cx.store.preferences.get();
    let watchdog = prefs.watchdog_config();
    let long_session = cx.store.model.borrow().long_session_policy.clone();
    let err_sig = theme.signal(SignalPriority::Error);
    let press_danger_bg = theme.press_danger_bg();
    let cx_quit = cx.clone();

    view()
        .test_id("settings-page-background")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(20.))
        .when(!cfg!(windows), |page| {
            page.child(render_inspector_section(theme, "主窗口关闭策略", None).child(
                view().pt(px(10.)).child(
                    text("当前平台没有系统托盘。关闭主窗口会保存草稿、停止受管进程并退出应用。")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            ))
        })
        .when(cfg!(windows), |page| {
            page.child(
                render_inspector_section(
                    theme,
                    "主窗口关闭策略",
                    Some("立即同步主窗 ClosePolicy、Windows 系统托盘图标并持久化至 SQLite"),
                )
                .child(
                    view()
                        .pt(px(12.))
                        .pb(px(10.))
                        .flex()
                        .flex_row()
                        .gap(px(12.))
                        .child(render_close_policy_card(
                            "settings-bg-mode-desktop",
                            false,
                            bg_enabled,
                            "关闭主窗即退出应用",
                            "DesktopCoupled · 退出时立即结束托盘与全部受管 Harness 子进程，零后台常驻。",
                            cx,
                            theme,
                        ))
                        .child(render_close_policy_card(
                            "settings-bg-mode-tray",
                            true,
                            bg_enabled,
                            "后台托管保留托盘与 Core",
                            "BackgroundHost · 隐藏至系统托盘，保持 CoreRuntime、后台观察与远程服务在线。",
                            cx,
                            theme,
                        )),
                )
                .child(render_kv_row(
                    theme,
                    "当前持久化策略",
                    if bg_enabled {
                        "BackgroundHost（后台托盘常驻）"
                    } else {
                        "DesktopCoupled（关窗即完全退出）"
                    },
                    false,
                )),
            )
            .child(
                render_inspector_section(theme, "双窗关闭与托盘交互语义", None)
                    .child(render_kv_row(
                        theme,
                        "仅关闭设置窗口",
                        "仅销毁当前设置窗口并停止运行监控轮询，不影响主窗口或后台任务",
                        false,
                    ))
                    .child(render_kv_row(
                        theme,
                        "关闭主窗口时设置窗行为",
                        "自动刷盘主窗输入草稿并一并关闭设置窗，绝不遗留孤儿设置窗",
                        false,
                    ))
                    .child(render_kv_row(
                        theme,
                        "托盘恢复主窗（后台模式）",
                        "双击托盘图标或点击「打开薛定谔的魔盒」随时重建主窗口并恢复上次活动会话",
                        false,
                    ))
                    .child(render_kv_row(
                        theme,
                        "托盘右键快捷菜单",
                        "「打开薛定谔的魔盒」 / 「切换后台模式」 / 「彻底退出」",
                        false,
                    )),
            )
        })
        .child(render_watchdog_section(cx, state, theme, &watchdog))
        .child(render_long_session_section(cx, state, theme, &long_session))
        .child(
            render_inspector_section(theme, "进程退出控制", None).child(
                view()
                    .pt(px(12.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        view()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                text("立即彻底退出薛定谔的魔盒")
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text),
                            )
                            .child(
                                text(if cfg!(windows) {
                                    "刷盘草稿、撤销系统托盘图标、关闭双窗并终止全部受管子进程。"
                                } else {
                                    "保存草稿、关闭双窗并终止全部受管子进程。"
                                })
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                            ),
                    )
                    .child(with_neutral_focus(
                        view()
                            .test_id("settings-explicit-quit-app")
                            .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                            .px(px(14.))
                            .h(px(36.))
                            .rounded(theme.r_control)
                            .cursor_pointer()
                            .bg(err_sig.bg)
                            .border_1()
                            .border_color(err_sig.border)
                            .hover(move |s| s.bg(err_sig.dot.opacity(0.22)))
                            .active(move |s| s.bg(press_danger_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .on_press(move || {
                                cx_quit.store.signals.monitor_live_enabled.set(false);
                                cx_quit.dispatch(UiIntent::ExplicitQuit);
                            })
                            .child(
                                text("彻底退出")
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(err_sig.ink),
                            ),
                        theme,
                    )),
            ),
        )
        .into_element()
}

fn render_close_policy_card(
    test_id: &'static str,
    target_enabled: bool,
    current_enabled: bool,
    title: &'static str,
    desc: &'static str,
    cx: &FeatureCtx,
    theme: &NshTheme,
) -> View {
    let selected = target_enabled == current_enabled;
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let cx_click = cx.clone();

    view()
        .test_id(test_id)
        .flex_1()
        .p(px(14.))
        .rounded(theme.r_control)
        .cursor_pointer()
        .bg(if selected { theme.active } else { theme.inset })
        .border_1()
        .border_color(if selected { theme.brand } else { theme.line })
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .on_press(move || {
            if cx_click.store.signals.background_host_mode.get_untracked() != target_enabled {
                cx_click.dispatch(UiIntent::ToggleBackgroundMode);
            }
        })
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text(title)
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .when(selected, |row| {
                    row.child(
                        text("✓")
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.brand),
                    )
                }),
        )
        .child(text(desc).text_size(ui_font).text_color(theme.text_muted))
}

fn dispatch_watchdog_patch(cx: &FeatureCtx, state: &Rc<SettingsShellState>, next: WatchdogConfig) {
    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::WatchdogConfig {
            timeout_secs: next.timeout_secs,
            judge_harness: next.judge.as_ref().map(|j| j.harness.code().to_owned()),
            judge_model: next.judge.as_ref().and_then(|j| j.model_id.clone()),
            auto_wake_parent: next.auto_wake_parent,
        },
    ));
    state.show_toast(ToastTone::Success, "已更新看门狗巡检策略");
}

fn render_watchdog_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    current: &WatchdogConfig,
) -> View {
    let mut timeouts = render_segmented_tray(theme);
    for (id, label, timeout_secs) in [
        ("watchdog-off", "关闭", None),
        ("watchdog-60", "1 分钟", Some(60)),
        ("watchdog-180", "3 分钟", Some(180)),
        ("watchdog-300", "5 分钟", Some(300)),
        ("watchdog-600", "10 分钟", Some(600)),
        ("watchdog-900", "15 分钟", Some(900)),
    ] {
        let mut next = current.clone();
        next.timeout_secs = timeout_secs;
        let selected = next == *current;
        let cx_c = cx.clone();
        let st_c = Rc::clone(state);
        timeouts = timeouts.child(render_choice_pill(id, label, selected, theme, move || {
            dispatch_watchdog_patch(&cx_c, &st_c, next.clone());
        }));
    }

    let mut judges = render_segmented_tray(theme);
    for (id, label, preset) in [
        ("watchdog-program", "仅程序 30s 观察（推荐）", None),
        (
            "watchdog-codex",
            "GPT-5.4 mini",
            Some((HarnessKind::Codex, "gpt-5.4-mini")),
        ),
        (
            "watchdog-agy",
            "Gemini 3.7 Flash",
            Some((HarnessKind::Agy, "gemini-3.7-flash")),
        ),
    ] {
        let mut next = current.clone();
        next.judge = preset.map(|(harness, model)| WatchdogJudgeConfig {
            harness,
            model_id: Some(model.to_owned()),
        });
        let selected = next == *current;
        let cx_c = cx.clone();
        let st_c = Rc::clone(state);
        judges = judges.child(render_choice_pill(id, label, selected, theme, move || {
            dispatch_watchdog_patch(&cx_c, &st_c, next.clone());
        }));
    }

    let mut wake = render_segmented_tray(theme);
    for (id, label, enabled) in [
        ("watchdog-wake-on", "开启", true),
        ("watchdog-wake-off", "关闭", false),
    ] {
        let mut next = current.clone();
        next.auto_wake_parent = enabled;
        let selected = next == *current;
        let cx_c = cx.clone();
        let st_c = Rc::clone(state);
        wake = wake.child(render_choice_pill(id, label, selected, theme, move || {
            dispatch_watchdog_patch(&cx_c, &st_c, next.clone());
        }));
    }

    render_inspector_section(
        theme,
        "会话卡死巡检（看门狗 2.0）",
        Some("触发后先观察 30 秒，有新活动自动取消，确认卡死后自动终止子会话"),
    )
    .child(render_inspector_row(
        theme,
        "巡检超时阈值",
        Some(SharedString::from(
            "子会话连续静默超过该时长后进入 30 秒观察期",
        )),
        timeouts,
        false,
    ))
    .child(render_inspector_row(
        theme,
        "二次确认模型（可选）",
        Some(SharedString::from(
            "模型复核在后台独立执行，不写入主对话流；请确保对应引擎可用",
        )),
        judges,
        false,
    ))
    .child(render_inspector_row(
        theme,
        "主会话卡死自动唤醒",
        Some(SharedString::from("检测到主会话长时间无响应时自动触发唤醒")),
        wake,
        true,
    ))
}

fn render_long_session_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    current: &LongSessionPolicyConfig,
) -> View {
    let mut threshold_pills = render_segmented_tray(theme);
    for (id, label, compact_permille, hard_permille) in [
        ("long-session-threshold-650", "65%", 650u16, 750u16),
        ("long-session-threshold-750", "75%（推荐）", 750u16, 850u16),
        ("long-session-threshold-800", "80%", 800u16, 900u16),
    ] {
        let mut next = current.clone();
        next.compact_threshold_permille = compact_permille;
        next.hard_threshold_permille = hard_permille;
        let selected = current.compact_threshold_permille == compact_permille;
        let cx_c = cx.clone();
        let st_c = Rc::clone(state);
        threshold_pills =
            threshold_pills.child(render_choice_pill(id, label, selected, theme, move || {
                cx_c.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::UpdateLongSessionPolicy(next.clone().normalized()),
                )));
                st_c.show_toast(ToastTone::Success, "已更新超长会话触发压缩水位");
            }));
    }

    let mut relay_pills = render_segmented_tray(theme);
    for (id, label, count) in [
        ("long-session-relay-2", "2 次", 2u32),
        ("long-session-relay-3", "3 次（推荐）", 3u32),
        ("long-session-relay-5", "5 次", 5u32),
    ] {
        let mut next = current.clone();
        next.seamless_relay_after_compactions = count;
        let selected = current.seamless_relay_after_compactions == count;
        let cx_c = cx.clone();
        let st_c = Rc::clone(state);
        relay_pills =
            relay_pills.child(render_choice_pill(id, label, selected, theme, move || {
                cx_c.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::UpdateLongSessionPolicy(next.clone().normalized()),
                )));
                st_c.show_toast(ToastTone::Success, "已更新累计压缩换棒阈值");
            }));
    }

    let mut fact_pills = render_segmented_tray(theme);
    for (id, label, inject) in [
        ("long-session-fact-on", "开启（推荐）", true),
        ("long-session-fact-off", "关闭", false),
    ] {
        let mut next = current.clone();
        next.inject_fact_files = inject;
        let selected = current.inject_fact_files == inject;
        let cx_c = cx.clone();
        let st_c = Rc::clone(state);
        fact_pills = fact_pills.child(render_choice_pill(id, label, selected, theme, move || {
            cx_c.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::UpdateLongSessionPolicy(next.clone().normalized()),
            )));
            st_c.show_toast(ToastTone::Success, "已更新工作区事实摘要注入偏好");
        }));
    }

    render_inspector_section(
        theme,
        "超长会话自动保养参数（按会话在底部栏开启）",
        Some("在各会话底部用量条右侧按需开启，仅在安全点调用官方 /compact"),
    )
    .child(render_inspector_row(
        theme,
        "触发压缩水位",
        Some(SharedString::from(
            "达到软水位且有在途子任务时先排空等待；达到硬水位（+10%）且主会话空闲时强制执行压缩",
        )),
        threshold_pills,
        false,
    ))
    .child(render_inspector_row(
        theme,
        "累计压缩换棒阈值",
        Some(SharedString::from(
            "单会话累计安全点压缩达到该次数后自动执行无感换棒，保留聊天历史与子会话监听",
        )),
        relay_pills,
        false,
    ))
    .child(render_inspector_row(
        theme,
        "压缩后自动注入工作区事实摘要",
        Some(SharedString::from(
            "只读提取 .workorders 铁律与进度摘要（≤4 KiB），非工单目录静默跳过",
        )),
        fact_pills,
        true,
    ))
}
