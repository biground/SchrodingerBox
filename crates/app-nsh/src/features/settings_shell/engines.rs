//! Engines, Approval Modes, Default Models & Thinking Levels, Binary Discovery, and Local `/`
//! Prompt Template Manager (`SettingsSection::Engines`, `WO-214`).
//!
//! Synchronizes bidirectionally with `208` (`features/composer`) via `CoreEvent::SlashTemplatesUpdated`
//! and dispatches all preference updates strictly through `UiIntent::UpdatePreferencePatch`.

use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    HarnessKind, ModelOption, SlashPromptTemplate, ThinkingLevel, parse_slash_template_markdown,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, UiIntent, UiPreferencePatch};
use crate::theme::{
    DefaultApprovalMode, MIN_DANGEROUS_HIT_SIZE, NewSessionModelPolicy, NshTheme, ToastTone,
};

use super::shell::{
    code_font_px, render_choice_pill, render_field_label, render_hairline_panel,
    render_inspector_row, render_inspector_section, render_kv_row, render_segmented_tray,
    render_text_input, ui_font_px,
};
use super::state::{SettingsConfirmModal, SettingsShellState};

pub fn render_page(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
) -> AnyElement {
    let prefs = cx.store.preferences.get();
    let (active_harness, available_models, slash_templates, reclaim_reports) = {
        let model = cx.store.model.borrow();
        let mut reclaim = model.harness_reclaim_reports.clone();
        for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
            reclaim
                .entry(harness)
                .or_insert_with(|| model.process_reclaim_for(harness));
        }
        (
            model.active_harness(),
            model.available_models.clone(),
            model.slash_templates.clone(),
            reclaim,
        )
    };

    view()
        .test_id("settings-page-engines")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(22.))
        .child(render_default_harness_section(
            cx,
            state,
            theme,
            prefs.default_harness,
            active_harness,
        ))
        .child(render_default_approval_mode_section(
            cx,
            state,
            theme,
            prefs.default_approval_mode,
        ))
        .child(render_default_model_and_thinking_section(
            cx,
            state,
            theme,
            &prefs,
            &available_models,
        ))
        .child(render_engine_discovery_section(
            cx,
            state,
            theme,
            &reclaim_reports,
        ))
        .child(render_slash_template_manager_section(
            cx,
            state,
            theme,
            &slash_templates,
        ))
        .into_element()
}

fn render_default_harness_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    default_harness: HarnessKind,
    active_harness: HarnessKind,
) -> View {
    render_inspector_section(
        theme,
        "新会话默认引擎",
        Some("仅对后续新建任务生效，不影响当前运行中任务"),
    )
    .child(render_inspector_row(
        theme,
        "默认新建会话引擎",
        Some(SharedString::from(format!(
            "当前主窗选中引擎：{}",
            active_harness.label()
        ))),
        render_segmented_tray(theme).children(
            [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy]
                .into_iter()
                .enumerate()
                .map(|(idx, harness)| {
                    let cx_h = cx.clone();
                    let st_h = Rc::clone(state);
                    render_choice_pill(
                        &format!("settings-default-harness-{idx}"),
                        harness.label(),
                        default_harness == harness,
                        theme,
                        move || {
                            cx_h.dispatch(UiIntent::UpdatePreferencePatch(
                                UiPreferencePatch::DefaultHarness(harness),
                            ));
                            st_h.clear_feedback();
                            st_h.show_toast(
                                ToastTone::Success,
                                format!(
                                    "已将新任务默认引擎设为 {}（仅对后续新建任务生效）",
                                    harness.label()
                                ),
                            );
                        },
                    )
                }),
        ),
        true,
    ))
}

