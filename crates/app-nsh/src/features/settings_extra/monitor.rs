//! Settings `Monitor` page (`SettingsSection::Monitor`, `WO-215`).
//!
//! 1:1 parity with `crates/app/src/settings/pages/monitor.rs` with strict 5s polling isolation:
//! - Default manual refresh mode (zero background polling / zero idle repaint).
//! - Live 5-second sampling runs ONLY while the Settings window is open, the active section is
//!   `SettingsSection::Monitor`, live polling is explicitly enabled by the user, and neither
//!   automation mode nor shutdown is active.
//! - Switching to any other Settings section or closing the Settings window IMMEDIATELY cancels
//!   the active polling generation and resets `store.signals.monitor_live_enabled` to `false`,
//!   keeping it strictly isolated from the main window topbar memory sampler and expanded remote
//!   host refreshes.

use std::rc::Rc;
use std::time::Duration;

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::lifecycle::{ProcessReclaimReport, ReclaimPhase};
use workbench_core::model::{HarnessKind, MemoryReadings};
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::platform_open::{LocalDateTime, local_now_ymd_hms};
use crate::store::UiStore;
use crate::theme::{NshTheme, with_neutral_focus};
use crate::window::SettingsSection;

use super::SettingsExtraRuntime;

/// Strict 5-second polling interval for Monitor live telemetry mode (`R2 §四`).
pub const MONITOR_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Pure gate enforcing the zero-idle-polling invariant:
/// live memory telemetry polling may run ONLY when the secondary Settings window is open,
/// the active section is `SettingsSection::Monitor`, and the user explicitly opted in.
pub const fn effective_monitor_live_enabled(
    window_open: bool,
    active_section: SettingsSection,
    requested_live: bool,
) -> bool {
    window_open && matches!(active_section, SettingsSection::Monitor) && requested_live
}

/// Evaluates whether the Settings Monitor 5s sampler is permitted to dispatch a tick right now.
///
/// Strictly isolated from topbar polling (`shell::should_poll_topbar_memory` yields while
/// `monitor_live_enabled` is `true`, and resumes as soon as Monitor stops/leaves/closes).
pub fn should_poll_monitor_live(ui: &UiStore, requested_live: bool) -> bool {
    let settings_open = ui.signals.settings_open.get_untracked();
    let active_section = ui.signals.settings_section.get_untracked();
    let shutdown = *ui.shutdown_closing.borrow() || ui.signals.shutdown_closing.get_untracked();
    let automation_off = *ui.automation_disable_polling.borrow();
    effective_monitor_live_enabled(settings_open, active_section, requested_live)
        && !shutdown
        && !automation_off
}

/// Formats a [`LocalDateTime`] as `HH:MM:SS` using `crate::platform_open`'s local wall clock.
pub fn format_local_hms(dt: LocalDateTime) -> String {
    format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second)
}

/// Returns the current host local `HH:MM:SS` string via `crate::platform_open::local_now_ymd_hms`.
pub fn format_local_hms_now() -> String {
    format_local_hms(local_now_ymd_hms())
}

/// Deterministic lifecycle coordinator enforcing strict 5s Monitor polling isolation (`R2 §四`).
///
/// Every transition away from `SettingsSection::Monitor`, Settings window close, shutdown, or
/// manual stop synchronously sets `live_enabled = false`, increments `poll_generation` (cancelling
/// any in-flight 5s sleep immediately), and resets `store.signals.monitor_live_enabled`.
#[derive(Debug, Default)]
pub struct MonitorLiveCoordinator {
    live_enabled: bool,
    poll_generation: u64,
    last_sampled_at: Option<String>,
}