fn render_default_approval_mode_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    active_mode: DefaultApprovalMode,
) -> View {
    let ui_font = ui_font_px(theme);
    let err_sig = theme.signal(SignalPriority::Error);
    let press_danger_bg = theme.press_danger_bg();
    let control_h = px(theme.space_control_h.0.max(32.0));

    render_inspector_section(
        theme,
        "权限与审批（新会话默认）",
        Some("统一映射至 Codex 权限策略与 agy ACP 执行模式，下次新建会话生效"),
    )
    .child(render_inspector_row(
        theme,
        "默认审批 / 执行模式",
        Some(SharedString::from(active_mode.desc())),
        render_segmented_tray(theme).children(
            DefaultApprovalMode::ALL.into_iter().enumerate().map(|(idx, mode)| {
                let selected = active_mode == mode;
                let cx_m = cx.clone();
                let st_m = Rc::clone(state);
                let on_select = move || {
                    cx_m.dispatch(UiIntent::UpdatePreferencePatch(
                        UiPreferencePatch::DefaultApprovalMode(mode),
                    ));
                    st_m.clear_feedback();
                    if mode.is_dangerous() {
                        st_m.show_toast(
                            ToastTone::Warning,
                            "已启用「完全自动（危险）」：新建会话将跳过所有权限与沙箱确认",
                        );
                    } else {
                        st_m.show_toast(
                            ToastTone::Success,
                            format!(
                                "默认审批模式已切换为「{}」（下次新建会话生效）",
                                mode.label()
                            ),
                        );
                    }
                };

                if mode.is_dangerous() {
                    view()
                        .test_id(&format!("settings-approval-mode-{idx}"))
                        .h(control_h)
                        .px(px(12.))
                        .rounded(theme.r_chip)
                        .cursor_pointer()
                        .bg(if selected {
                            err_sig.bg
                        } else {
                            theme.signal_error.opacity(0.08)
                        })
                        .border_1()
                        .border_color(if selected {
                            err_sig.dot
                        } else {
                            err_sig.border
                        })
                        .hover(move |s| s.bg(err_sig.bg))
                        .active(move |s| s.bg(press_danger_bg))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .on_press(on_select)
                        .child(
                            view()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .bg(err_sig.dot)
                                .flex_shrink_0(),
                        )
                        .child(
                            text(mode.label())
                                .text_size(ui_font)
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(err_sig.ink),
                        )
                } else {
                    render_choice_pill(
                        &format!("settings-approval-mode-{idx}"),
                        mode.label(),
                        selected,
                        theme,
                        on_select,
                    )
                }
            }),
        ),
        !active_mode.is_dangerous(),
    ))
    .when(active_mode.is_dangerous(), |sec| {
        sec.child(
            view()
                .test_id("settings-approval-danger-warning")
                .mt(px(10.))
                .px(px(12.))
                .py(px(10.))
                .rounded(theme.r_control)
                .bg(err_sig.bg)
                .border_1()
                .border_color(err_sig.border)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    text("!")
                        .text_size(ui_font)
                        .font_weight(FontWeight::BOLD)
                        .text_color(err_sig.ink)
                        .flex_shrink_0(),
                )
                .child(
                    text("高危警告：完全自动（危险）将跳过所有权限与沙箱确认（agy 使用 dangerously-skip-permissions，Codex 使用 codex-full-access），命令与文件写入将直接执行。")
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(ui_font)
                        .text_color(err_sig.ink),
                ),
        )
    })
}

fn render_default_model_and_thinking_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    prefs: &crate::theme::UiPreferences,
    available_models: &[ModelOption],
) -> View {
    let ui_font = ui_font_px(theme);
    let policy = prefs.new_session_model_policy;
    let (selected_harness, manual_input_val) = {
        let d = state.drafts.borrow();
        (d.default_model_harness, d.manual_model_input.clone())
    };
    let models: Vec<ModelOption> = available_models
        .iter()
        .filter(|m| m.harness == selected_harness)
        .cloned()
        .collect();
    let current_manual = prefs
        .manual_default_model(selected_harness)
        .map(str::to_string);
    let current_last = prefs.last_used_model(selected_harness).map(str::to_string);
    let has_manual = current_manual.is_some();
    let manual_saved = state.is_inline_checked("settings-save-manual-model");
    let success_sig = theme.signal(SignalPriority::Success);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let press_ink_bg = theme.press_ink_bg();

    let mut sec = render_inspector_section(
        theme,
        "新会话默认模型与默认思考档位",
        Some("新建会话与派发子会话（delegate start）自动继承，显式参数优先"),
    )
    .child(
        view()
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                render_segmented_tray(theme).children(
                    NewSessionModelPolicy::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(idx, candidate)| {
                            let cx_p = cx.clone();
                            let st_p = Rc::clone(state);
                            render_choice_pill(
                                &format!("settings-default-model-policy-{idx}"),
                                candidate.label(),
                                policy == candidate,
                                theme,
                                move || {
                                    cx_p.dispatch(UiIntent::UpdatePreferencePatch(
                                        UiPreferencePatch::NewSessionModelPolicy(candidate),
                                    ));
                                    sync_all_harness_defaults_to_core(&cx_p);
                                    st_p.clear_feedback();
                                    st_p.show_toast(
                                        ToastTone::Success,
                                        format!(
                                            "已将新会话默认模型策略设为「{}」",
                                            candidate.label()
                                        ),
                                    );
                                },
                            )
                        }),
                ),
            )
            .child(
                text(policy.desc())
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
    );

    match policy {
        NewSessionModelPolicy::FollowLast => {
            let mut summary_box = render_hairline_panel(theme).child(render_field_label(
                theme,
                "各引擎上一次选用模型（自动记录）",
            ));
            for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
                let recorded = prefs
                    .last_used_model(harness)
                    .map(str::to_string)
                    .unwrap_or_else(|| "尚未记录（回退默认首个模型）".to_string());
                summary_box = summary_box.child(render_kv_row(
                    theme,
                    harness.label(),
                    recorded,
                    prefs.last_used_model(harness).is_some(),
                ));
            }
            sec = sec.child(view().pt(px(10.)).child(summary_box));
        }
        NewSessionModelPolicy::Manual => {
            let cx_sync = cx.clone();
            let st_sync = Rc::clone(state);
            let harness_tabs = view()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    view().flex().flex_row().flex_wrap().gap(px(6.)).children(
                        [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy]
                            .into_iter()
                            .enumerate()
                            .map(|(idx, harness)| {
                                let label = match prefs.manual_default_model(harness) {
                                    Some(id) => format!("{} · {}", harness.label(), id),
                                    None => harness.label().to_string(),
                                };
                                let cx_t = cx.clone();
                                let st_t = Rc::clone(state);
                                render_choice_pill(
                                    &format!("settings-manual-model-harness-{idx}"),
                                    label,
                                    selected_harness == harness,
                                    theme,
                                    move || {
                                        let saved = cx_t
                                            .store
                                            .preferences
                                            .get_untracked()
                                            .manual_default_model(harness)
                                            .unwrap_or("")
                                            .to_string();
                                        let mut d = st_t.drafts.borrow_mut();
                                        d.default_model_harness = harness;
                                        d.manual_model_input = saved;
                                        drop(d);
                                        st_t.bump();
                                    },
                                )
                            }),
                    ),
                )
                .child(
                    view()
                        .test_id("settings-sync-harness-models")
                        .h(px(32.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| s.bg(press_bg))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .on_press(move || {
                            cx_sync.dispatch(UiIntent::DispatchCore(Box::new(
                                UiCommand::RefreshModels {
                                    harness: selected_harness,
                                },
                            )));
                            st_sync.clear_feedback();
                            st_sync.show_toast(
                                ToastTone::Info,
                                format!("正在同步 {} 可用模型列表…", selected_harness.label()),
                            );
                        })
                        .child(
                            text(SharedString::from(format!(
                                "同步 {} 模型",
                                selected_harness.label()
                            )))
                            .text_size(ui_font)
                            .text_color(theme.text),
                        ),
                );

            let mut model_pills = view().flex().flex_row().flex_wrap().gap(px(6.)).child({
                let cx_none = cx.clone();
                let st_none = Rc::clone(state);
                render_choice_pill(
                    "settings-manual-model-none",
                    "未指定（自动回退）",
                    !has_manual,
                    theme,
                    move || {
                        apply_manual_default_model(&cx_none, &st_none, selected_harness, None);
                    },
                )
            });

            for (idx, opt) in models.iter().enumerate() {
                let opt_id = opt.id.clone();
                let is_selected = current_manual
                    .as_deref()
                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&opt.id));
                let pill_label = if opt.label.eq_ignore_ascii_case(&opt.id) {
                    opt.label.clone()
                } else {
                    format!("{} ({})", opt.label, opt.id)
                };
                let cx_opt = cx.clone();
                let st_opt = Rc::clone(state);
                model_pills = model_pills.child(render_choice_pill(
                    &format!("settings-manual-model-opt-{idx}"),
                    pill_label,
                    is_selected,
                    theme,
                    move || {
                        apply_manual_default_model(
                            &cx_opt,
                            &st_opt,
                            selected_harness,
                            Some(opt_id.clone()),
                        );
                    },
                ));
            }

            let st_inp_change = Rc::clone(state);
            let cx_inp_sub = cx.clone();
            let st_inp_sub = Rc::clone(state);
            let cx_apply = cx.clone();
            let st_apply = Rc::clone(state);
            let cx_clear = cx.clone();
            let st_clear = Rc::clone(state);

            let manual_input_row = view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(render_text_input(
                    "settings-manual-model-input",
                    manual_input_val,
                    "输入或点击上方模型 ID（留空则自动回退）",
                    theme,
                    state,
                    false,
                    move |val: &str| {
                        st_inp_change.drafts.borrow_mut().manual_model_input = val.to_owned();
                        st_inp_change.bump();
                    },
                    Some(Rc::new(move |val: &str| {
                        apply_manual_default_model(
                            &cx_inp_sub,
                            &st_inp_sub,
                            selected_harness,
                            Some(val.to_owned()),
                        );
                    })),
                ))
                .child(
                    view()
                        .test_id("settings-save-manual-model")
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .bg(if manual_saved {
                            success_sig.bg
                        } else {
                            theme.ink
                        })
                        .when(manual_saved, |b| {
                            b.border_1().border_color(success_sig.border)
                        })
                        .hover(|s| s.opacity(0.9))
                        .active(move |s| s.bg(press_ink_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .on_press(move || {
                            let val = st_apply.drafts.borrow().manual_model_input.clone();
                            apply_manual_default_model(
                                &cx_apply,
                                &st_apply,
                                selected_harness,
                                Some(val),
                            );
                        })
                        .child(
                            text(if manual_saved {
                                "✓ 已应用"
                            } else {
                                "应用模型"
                            })
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if manual_saved {
                                success_sig.ink
                            } else {
                                theme.ink_fg
                            }),
                        ),
                )
                .when(has_manual, |row| {
                    row.child(
                        view()
                            .test_id("settings-clear-manual-model")
                            .h(px(34.))
                            .px(px(12.))
                            .rounded(theme.r_control)
                            .cursor_pointer()
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line_strong)
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(press_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .on_press(move || {
                                apply_manual_default_model(
                                    &cx_clear,
                                    &st_clear,
                                    selected_harness,
                                    None,
                                );
                            })
                            .child(text("清空").text_size(ui_font).text_color(theme.text_muted)),
                    )
                });

            sec = sec.child(
                view().pt(px(10.)).child(
                    render_hairline_panel(theme)
                        .child(harness_tabs)
                        .child(render_field_label(theme, "从已同步/已知模型中选择"))
                        .child(model_pills)
                        .child(render_field_label(theme, "或直接指定模型 ID（留空清空）"))
                        .child(manual_input_row)
                        .child(render_kv_row(
                            theme,
                            "该引擎最近一次选用模型",
                            current_last
                                .clone()
                                .unwrap_or_else(|| "尚未记录".to_string()),
                            current_last.is_some(),
                        )),
                ),
            );
        }
    }

    // Per-harness default thinking level
    let mut thinking_box = render_hairline_panel(theme).child(render_field_label(
        theme,
        "各引擎默认思考档位（新会话与 delegate start 自动继承）",
    ));

    for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
        let current_thinking = prefs.default_thinking_level(harness);
        let effective_model_summary = prefs
            .desired_new_session_model(harness)
            .map(|id| format!("默认模型：{id}"))
            .unwrap_or_else(|| "默认模型：自动回退".to_string());
        let thinking_summary = current_thinking
            .map(|lvl| format!("当前思考：{}", lvl.label()))
            .unwrap_or_else(|| "当前思考：未指定（默认）".to_string());
        let key = harness.code();

        let mut pills = view().flex().flex_row().flex_wrap().gap(px(6.)).child({
            let cx_n = cx.clone();
            let st_n = Rc::clone(state);
            render_choice_pill(
                &format!("settings-default-thinking-{key}-none"),
                "未指定",
                current_thinking.is_none(),
                theme,
                move || apply_default_thinking_level(&cx_n, &st_n, harness, None),
            )
        });

        for &level in ThinkingLevel::ALL {
            let level_code = level.code();
            let cx_l = cx.clone();
            let st_l = Rc::clone(state);
            pills = pills.child(render_choice_pill(
                &format!("settings-default-thinking-{key}-{level_code}"),
                level.label(),
                current_thinking == Some(level),
                theme,
                move || apply_default_thinking_level(&cx_l, &st_l, harness, Some(level)),
            ));
        }

        thinking_box = thinking_box.child(
            view()
                .pt(px(10.))
                .border_t_1()
                .border_color(theme.line)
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
                            view()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.))
                                .min_w(px(0.))
                                .child(
                                    text(harness.label())
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .flex_shrink_0(),
                                )
                                .child(
                                    text(SharedString::from(effective_model_summary))
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted)
                                        .truncate(),
                                ),
                        )
                        .child(
                            text(SharedString::from(thinking_summary))
                                .text_size(ui_font)
                                .text_color(theme.text_faint)
                                .flex_shrink_0(),
                        ),
                )
                .child(pills),
        );
    }

    sec.child(view().pt(px(10.)).child(thinking_box))
}