impl MonitorLiveCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn is_live_enabled(&self) -> bool {
        self.live_enabled
    }

    pub const fn poll_generation(&self) -> u64 {
        self.poll_generation
    }

    pub fn last_sampled_at(&self) -> Option<&str> {
        self.last_sampled_at.as_deref()
    }

    pub fn record_sampled_now(&mut self) {
        self.last_sampled_at = Some(format_local_hms_now());
    }

    pub fn record_sampled_at(&mut self, label: String) {
        self.last_sampled_at = Some(label);
    }

    /// Toggles live polling for the given `(window_open, active_section)` state.
    /// Returns `(next_enabled, poll_generation)`.
    pub fn toggle(&mut self, window_open: bool, active_section: SettingsSection) -> (bool, u64) {
        let next = effective_monitor_live_enabled(window_open, active_section, !self.live_enabled);
        self.set_live(next);
        (next, self.poll_generation)
    }

    /// Reconciles live state with the authoritative `(window_open, active_section, shutdown)`
    /// signals. Returns `true` if live polling was active and got cancelled/reset.
    pub fn reconcile_lifecycle(
        &mut self,
        window_open: bool,
        active_section: SettingsSection,
        shutdown_closing: bool,
    ) -> bool {
        let allowed = !shutdown_closing
            && effective_monitor_live_enabled(window_open, active_section, self.live_enabled);
        if self.live_enabled && !allowed {
            self.set_live(false);
            return true;
        }
        false
    }

    /// Immediately stops live polling and invalidates any active timer generation.
    pub fn stop(&mut self) -> bool {
        if self.live_enabled {
            self.set_live(false);
            true
        } else {
            self.poll_generation = self.poll_generation.saturating_add(1);
            false
        }
    }

    /// Returns `true` strictly if `generation` is still the active live polling generation
    /// AND the Settings Monitor lifecycle preconditions still hold.
    pub fn should_dispatch_tick(&self, ui: &UiStore, generation: u64) -> bool {
        self.live_enabled
            && self.poll_generation == generation
            && should_poll_monitor_live(ui, true)
    }

    fn set_live(&mut self, enabled: bool) {
        self.live_enabled = enabled;
        self.poll_generation = self.poll_generation.saturating_add(1);
    }
}

/// Toggles Monitor 5s live polling from UI or tests, updating `store.signals.monitor_live_enabled`
/// and issuing an immediate telemetry sample when transitioning to enabled.
pub fn toggle_monitor_live(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) -> bool {
    let window_open = cx.store.signals.settings_open.get_untracked();
    let section = cx.store.signals.settings_section.get_untracked();
    let shutdown =
        *cx.store.shutdown_closing.borrow() || cx.store.signals.shutdown_closing.get_untracked();
    let enabled = if shutdown {
        runtime.monitor.borrow_mut().stop();
        false
    } else {
        runtime.monitor.borrow_mut().toggle(window_open, section).0
    };
    if cx.store.signals.monitor_live_enabled.get_untracked() != enabled {
        cx.store.signals.monitor_live_enabled.set(enabled);
    }
    runtime.bump_local();
    if enabled && should_poll_monitor_live(&cx.store, true) {
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::SampleMemoryTelemetry,
        )));
    }
    enabled
}

/// Manually triggers a single one-shot `SampleMemoryTelemetry` without enabling live polling.
pub fn refresh_memory_telemetry_once(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) {
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::SampleMemoryTelemetry,
    )));
    runtime.bump_local();
}

/// Immediately cancels Monitor live polling and synchronizes `store.signals.monitor_live_enabled = false`.
pub fn cancel_and_reset_monitor_live(store: &UiStore, runtime: &SettingsExtraRuntime) -> bool {
    let was_live = runtime.monitor.borrow_mut().stop();
    if store.signals.monitor_live_enabled.get_untracked() {
        store.signals.monitor_live_enabled.set(false);
    }
    if was_live {
        runtime.bump_local();
    }
    was_live
}