fn render_engine_discovery_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    reclaim_reports: &std::collections::BTreeMap<
        HarnessKind,
        workbench_core::lifecycle::ProcessReclaimReport,
    >,
) -> View {
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let cx_reprobe = cx.clone();
    let st_reprobe = Rc::clone(state);

    let mut sec = render_inspector_section(
        theme,
        "引擎发现状态与自定义可执行路径",
        Some("基于真实环境探测 Codex / Pi / agy 可执行文件；留空则按优先级自动探测"),
    )
    .child(
        view()
            .pt(px(10.))
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .child(
                view()
                    .test_id("settings-engines-reprobe")
                    .h(px(32.))
                    .px(px(12.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line_strong)
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(press_bg))
                    .flex()
                    .items_center()
                    .on_press(move || {
                        let prefs = cx_reprobe.store.preferences.get_untracked();
                        st_reprobe.refresh_engine_probes(&prefs);
                        st_reprobe.clear_feedback();
                        st_reprobe.show_toast(
                            ToastTone::Info,
                            "已重新探测本机 Codex / Pi / agy 可执行路径",
                        );
                    })
                    .child(text("重新探测").text_size(ui_font).text_color(theme.text)),
            ),
    );

    let probes = state.engine_probes.borrow().clone();
    for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
        let probe = probes.get(&harness);
        let reclaim = reclaim_reports.get(&harness);
        sec = sec.child(view().pt(px(10.)).child(render_engine_probe_row(
            cx, state, theme, harness, probe, reclaim,
        )));
    }

    sec
}

fn render_engine_probe_row(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    harness: HarnessKind,
    probe: Option<&super::state::EngineBinaryProbe>,
    reclaim: Option<&workbench_core::lifecycle::ProcessReclaimReport>,
) -> View {
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let press_ink_bg = theme.press_ink_bg();
    let key = harness.code();
    let input_val = state.drafts.borrow().harness_path(harness).to_owned();

    let (found, resolved_path, source_label, has_custom) = match probe {
        Some(p) => (
            p.found_path.is_some(),
            p.found_path
                .clone()
                .unwrap_or_else(|| "未在本机探测到可执行文件".to_string()),
            p.source_label
                .clone()
                .unwrap_or_else(|| "未发现".to_string()),
            p.custom_override.is_some(),
        ),
        None => (false, "未探测".to_string(), "未探测".to_string(), false),
    };

    let status_sig = theme.signal(if found {
        SignalPriority::Success
    } else {
        SignalPriority::Error
    });
    let runtime_status = match reclaim {
        Some(r) if r.process_running => {
            format!("运行中 · {} 子进程", r.alive_child_processes)
        }
        Some(r) => format!("待命 · {}", r.message),
        None => "待机（按需懒启动）".to_string(),
    };

    let placeholder = if cfg!(windows) {
        match harness {
            HarnessKind::Codex => r"留空自动探测（如 C:\...\codex.exe）",
            HarnessKind::Pi => r"留空自动探测（如 C:\...\pi.cmd）",
            HarnessKind::Agy => r"留空自动探测（如 C:\...\agy.EXE）",
        }
    } else {
        match harness {
            HarnessKind::Codex => "留空自动探测（如 /usr/local/bin/codex）",
            HarnessKind::Pi => "留空自动探测（如 /usr/local/bin/pi）",
            HarnessKind::Agy => "留空自动探测（如 /usr/local/bin/agy）",
        }
    };

    let path_saved = state.is_inline_checked(&format!("settings-save-path-{key}"));
    let success_sig = theme.signal(SignalPriority::Success);

    let st_change = Rc::clone(state);
    let cx_sub = cx.clone();
    let st_sub = Rc::clone(state);
    let cx_save = cx.clone();
    let st_save = Rc::clone(state);
    let cx_reset = cx.clone();
    let st_reset = Rc::clone(state);

    render_hairline_panel(theme)
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            text(harness.label())
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            view()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(theme.r_chip)
                                .bg(status_sig.bg)
                                .border_1()
                                .border_color(status_sig.border)
                                .child(
                                    text(SharedString::from(if found {
                                        format!("已发现 ({source_label})")
                                    } else {
                                        "未发现".to_string()
                                    }))
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(status_sig.ink),
                                ),
                        ),
                )
                .child(
                    text(SharedString::from(runtime_status))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        )
        .child(render_kv_row(theme, "解析路径", resolved_path, true))
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(render_text_input(
                    &format!("settings-path-input-{key}"),
                    input_val,
                    placeholder,
                    theme,
                    state,
                    false,
                    move |val: &str| {
                        st_change
                            .drafts
                            .borrow_mut()
                            .set_harness_path(harness, val.to_owned());
                        st_change.bump();
                    },
                    Some(Rc::new(move |_val: &str| {
                        let _ = save_harness_binary_path(&cx_sub, &st_sub, harness);
                    })),
                ))
                .child(
                    view()
                        .test_id(&format!("settings-save-path-{key}"))
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .bg(if path_saved {
                            success_sig.bg
                        } else {
                            theme.ink
                        })
                        .when(path_saved, |b| {
                            b.border_1().border_color(success_sig.border)
                        })
                        .hover(|s| s.opacity(0.9))
                        .active(move |s| s.bg(press_ink_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .on_press(move || {
                            let _ = save_harness_binary_path(&cx_save, &st_save, harness);
                        })
                        .child(
                            text(if path_saved {
                                "✓ 已保存"
                            } else {
                                "保存路径"
                            })
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if path_saved {
                                success_sig.ink
                            } else {
                                theme.ink_fg
                            }),
                        ),
                )
                .when(has_custom, |row| {
                    row.child(
                        view()
                            .test_id(&format!("settings-reset-path-{key}"))
                            .h(px(34.))
                            .px(px(12.))
                            .rounded(theme.r_control)
                            .cursor_pointer()
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line_strong)
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(press_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .on_press(move || {
                                reset_harness_binary_path(&cx_reset, &st_reset, harness);
                            })
                            .child(
                                text("恢复自动")
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                            ),
                    )
                }),
        )
}