/// Renders the `SettingsSection::Monitor` page (`>= 15px` UI typography, `>= 13px` mono telemetry).
pub fn render_monitor_page(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let _ = cx.store.signals.monitor_rev.get();
    let _ = cx.store.signals.settings_rev.get();
    let live_enabled =
        cx.store.signals.monitor_live_enabled.get() && runtime.monitor.borrow().is_live_enabled();

    let (readings, reclaim_reports) = {
        let model = cx.store.model.borrow();
        let readings = model.memory_readings.clone();
        let reports: Vec<(HarnessKind, ProcessReclaimReport)> =
            [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy]
                .into_iter()
                .map(|h| {
                    let rep = model
                        .harness_reclaim_reports
                        .get(&h)
                        .cloned()
                        .unwrap_or_else(|| model.process_reclaim_for(h));
                    (h, rep)
                })
                .collect();
        (readings, reports)
    };

    let last_sampled = runtime
        .monitor
        .borrow()
        .last_sampled_at()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if readings.app_private_ws_kib.is_some() {
                "已采样".to_owned()
            } else {
                "待采样".to_owned()
            }
        });

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let title_font = px(theme.typo.ui_size.max(15.));
    let mono_font = px(theme.typo.code_size.max(13.));
    let mono_stack = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;

    let live_sig = theme.signal(if live_enabled {
        SignalPriority::Running
    } else {
        SignalPriority::Idle
    });

    let cx_refresh = cx.clone();
    let rt_refresh = Rc::clone(runtime);
    let cx_toggle = cx.clone();
    let rt_toggle = Rc::clone(runtime);

    let telemetry_card = view()
        .test_id("settings-monitor-telemetry-card")
        .w_full()
        .p(px(16.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            text("采样模式与进程树遥测（零后台空转）")
                .text_size(title_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(200.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            view()
                                .w(px(8.))
                                .h(px(8.))
                                .rounded_full()
                                .bg(live_sig.dot)
                                .flex_shrink_0(),
                        )
                        .child(
                            text(if live_enabled {
                                "实时刷新已开启（每 5 秒采样；切离本页或关闭设置窗立即停止）"
                            } else {
                                "默认手动刷新模式（空闲 0 轮询 / 0 后台重绘）"
                            })
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                        ),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-refresh-memory")
                                .h(px(34.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    refresh_memory_telemetry_once(&cx_refresh, &rt_refresh);
                                })
                                .child(text("立即刷新").text_size(ui_font).text_color(theme.text)),
                            theme,
                        ))
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-toggle-monitor-live")
                                .h(px(34.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(if live_enabled {
                                    live_sig.bg
                                } else {
                                    theme.inset
                                })
                                .border_1()
                                .border_color(if live_enabled {
                                    live_sig.border
                                } else {
                                    theme.line_strong
                                })
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    let _ = toggle_monitor_live(&cx_toggle, &rt_toggle);
                                })
                                .child(
                                    text(if live_enabled {
                                        "停止实时刷新"
                                    } else {
                                        "实时刷新"
                                    })
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(
                                        if live_enabled {
                                            live_sig.ink
                                        } else {
                                            theme.text
                                        },
                                    ),
                                ),
                            theme,
                        )),
                ),
        )
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.))
                .child(render_metric_tile(
                    theme,
                    "monitor-tile-app-ws",
                    "薛定谔的魔盒私有工作集",
                    MemoryReadings::format_mib(readings.app_private_ws_kib),
                    if cfg!(target_os = "linux") {
                        "workbench · RssAnon"
                    } else {
                        "app.exe Private Working Set"
                    },
                    ui_font,
                    mono_font,
                    mono_stack.clone(),
                ))
                .child(render_metric_tile(
                    theme,
                    "monitor-tile-harness-ws",
                    "托管进程总计",
                    format!(
                        "{} 进程 · {}",
                        readings.active_harness_processes,
                        if readings.active_harness_processes > 0 {
                            MemoryReadings::format_mib(readings.harness_private_ws_kib)
                        } else {
                            "0.0 MiB".to_owned()
                        }
                    ),
                    readings.harness_subtitle(),
                    ui_font,
                    mono_font,
                    mono_stack.clone(),
                ))
                .child(render_metric_tile(
                    theme,
                    "monitor-tile-tree-peak",
                    "进程树峰值 (Peak)",
                    MemoryReadings::format_mib(readings.tree_peak_kib),
                    format!(
                        "整树当前 {}",
                        MemoryReadings::format_mib(readings.tree_current_kib)
                    ),
                    ui_font,
                    mono_font,
                    mono_stack.clone(),
                ))
                .child(render_metric_tile(
                    theme,
                    "monitor-tile-last-sample",
                    "上次采样时间",
                    last_sampled,
                    if live_enabled {
                        "每 5 秒自动更新"
                    } else {
                        "按需手动采样"
                    },
                    ui_font,
                    mono_font,
                    mono_stack.clone(),
                )),
        );

    let mut reclaim_card = view()
        .test_id("settings-monitor-reclaim-card")
        .w_full()
        .p(px(16.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            text("各引擎存活进程与空闲回收门禁")
                .text_size(title_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            text("展示 Codex / Pi / agy 当前托管进程树状态、冷恢复耗时与真实安全门禁阻断原因。")
                .text_size(ui_font)
                .text_color(theme.text_muted),
        );

    for (harness, rep) in reclaim_reports {
        reclaim_card = reclaim_card.child(render_engine_reclaim_row(
            cx,
            theme,
            harness,
            &rep,
            ui_font,
            mono_font,
            mono_stack.clone(),
        ));
    }

    scroll()
        .test_id("settings-page-monitor")
        .flex_1()
        .w_full()
        .child(
            view()
                .w_full()
                .p(px(20.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(telemetry_card)
                .child(reclaim_card),
        )
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_metric_tile(
    theme: &NshTheme,
    test_id: &'static str,
    label: &'static str,
    value: impl Into<String>,
    subtitle: impl Into<String>,
    ui_font: Points,
    mono_font: Points,
    mono_stack: SharedString,
) -> AnyElement {
    view()
        .test_id(test_id)
        .flex_1()
        .min_w(px(240.))
        .p(px(12.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(text(label).text_size(ui_font).text_color(theme.text_faint))
        .child(
            text(SharedString::from(value.into()))
                .font_family(mono_stack.clone())
                .text_size(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .truncate(),
        )
        .child(
            text(SharedString::from(subtitle.into()))
                .font_family(mono_stack)
                .text_size(mono_font)
                .text_color(theme.text_muted)
                .truncate(),
        )
        .into_element()
}

fn render_engine_reclaim_row(
    cx: &FeatureCtx,
    theme: &NshTheme,
    harness: HarnessKind,
    rep: &ProcessReclaimReport,
    ui_font: Points,
    mono_font: Points,
    mono_stack: SharedString,
) -> AnyElement {
    let priority = match rep.phase {
        ReclaimPhase::Idle => {
            if rep.process_running {
                SignalPriority::Running
            } else {
                SignalPriority::Idle
            }
        }
        ReclaimPhase::Reclaiming => SignalPriority::Pending,
        ReclaimPhase::Reclaimed => SignalPriority::Success,
        ReclaimPhase::Blocked => SignalPriority::Pending,
        ReclaimPhase::Failed => SignalPriority::Error,
    };
    let sig = theme.signal(priority);
    let is_reclaiming = rep.phase == ReclaimPhase::Reclaiming;
    let key = harness.code();
    let hover_bg = theme.hover;

    let status_text = if rep.process_running {
        format!("存活 · {}", rep.phase.label())
    } else {
        rep.phase.label().to_owned()
    };

    let stats_line = format!(
        "子进程 {} · 队列 {}{}",
        rep.alive_child_processes,
        rep.queued_prompts,
        rep.last_resume_latency_ms
            .map(|ms| format!(" · 上次冷恢复 {ms} ms"))
            .unwrap_or_default()
    );
    let message_text = if rep.message.trim().is_empty() {
        "尚未触发或无常驻进程（按需懒启动）".to_owned()
    } else {
        rep.message.clone()
    };

    let cx_reclaim = cx.clone();
    let reclaim_btn_id = format!("settings-reclaim-{key}");

    let mut row_card = view()
        .test_id(&format!("settings-monitor-engine-{key}"))
        .w_full()
        .p(px(12.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(if !rep.blockers.is_empty() {
            sig.border
        } else {
            theme.line
        })
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            view()
                                .w(px(8.))
                                .h(px(8.))
                                .rounded_full()
                                .bg(sig.dot)
                                .flex_shrink_0(),
                        )
                        .child(
                            text(harness.label())
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            view()
                                .px(px(8.))
                                .h(px(26.))
                                .rounded(theme.r_chip)
                                .bg(sig.bg)
                                .border_1()
                                .border_color(sig.border)
                                .flex()
                                .items_center()
                                .child(
                                    text(SharedString::from(status_text))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(sig.ink),
                                ),
                        ),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id(&reclaim_btn_id)
                        .h(px(32.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .bg(if is_reclaiming {
                            theme.inset
                        } else {
                            theme.panel
                        })
                        .border_1()
                        .border_color(if is_reclaiming {
                            theme.line
                        } else {
                            theme.line_strong
                        })
                        .when(!is_reclaiming, |btn| {
                            btn.cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    cx_reclaim.dispatch(UiIntent::DispatchCore(Box::new(
                                        UiCommand::ReclaimIdleProcess { harness },
                                    )));
                                })
                        })
                        .flex()
                        .items_center()
                        .child(
                            text(if is_reclaiming {
                                "回收中…"
                            } else {
                                "回收空闲进程"
                            })
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_reclaiming {
                                theme.text_ghost
                            } else {
                                theme.text
                            }),
                        ),
                    theme,
                )),
        )
        .child(
            text(SharedString::from(stats_line))
                .font_family(mono_stack)
                .text_size(mono_font)
                .text_color(theme.text_muted),
        )
        .child(
            text(SharedString::from(message_text))
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );

    if !rep.blockers.is_empty() {
        let blocker_sig = theme.signal(SignalPriority::Pending);
        let mut blocker_box = view()
            .w_full()
            .p(px(10.))
            .rounded(theme.r_control)
            .bg(blocker_sig.bg)
            .border_1()
            .border_color(blocker_sig.border)
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                text(SharedString::from(format!(
                    "门禁阻断原因（{} 项）：",
                    rep.blockers.len()
                )))
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(blocker_sig.ink),
            );
        for b in &rep.blockers {
            blocker_box = blocker_box.child(
                text(SharedString::from(format!(
                    "• [{}] {}",
                    b.thread_title, b.detail
                )))
                .text_size(ui_font)
                .text_color(blocker_sig.ink),
            );
        }
        row_card = row_card.child(blocker_box);
    }

    row_card.into_element()
}