fn render_slash_template_manager_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    templates: &[SlashPromptTemplate],
) -> View {
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let press_ink_bg = theme.press_ink_bg();
    let press_danger_bg = theme.press_danger_bg();
    let err_sig = theme.signal(SignalPriority::Error);
    let success_sig = theme.signal(SignalPriority::Success);

    let (
        editing_name,
        name_val,
        desc_val,
        model_val,
        body_val,
        selected_harness,
        selected_thinking,
    ) = {
        let d = state.drafts.borrow();
        (
            d.tpl_editing_original_name.clone(),
            d.tpl_name_input.clone(),
            d.tpl_desc_input.clone(),
            d.tpl_model_input.clone(),
            d.tpl_body_input.clone(),
            d.tpl_harness,
            d.tpl_thinking,
        )
    };
    let is_editing = editing_name.is_some();
    let tpl_saved = state.is_inline_checked("settings-btn-save-slash-template");

    let st_new = Rc::clone(state);
    let mut left_col = view()
        .w(px(216.))
        .flex_shrink_0()
        .border_r_1()
        .border_color(theme.line)
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            view()
                .test_id("settings-btn-new-slash-template")
                .h(px(34.))
                .px(px(10.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line_strong)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(press_bg))
                .flex()
                .items_center()
                .justify_center()
                .on_press(move || {
                    st_new.drafts.borrow_mut().clear_template_form();
                    st_new.clear_feedback();
                    st_new.bump();
                })
                .child(
                    text("+ 新建模板")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                ),
        )
        .when(templates.is_empty(), |col| {
            col.child(
                view().px(px(6.)).py(px(10.)).child(
                    text("暂无本地模板")
                        .text_size(ui_font)
                        .text_color(theme.text_ghost),
                ),
            )
        });

    for (idx, tpl) in templates.iter().enumerate() {
        let active = editing_name.as_deref() == Some(tpl.name.as_str());
        let edit_tpl = tpl.clone();
        let cfg = tpl.config_summary();
        let st_item = Rc::clone(state);
        left_col = left_col.child(
            view()
                .test_id(&format!("settings-tpl-item-{idx}"))
                .px(px(10.))
                .py(px(8.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .when(active, |r| r.bg(theme.active))
                .when(!active, |r| r.hover(move |s| s.bg(hover_bg)))
                .active(move |s| s.bg(press_bg))
                .on_press(move || {
                    st_item.drafts.borrow_mut().load_template_form(&edit_tpl);
                    st_item.clear_feedback();
                    st_item.bump();
                })
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    text(SharedString::from(tpl.display_command()))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .truncate(),
                )
                .when(!tpl.description.is_empty(), |row| {
                    row.child(
                        text(SharedString::from(tpl.description.clone()))
                            .text_size(ui_font)
                            .text_color(theme.text_muted)
                            .truncate(),
                    )
                })
                .when_some(cfg, |row, summary| {
                    row.child(
                        text(SharedString::from(summary))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font_px(theme))
                            .text_color(theme.text_faint)
                            .truncate(),
                    )
                }),
        );
    }

    let st_name = Rc::clone(state);
    let st_desc = Rc::clone(state);
    let st_model = Rc::clone(state);
    let st_body = Rc::clone(state);
    let st_comp_body = Rc::clone(state);
    let st_blur_body = Rc::clone(state);
    let cx_save = cx.clone();
    let st_save = Rc::clone(state);

    let right_col = view()
        .flex_1()
        .min_w(px(0.))
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            view()
                .flex()
                .flex_row()
                .gap(px(10.))
                .child(
                    view()
                        .w(px(176.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(render_field_label(theme, "命令名（不含 /）"))
                        .child(render_text_input(
                            "settings-tpl-name-input",
                            name_val,
                            "如 review / fix-test",
                            theme,
                            state,
                            false,
                            move |v: &str| {
                                st_name.drafts.borrow_mut().tpl_name_input = v.to_owned();
                                st_name.bump();
                            },
                            None,
                        )),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(render_field_label(theme, "简介（可选）"))
                        .child(render_text_input(
                            "settings-tpl-desc-input",
                            desc_val,
                            "模板一句话说明",
                            theme,
                            state,
                            false,
                            move |v: &str| {
                                st_desc.drafts.borrow_mut().tpl_desc_input = v.to_owned();
                                st_desc.bump();
                            },
                            None,
                        )),
                ),
        )
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(render_field_label(theme, "1/3 · harness（可选）"))
                .child(
                    view().flex().flex_row().flex_wrap().gap(px(6.)).children(
                        [
                            (None, "不指定"),
                            (Some(HarnessKind::Codex), "Codex"),
                            (Some(HarnessKind::Pi), "Pi"),
                            (Some(HarnessKind::Agy), "agy"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, (val, label))| {
                            let st_h = Rc::clone(state);
                            render_choice_pill(
                                &format!("settings-tpl-harness-{i}"),
                                label,
                                selected_harness == val,
                                theme,
                                move || {
                                    st_h.drafts.borrow_mut().tpl_harness = val;
                                    st_h.bump();
                                },
                            )
                        }),
                    ),
                ),
        )
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(render_field_label(theme, "2/3 · model（可选模型 ID）"))
                .child(render_text_input(
                    "settings-tpl-model-input",
                    model_val,
                    "留空不指定，如 gpt-5.3-codex",
                    theme,
                    state,
                    false,
                    move |v: &str| {
                        st_model.drafts.borrow_mut().tpl_model_input = v.to_owned();
                        st_model.bump();
                    },
                    None,
                )),
        )
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(render_field_label(theme, "3/3 · thinking（可选思考档位）"))
                .child(
                    view().flex().flex_row().flex_wrap().gap(px(6.)).children(
                        std::iter::once((None, "不指定"))
                            .chain(
                                ThinkingLevel::ALL
                                    .iter()
                                    .map(|&lvl| (Some(lvl), lvl.label())),
                            )
                            .enumerate()
                            .map(|(i, (val, label))| {
                                let st_t = Rc::clone(state);
                                render_choice_pill(
                                    &format!("settings-tpl-thinking-{i}"),
                                    label,
                                    selected_thinking == val,
                                    theme,
                                    move || {
                                        st_t.drafts.borrow_mut().tpl_thinking = val;
                                        st_t.bump();
                                    },
                                )
                            }),
                    ),
                ),
        )
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(render_field_label(
                    theme,
                    "提示词正文（可粘贴含 --- 3 字段头的 Markdown）",
                ))
                .child(
                    input()
                        .test_id("settings-tpl-body-textarea")
                        .w_full()
                        .min_h(px(116.))
                        .p(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .text_size(ui_font)
                        .text_color(theme.text)
                        .placeholder("输入提示词正文（或粘贴含 --- 3 字段头的 Markdown）…")
                        .placeholder_color(theme.text_faint)
                        .multiline(true)
                        .auto_correct(false)
                        .value(body_val)
                        .on_composition_change(move |comp: &Composition| {
                            *st_comp_body.input_composing.borrow_mut() = comp.composing;
                        })
                        .on_blur(move || {
                            *st_blur_body.input_composing.borrow_mut() = false;
                        })
                        .on_change(move |v: &str| {
                            st_body.drafts.borrow_mut().tpl_body_input = v.to_owned();
                            st_body.bump();
                        }),
                ),
        )
        .child(
            view()
                .pt(px(4.))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(view().when(is_editing, |wrap| {
                    let del_name = editing_name.clone().unwrap_or_default();
                    let st_del = Rc::clone(state);
                    wrap.child(
                        view()
                            .test_id("settings-btn-delete-slash-template")
                            .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                            .px(px(12.))
                            .h(px(34.))
                            .rounded(theme.r_control)
                            .bg(err_sig.bg)
                            .border_1()
                            .border_color(err_sig.border)
                            .cursor_pointer()
                            .hover(move |s| s.bg(err_sig.dot.opacity(0.22)))
                            .active(move |s| s.bg(press_danger_bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_press(move || {
                                if !del_name.trim().is_empty() {
                                    st_del.set_confirm_modal(Some(
                                        SettingsConfirmModal::DeleteSlashTemplate {
                                            name: del_name.clone(),
                                        },
                                    ));
                                }
                            })
                            .child(
                                text("删除模板")
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(err_sig.ink),
                            ),
                    )
                }))
                .child(
                    view()
                        .test_id("settings-btn-save-slash-template")
                        .px(px(14.))
                        .h(px(34.))
                        .rounded(theme.r_control)
                        .bg(if tpl_saved { success_sig.bg } else { theme.ink })
                        .when(tpl_saved, |b| b.border_1().border_color(success_sig.border))
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .active(move |s| s.bg(press_ink_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_press(move || {
                            let _ = save_slash_template_form(&cx_save, &st_save);
                        })
                        .child(
                            text(if tpl_saved {
                                "✓ 已保存"
                            } else if is_editing {
                                "保存修改"
                            } else {
                                "创建模板"
                            })
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if tpl_saved {
                                success_sig.ink
                            } else {
                                theme.ink_fg
                            }),
                        ),
                ),
        );

    render_inspector_section(
        theme,
        "本地 `/` 提示词模板管理（V3-10）",
        Some("严格支持可选 3 字段头（harness / model / thinking），保存或删除后与主窗双向同步"),
    )
    .child(
        view()
            .pt(px(10.))
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .child(
                text(SharedString::from(format!("共 {} 个模板", templates.len())))
                    .font_family(theme.fonts.mono_stack.clone())
                    .tabular_nums()
                    .text_size(code_font_px(theme))
                    .text_color(theme.text_faint),
            ),
    )
    .child(
        view()
            .mt(px(8.))
            .w_full()
            .rounded(theme.r_control)
            .bg(theme.inset)
            .border_1()
            .border_color(theme.line)
            .flex()
            .flex_row()
            .child(left_col)
            .child(right_col),
    )
}

fn sync_all_harness_defaults_to_core(cx: &FeatureCtx) {
    let defaults = cx
        .store
        .preferences
        .get_untracked()
        .to_core_harness_defaults();
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::SyncAllHarnessDefaults { defaults },
    )));
}

pub(crate) fn apply_manual_default_model(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    harness: HarnessKind,
    model_id: Option<String>,
) {
    let cleaned = model_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::ManualDefaultModel {
            harness,
            model_id: cleaned.clone(),
        },
    ));
    sync_all_harness_defaults_to_core(cx);
    {
        let mut d = state.drafts.borrow_mut();
        if d.default_model_harness == harness {
            d.manual_model_input = cleaned.clone().unwrap_or_default();
        }
    }
    state.clear_feedback();
    state.mark_inline_check("settings-save-manual-model");
    let msg = match cleaned {
        Some(id) => format!(
            "已将 {} 默认模型设为 {id}（同步作用于新会话与子会话派发）",
            harness.label()
        ),
        None => format!("已清空 {} 的手动默认模型（将自动回退）", harness.label()),
    };
    state.show_toast(ToastTone::Success, msg);
}

pub(crate) fn apply_default_thinking_level(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    harness: HarnessKind,
    level: Option<ThinkingLevel>,
) {
    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::DefaultThinkingLevel { harness, level },
    ));
    let effective_model = cx
        .store
        .preferences
        .get_untracked()
        .desired_new_session_model(harness)
        .map(str::to_string);
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::SetHarnessDefaults {
            harness,
            model_id: effective_model,
            thinking_level: level,
        },
    )));
    state.clear_feedback();
    let msg = match level {
        Some(lvl) => format!(
            "已将 {} 默认思考档位设为「{}」（同步作用于新会话与子会话派发）",
            harness.label(),
            lvl.label()
        ),
        None => format!(
            "已清除 {} 的默认思考档位（将回退默认档位）",
            harness.label()
        ),
    };
    state.show_toast(ToastTone::Success, msg);
}

pub(crate) fn save_harness_binary_path(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    harness: HarnessKind,
) -> Result<Option<String>, String> {
    let raw = state
        .drafts
        .borrow()
        .harness_path(harness)
        .trim()
        .trim_matches('"')
        .trim()
        .to_string();
    let cleaned = (!raw.is_empty()).then_some(raw);

    if let Some(ref p) = cleaned
        && !workbench_core::process::discovery::executable_file(std::path::Path::new(p))
    {
        let err = format!("{} 自定义路径不存在或不是可执行文件：{p}", harness.label());
        state.set_feedback(true, err.clone());
        state.show_toast(ToastTone::Error, err.clone());
        return Err(err);
    }

    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::HarnessBinaryOverride {
            harness,
            path: cleaned.clone(),
        },
    ));
    state
        .drafts
        .borrow_mut()
        .set_harness_path(harness, cleaned.clone().unwrap_or_default());
    let mut updated_prefs = cx.store.preferences.get_untracked();
    updated_prefs.set_custom_binary_path(harness, cleaned.clone());
    state.refresh_engine_probes(&updated_prefs);
    state.clear_feedback();
    state.mark_inline_check(format!("settings-save-path-{}", harness.code()));
    let msg = if cleaned.is_some() {
        format!(
            "已保存 {} 自定义路径（仅对后续新建任务生效，不影响当前运行中任务）",
            harness.label()
        )
    } else {
        format!(
            "已清除 {} 自定义路径并恢复自动探测（仅对后续新建任务生效）",
            harness.label()
        )
    };
    state.show_toast(ToastTone::Success, msg);
    Ok(cleaned)
}

pub(crate) fn reset_harness_binary_path(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    harness: HarnessKind,
) {
    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::HarnessBinaryOverride {
            harness,
            path: None,
        },
    ));
    state
        .drafts
        .borrow_mut()
        .set_harness_path(harness, String::new());
    let mut updated_prefs = cx.store.preferences.get_untracked();
    updated_prefs.set_custom_binary_path(harness, None);
    state.refresh_engine_probes(&updated_prefs);
    state.clear_feedback();
    state.show_toast(
        ToastTone::Info,
        format!(
            "已恢复 {} 自动探测（仅对后续新建任务生效，不影响当前运行中任务）",
            harness.label()
        ),
    );
}

/// Validates, normalizes, and dispatches `UpsertSlashTemplate` (and `DeleteSlashTemplate` on rename).
pub(crate) fn save_slash_template_form(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
) -> Result<SlashPromptTemplate, String> {
    let (orig_name, raw_name, raw_desc, raw_model, raw_body, tpl_harness, tpl_thinking) = {
        let d = state.drafts.borrow();
        (
            d.tpl_editing_original_name.clone(),
            d.tpl_name_input.clone(),
            d.tpl_desc_input.clone(),
            d.tpl_model_input.clone(),
            d.tpl_body_input.clone(),
            d.tpl_harness,
            d.tpl_thinking,
        )
    };

    let form_model = (!raw_model.trim().is_empty()).then(|| raw_model.trim().to_string());
    let parsed_res = if raw_body.trim_start().starts_with("---\n")
        || raw_body.trim_start().starts_with("---\r\n")
    {
        parse_slash_template_markdown(&raw_name, &raw_desc, &raw_body).map(|mut tpl| {
            if tpl.harness.is_none() {
                tpl.harness = tpl_harness;
            }
            if tpl.model.is_none() {
                tpl.model = form_model;
            }
            if tpl.thinking.is_none() {
                tpl.thinking = tpl_thinking;
            }
            tpl
        })
    } else {
        SlashPromptTemplate {
            name: raw_name,
            description: raw_desc,
            body: raw_body,
            harness: tpl_harness,
            model: form_model,
            thinking: tpl_thinking,
        }
        .validated()
    };

    let template = match parsed_res {
        Ok(tpl) => tpl,
        Err(err) => {
            state.set_feedback(true, err.clone());
            return Err(err);
        }
    };

    if let Some(old_name) = orig_name
        .as_deref()
        .filter(|orig| !orig.eq_ignore_ascii_case(&template.name))
    {
        cx.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::DeleteSlashTemplate {
                name: old_name.to_owned(),
            },
        )));
    }

    let saved_name = template.name.clone();
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::UpsertSlashTemplate {
            template: template.clone(),
        },
    )));
    state.drafts.borrow_mut().load_template_form(&template);
    state.clear_feedback();
    state.mark_inline_check("settings-btn-save-slash-template");
    state.show_toast(
        ToastTone::Success,
        format!("已保存模板 /{saved_name}，主窗 `/` 补全已同步"),
    );
    Ok(template)
}
