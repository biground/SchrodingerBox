//! Appearance, Software Update, Typography, Backdrop Transparency, Motion & Copy Settings page
//! (`SettingsSection::Appearance`, `WO-214`).
//!
//! All preference writes dispatch field-level `UiIntent::UpdatePreferencePatch` or
//! `UiIntent::SetThemeMode` (never overwriting the whole `UiPreferences` struct).

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::theme::{ColorPalette, SignalPriority, ThemeMode};

use crate::contracts::{FeatureCtx, UiIntent, UiPreferencePatch};
use crate::theme::{
    CODE_FONT_SIZE_MAX_PX, CODE_FONT_SIZE_MIN_PX, CodeFontSize, MotionPreference, NshTheme,
    PROSE_FONT_SIZE_MAX_PX, PROSE_FONT_SIZE_MIN_PX, ProseFontSize, SessionNavMode, UiDensity,
    format_font_size_px, parse_font_size_input, with_neutral_focus,
};
use crate::window::{Backdrop, active_backdrop, render_pipeline_label};

use super::shell::{
    code_font_px, render_choice_pill, render_hairline_panel, render_inspector_row,
    render_inspector_section, render_kv_row, render_segmented_tray, render_text_input, ui_font_px,
};
use super::state::SettingsShellState;
use super::updater::{
    AppUpdateStatus, current_app_version, download_issue, summarize_release_notes,
};

pub fn render_page(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
) -> AnyElement {
    let current_mode = cx.store.signals.theme_mode.get();
    let prefs = cx.store.preferences.get();
    let ui_font = ui_font_px(theme);
    let active_prose_px = prefs.effective_prose_size_px();
    let active_code_px = prefs.effective_code_size_px();
    let (prose_input_val, prose_error, code_input_val, code_error) = {
        let d = state.drafts.borrow();
        (
            d.prose_font_input.clone(),
            d.prose_font_error.clone(),
            d.code_font_input.clone(),
            d.code_font_error.clone(),
        )
    };
    let err_sig = theme.signal(SignalPriority::Error);

    let backdrop_label = match active_backdrop() {
        Backdrop::Acrylic => "Acrylic 半透明磨砂（由环境变量 WORKBENCH_BACKDROP 控制）",
        Backdrop::Mica => "Mica 云母材质（由环境变量 WORKBENCH_BACKDROP 控制）",
        Backdrop::Opaque => "Opaque 纯色不透明（降噪/兼容模式）",
    };

    view()
        .test_id("settings-page-appearance")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(22.))
        .child(render_software_update_section(cx, state, theme, prefs.auto_check_updates))
        .child(
            render_inspector_section(theme, "输入框", None)
                .child(render_inspector_row(
                    theme,
                    "主模型智能预测（默认关闭）",
                    None,
                    render_boolean_choices(
                        "settings-prompt-prediction",
                        prefs.prompt_prediction_enabled,
                        cx,
                        |enabled| {
                            UiIntent::UpdatePreferencePatch(
                                UiPreferencePatch::PromptPredictionEnabled(enabled),
                            )
                        },
                        theme,
                    ),
                    true,
                ))
                .child(
                    view().pt(px(4.)).child(
                        text("根据当前对话，预测你可能提出的追问、补充要求和下一步操作。无需额外调用模型。每轮预计增加约 180～230 个输入 Token 和 50～90 个输出 Token，实际消耗因模型和候选长度而异。预测信息可能保留在原生 CLI 会话历史中。")
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
                ),
        )
        .child(
            render_inspector_section(
                theme,
                "主题与导航",
                Some("主窗口、设置窗口与托盘恢复窗口实时同步并持久化"),
            )
            .child(
                view()
                    .py(px(12.))
                    .border_b_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .gap(px(12.))
                    .child(render_theme_option_card(
                        "settings-theme-dark",
                        ThemeMode::Dark,
                        "深色 (Graphite Dark)",
                        "低眩光深灰纸面与温暖琥珀焦点",
                        current_mode == ThemeMode::Dark,
                        cx,
                        theme,
                    ))
                    .child(render_theme_option_card(
                        "settings-theme-light",
                        ThemeMode::Light,
                        "浅色 (Plaster Light)",
                        "温和哑光浅灰纸面与清晰细分隔线",
                        current_mode == ThemeMode::Light,
                        cx,
                        theme,
                    )),
            )
            .child(render_inspector_row(
                theme,
                "活跃会话导航位置",
                Some(SharedString::from("会话列表默认显示在左侧栏或主区域顶部标签页")),
                render_segmented_tray(theme).children(
                    SessionNavMode::ALL.into_iter().enumerate().map(|(idx, nav_mode)| {
                        let cx_nav = cx.clone();
                        render_choice_pill(
                            &format!("settings-session-nav-mode-{idx}"),
                            nav_mode.label(),
                            prefs.session_nav_mode == nav_mode,
                            theme,
                            move || {
                                cx_nav.dispatch(UiIntent::UpdatePreferencePatch(
                                    UiPreferencePatch::SessionNavMode(nav_mode),
                                ));
                            },
                        )
                    }),
                ),
                true,
            )),
        )
        .child(
            render_inspector_section(
                theme,
                "字号与排版",
                Some("正文下限 15px · 代码下限 13px · 支持直接输入数值、步进微调与快捷预设"),
            )
            .child(render_inspector_row(
                theme,
                "正文字号（Markdown 阅读）",
                Some(SharedString::from(format!(
                    "合法区间 {:.0}–{:.0} px · 当前 {} px",
                    PROSE_FONT_SIZE_MIN_PX,
                    PROSE_FONT_SIZE_MAX_PX,
                    format_font_size_px(active_prose_px)
                ))),
                view()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(render_font_numeric_control(
                                "settings-prose",
                                prose_input_val,
                                "15–24",
                                prose_error.is_some(),
                                theme,
                                state,
                                {
                                    let cx_dec = cx.clone();
                                    let st_dec = Rc::clone(state);
                                    move || step_prose_font_size(&cx_dec, &st_dec, -0.5)
                                },
                                {
                                    let cx_inc = cx.clone();
                                    let st_inc = Rc::clone(state);
                                    move || step_prose_font_size(&cx_inc, &st_inc, 0.5)
                                },
                                {
                                    let cx_ch = cx.clone();
                                    let st_ch = Rc::clone(state);
                                    move |raw: &str| on_prose_font_input_changed(&cx_ch, &st_ch, raw)
                                },
                                {
                                    let cx_sub = cx.clone();
                                    let st_sub = Rc::clone(state);
                                    Rc::new(move |_raw: &str| {
                                        commit_or_revert_prose_font_input(&cx_sub, &st_sub);
                                    })
                                },
                            ))
                            .child(render_segmented_tray(theme).children(
                                ProseFontSize::ALL.into_iter().enumerate().map(|(idx, preset)| {
                                    let selected = (active_prose_px - preset.px_size()).abs() < 0.05
                                        && (prefs.prose_size_px_x10.is_some()
                                            || prefs.prose_size == preset);
                                    let cx_p = cx.clone();
                                    let st_p = Rc::clone(state);
                                    render_choice_pill(
                                        &format!("settings-prose-size-{idx}"),
                                        preset.label(),
                                        selected,
                                        theme,
                                        move || {
                                            cx_p.dispatch(UiIntent::UpdatePreferencePatch(
                                                UiPreferencePatch::ProseFontSize(preset),
                                            ));
                                            let mut d = st_p.drafts.borrow_mut();
                                            d.prose_font_input =
                                                format_font_size_px(preset.px_size());
                                            d.prose_font_error = None;
                                            drop(d);
                                            st_p.bump();
                                        },
                                    )
                                }),
                            )),
                    )
                    .when_some(prose_error, |col, err| {
                        col.child(
                            text(SharedString::from(err))
                                .text_size(ui_font)
                                .text_color(err_sig.ink),
                        )
                    }),
                false,
            ))
            .child(render_inspector_row(
                theme,
                "代码字号（代码块 / Diff / 输出）",
                Some(SharedString::from(format!(
                    "合法区间 {:.0}–{:.0} px · 当前 {} px（等宽 tnum）",
                    CODE_FONT_SIZE_MIN_PX,
                    CODE_FONT_SIZE_MAX_PX,
                    format_font_size_px(active_code_px)
                ))),
                view()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(render_font_numeric_control(
                                "settings-code",
                                code_input_val,
                                "13–22",
                                code_error.is_some(),
                                theme,
                                state,
                                {
                                    let cx_dec = cx.clone();
                                    let st_dec = Rc::clone(state);
                                    move || step_code_font_size(&cx_dec, &st_dec, -0.5)
                                },
                                {
                                    let cx_inc = cx.clone();
                                    let st_inc = Rc::clone(state);
                                    move || step_code_font_size(&cx_inc, &st_inc, 0.5)
                                },
                                {
                                    let cx_ch = cx.clone();
                                    let st_ch = Rc::clone(state);
                                    move |raw: &str| on_code_font_input_changed(&cx_ch, &st_ch, raw)
                                },
                                {
                                    let cx_sub = cx.clone();
                                    let st_sub = Rc::clone(state);
                                    Rc::new(move |_raw: &str| {
                                        commit_or_revert_code_font_input(&cx_sub, &st_sub);
                                    })
                                },
                            ))
                            .child(render_segmented_tray(theme).children(
                                CodeFontSize::ALL.into_iter().enumerate().map(|(idx, preset)| {
                                    let selected = (active_code_px - preset.px_size()).abs() < 0.05
                                        && (prefs.code_size_px_x10.is_some()
                                            || prefs.code_size == preset);
                                    let cx_c = cx.clone();
                                    let st_c = Rc::clone(state);
                                    render_choice_pill(
                                        &format!("settings-code-size-{idx}"),
                                        preset.label(),
                                        selected,
                                        theme,
                                        move || {
                                            cx_c.dispatch(UiIntent::UpdatePreferencePatch(
                                                UiPreferencePatch::CodeFontSize(preset),
                                            ));
                                            let mut d = st_c.drafts.borrow_mut();
                                            d.code_font_input =
                                                format_font_size_px(preset.px_size());
                                            d.code_font_error = None;
                                            drop(d);
                                            st_c.bump();
                                        },
                                    )
                                }),
                            )),
                    )
                    .when_some(code_error, |col, err| {
                        col.child(
                            text(SharedString::from(err))
                                .text_size(ui_font)
                                .text_color(err_sig.ink),
                        )
                    }),
                false,
            ))
            .child(render_inspector_row(
                theme,
                "界面密度",
                Some(SharedString::from("紧凑适合小屏，舒适适合长时阅读")),
                render_segmented_tray(theme).children(UiDensity::ALL.into_iter().enumerate().map(
                    |(idx, density)| {
                        let cx_d = cx.clone();
                        render_choice_pill(
                            &format!("settings-ui-density-{idx}"),
                            density.label(),
                            prefs.density == density,
                            theme,
                            move || {
                                cx_d.dispatch(UiIntent::UpdatePreferencePatch(
                                    UiPreferencePatch::Density(density),
                                ));
                            },
                        )
                    },
                )),
                false,
            ))
            .child(view().pt(px(12.)).child(render_typography_live_preview(theme))),
        )
        .child(
            render_inspector_section(
                theme,
                "透明度、动效与文案",
                Some("同步 NSH 系统 reduce_motion 与窗口背景材质状态"),
            )
            .child(render_inspector_row(
                theme,
                "趣味执行文案",
                Some(SharedString::from(
                    "工具与思考过程收起时展示 174 条随机趣味文案，关闭后恢复标准统计",
                )),
                render_boolean_choices(
                    "settings-humorous-process-copy",
                    prefs.humorous_process_copy,
                    cx,
                    |enabled| {
                        UiIntent::UpdatePreferencePatch(UiPreferencePatch::HumorousProcessCopy(
                            enabled,
                        ))
                    },
                    theme,
                ),
                false,
            ))
            .child(render_inspector_row(
                theme,
                "减弱动态 / 降噪动效",
                Some(SharedString::from(if theme.reduce_motion {
                    "当前生效：已减弱动态（Reduce Motion = true）"
                } else {
                    "当前生效：正常动态（Reduce Motion = false）"
                })),
                render_segmented_tray(theme).children(
                    MotionPreference::ALL.into_iter().enumerate().map(|(idx, motion)| {
                        let cx_m = cx.clone();
                        render_choice_pill(
                            &format!("settings-motion-pref-{idx}"),
                            motion.label(),
                            prefs.motion == motion,
                            theme,
                            move || {
                                cx_m.dispatch(UiIntent::UpdatePreferencePatch(
                                    UiPreferencePatch::Motion(motion),
                                ));
                            },
                        )
                    }),
                ),
                false,
            ))
            .child(render_kv_row(theme, "窗口透明度与材质", backdrop_label, false))
            .child(render_kv_row(
                theme,
                "渲染管线",
                render_pipeline_label(),
                true,
            ))
            .child(render_kv_row(
                theme,
                "流式文本动效 / 光标空闲策略",
                "逐词淡入固定关闭 · 5 秒无输入自动停止闪烁",
                false,
            ))
            .child(render_kv_row(
                theme,
                "当前解析字体栈",
                format!(
                    "UI: {} ({:.1} px) · Mono: {} ({:.1} px · tnum)",
                    theme.fonts.ui_primary,
                    theme.typo.prose_size.max(15.0),
                    theme.fonts.mono_primary,
                    theme.typo.code_size.max(13.0)
                ),
                true,
            )),
        )
        .into_element()
}

pub(crate) fn step_prose_font_size(cx: &FeatureCtx, state: &Rc<SettingsShellState>, delta: f32) {
    let cur = cx
        .store
        .preferences
        .get_untracked()
        .effective_prose_size_px();
    let next = ((cur + delta) * 2.0).round() / 2.0;
    let clamped = next.clamp(PROSE_FONT_SIZE_MIN_PX, PROSE_FONT_SIZE_MAX_PX);
    let x10 = (clamped * 10.0).round() as u16;
    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::ProseFontSizePxX10(Some(x10)),
    ));
    let mut d = state.drafts.borrow_mut();
    d.prose_font_input = format_font_size_px(clamped);
    d.prose_font_error = None;
    drop(d);
    state.bump();
}

pub(crate) fn step_code_font_size(cx: &FeatureCtx, state: &Rc<SettingsShellState>, delta: f32) {
    let cur = cx
        .store
        .preferences
        .get_untracked()
        .effective_code_size_px();
    let next = ((cur + delta) * 2.0).round() / 2.0;
    let clamped = next.clamp(CODE_FONT_SIZE_MIN_PX, CODE_FONT_SIZE_MAX_PX);
    let x10 = (clamped * 10.0).round() as u16;
    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::CodeFontSizePxX10(Some(x10)),
    ));
    let mut d = state.drafts.borrow_mut();
    d.code_font_input = format_font_size_px(clamped);
    d.code_font_error = None;
    drop(d);
    state.bump();
}

pub(crate) fn on_prose_font_input_changed(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    raw: &str,
) {
    let mut d = state.drafts.borrow_mut();
    d.prose_font_input = raw.to_owned();
    match parse_font_size_input(raw, PROSE_FONT_SIZE_MIN_PX, PROSE_FONT_SIZE_MAX_PX) {
        Ok(px_val) => {
            d.prose_font_error = None;
            drop(d);
            let cur = cx
                .store
                .preferences
                .get_untracked()
                .effective_prose_size_px();
            if (cur - px_val).abs() >= 0.05 {
                let x10 = (px_val * 10.0).round() as u16;
                cx.dispatch(UiIntent::UpdatePreferencePatch(
                    UiPreferencePatch::ProseFontSizePxX10(Some(x10)),
                ));
            }
        }
        Err(err) => {
            d.prose_font_error = Some(err);
            drop(d);
        }
    }
    state.bump();
}

pub(crate) fn on_code_font_input_changed(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    raw: &str,
) {
    let mut d = state.drafts.borrow_mut();
    d.code_font_input = raw.to_owned();
    match parse_font_size_input(raw, CODE_FONT_SIZE_MIN_PX, CODE_FONT_SIZE_MAX_PX) {
        Ok(px_val) => {
            d.code_font_error = None;
            drop(d);
            let cur = cx
                .store
                .preferences
                .get_untracked()
                .effective_code_size_px();
            if (cur - px_val).abs() >= 0.05 {
                let x10 = (px_val * 10.0).round() as u16;
                cx.dispatch(UiIntent::UpdatePreferencePatch(
                    UiPreferencePatch::CodeFontSizePxX10(Some(x10)),
                ));
            }
        }
        Err(err) => {
            d.code_font_error = Some(err);
            drop(d);
        }
    }
    state.bump();
}

pub(crate) fn commit_or_revert_prose_font_input(cx: &FeatureCtx, state: &Rc<SettingsShellState>) {
    let raw = state.drafts.borrow().prose_font_input.clone();
    let target = match parse_font_size_input(&raw, PROSE_FONT_SIZE_MIN_PX, PROSE_FONT_SIZE_MAX_PX) {
        Ok(px_val) => {
            let x10 = (px_val * 10.0).round() as u16;
            cx.dispatch(UiIntent::UpdatePreferencePatch(
                UiPreferencePatch::ProseFontSizePxX10(Some(x10)),
            ));
            px_val
        }
        Err(_) => cx
            .store
            .preferences
            .get_untracked()
            .effective_prose_size_px(),
    };
    let mut d = state.drafts.borrow_mut();
    d.prose_font_error = None;
    d.prose_font_input = format_font_size_px(target);
    drop(d);
    state.bump();
}

pub(crate) fn commit_or_revert_code_font_input(cx: &FeatureCtx, state: &Rc<SettingsShellState>) {
    let raw = state.drafts.borrow().code_font_input.clone();
    let target = match parse_font_size_input(&raw, CODE_FONT_SIZE_MIN_PX, CODE_FONT_SIZE_MAX_PX) {
        Ok(px_val) => {
            let x10 = (px_val * 10.0).round() as u16;
            cx.dispatch(UiIntent::UpdatePreferencePatch(
                UiPreferencePatch::CodeFontSizePxX10(Some(x10)),
            ));
            px_val
        }
        Err(_) => cx
            .store
            .preferences
            .get_untracked()
            .effective_code_size_px(),
    };
    let mut d = state.drafts.borrow_mut();
    d.code_font_error = None;
    d.code_font_input = format_font_size_px(target);
    drop(d);
    state.bump();
}

#[allow(clippy::too_many_arguments)]
fn render_font_numeric_control(
    id_prefix: &'static str,
    value: String,
    placeholder: &'static str,
    has_error: bool,
    theme: &NshTheme,
    state: &Rc<SettingsShellState>,
    on_dec: impl Fn() + 'static,
    on_inc: impl Fn() + 'static,
    on_change: impl Fn(&str) + 'static,
    on_submit: Rc<dyn Fn(&str)>,
) -> View {
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let control_h = px(theme.space_control_h.0.max(34.0));

    let make_step_btn = |suffix: &'static str, glyph: &'static str| {
        view()
            .test_id(&format!("{id_prefix}-{suffix}"))
            .w(px(32.))
            .h(control_h)
            .rounded(theme.r_chip)
            .bg(theme.inset)
            .border_1()
            .border_color(theme.line)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(press_bg))
            .flex()
            .items_center()
            .justify_center()
            .child(
                text(glyph)
                    .font_family(theme.fonts.mono_stack.clone())
                    .text_size(ui_font)
                    .text_color(theme.text),
            )
    };

    view()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .child(make_step_btn("dec", "−").on_press(on_dec))
        .child(view().w(px(82.)).child(render_text_input(
            &format!("{id_prefix}-input"),
            value,
            placeholder,
            theme,
            state,
            has_error,
            on_change,
            Some(on_submit),
        )))
        .child(make_step_btn("inc", "+").on_press(on_inc))
        .child(
            text("px")
                .font_family(theme.fonts.mono_stack.clone())
                .text_size(code_font_px(theme))
                .text_color(theme.text_faint),
        )
}

fn render_typography_live_preview(theme: &NshTheme) -> View {
    let prose_px = theme.typo.prose_size.max(15.0);
    let prose_lh = theme.typo.prose_line_height_dip().max(prose_px * 1.45);
    let code_px = theme.typo.code_size.max(13.0);
    let code_lh = theme.typo.code_line_height.max(code_px * 1.45);

    render_hairline_panel(theme)
        .test_id("settings-typography-live-preview")
        .bg(theme.panel)
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .pb(px(8.))
                .border_b_1()
                .border_color(theme.line)
                .child(
                    text("实时排版预览 · LIVE PREVIEW")
                        .text_size(ui_font_px(theme))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.brand),
                )
                .child(
                    text(SharedString::from(format!(
                        "正文 {} px · 代码 {} px",
                        format_font_size_px(prose_px),
                        format_font_size_px(code_px)
                    )))
                    .font_family(theme.fonts.mono_stack.clone())
                    .tabular_nums()
                    .text_size(code_font_px(theme))
                    .text_color(theme.text_faint),
                ),
        )
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text("精密工作台 · Typography Live Preview")
                        .text_size(px((prose_px * 1.15).max(17.0)))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text("中文与 English Markdown 混排实时预览：修改上方正文字号或代码字号数值时，行高、字重对比与代码块密度将即时同步变化。")
                        .text_size(px(prose_px))
                        .line_height(px(prose_lh))
                        .text_color(theme.text),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            text("行内代码参照：")
                                .text_size(px(prose_px))
                                .line_height(px(prose_lh))
                                .text_color(theme.text_muted),
                        )
                        .child(
                            view()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(theme.r_chip)
                                .bg(theme.accent)
                                .child(
                                    text("worktree_policy = \"forbid\"")
                                        .font_family(theme.fonts.mono_stack.clone())
                                        .text_size(px(code_px))
                                        .text_color(theme.accent_fg),
                                ),
                        ),
                ),
        )
        .child(
            view()
                .w_full()
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    text("fn estimate_quota(used_pct: f64, spent_usd: f64) -> Option<f64> {")
                        .font_family(theme.fonts.mono_stack.clone())
                        .tabular_nums()
                        .text_size(px(code_px))
                        .line_height(px(code_lh))
                        .text_color(theme.text),
                )
                .child(
                    text("    (used_pct >= 1.0 && spent_usd >= 0.01).then(|| spent_usd / (used_pct / 100.0))")
                        .font_family(theme.fonts.mono_stack.clone())
                        .tabular_nums()
                        .text_size(px(code_px))
                        .line_height(px(code_lh))
                        .text_color(theme.text),
                )
                .child(
                    text("}")
                        .font_family(theme.fonts.mono_stack.clone())
                        .tabular_nums()
                        .text_size(px(code_px))
                        .line_height(px(code_lh))
                        .text_color(theme.text),
                ),
        )
}

fn render_software_update_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    auto_check_updates: bool,
) -> View {
    let status = state.updater.status();
    let ui_font = ui_font_px(theme);
    let busy = status.is_busy();
    let checking = matches!(status, AppUpdateStatus::Checking);

    let mut download_release = None;
    let status_badge_text: Option<String> = match &status {
        AppUpdateStatus::Idle => None,
        AppUpdateStatus::Checking => Some("正在检查更新…".to_string()),
        AppUpdateStatus::UpToDate { latest } => Some(format!("已是最新 ({latest})")),
        AppUpdateStatus::Available { release } => {
            if download_issue(release).is_none() {
                download_release = Some(release.clone());
            }
            Some(format!("发现新版本 {}", release.tag_name))
        }
        AppUpdateStatus::Downloading { release } => {
            Some(format!("下载中 {} (SHA-256)", release.tag_name))
        }
        AppUpdateStatus::Installing { release } => Some(format!("正在安装 {}", release.tag_name)),
        AppUpdateStatus::ReadyToOpen { release, .. } => {
            Some(format!("{} 已校验就绪", release.tag_name))
        }
        AppUpdateStatus::Failed { retry_release, .. } => {
            download_release = retry_release.clone();
            Some("更新失败".to_string())
        }
    };

    let make_action_btn = |test_id: &'static str, label: &'static str, primary: bool| {
        let fg = if primary {
            theme.brand_fg
        } else if busy {
            theme.text_faint
        } else {
            theme.text
        };
        view()
            .test_id(test_id)
            .h(px(theme.space_control_h.0.max(34.0)))
            .px(px(14.))
            .rounded(theme.r_control)
            .flex()
            .items_center()
            .justify_center()
            .when(primary, |b| b.bg(theme.brand))
            .when(!primary, |b| {
                b.bg(theme.inset).border_1().border_color(theme.line_strong)
            })
            .when(!busy, |b| b.cursor_pointer().hover(|s| s.opacity(0.9)))
            .child(
                text(label)
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg),
            )
    };

    let st_check = Rc::clone(state);
    let ui_check = Rc::clone(&cx.store);
    let st_dl = Rc::clone(state);
    let cx_dl = cx.clone();

    let mut banner = render_hairline_panel(theme).bg(theme.panel).child(
        view()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(12.))
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        text(current_app_version())
                            .test_id("settings-app-version")
                            .font_family(theme.fonts.mono_stack.clone())
                            .tabular_nums()
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                    )
                    .when_some(status_badge_text, |row, badge| {
                        let sig = if matches!(status, AppUpdateStatus::Failed { .. }) {
                            theme.signal(SignalPriority::Error)
                        } else if matches!(
                            status,
                            AppUpdateStatus::UpToDate { .. } | AppUpdateStatus::ReadyToOpen { .. }
                        ) {
                            theme.signal(SignalPriority::Success)
                        } else {
                            theme.signal(SignalPriority::Pending)
                        };
                        row.child(
                            view()
                                .px(px(10.))
                                .py(px(3.))
                                .rounded_full()
                                .bg(sig.bg)
                                .border_1()
                                .border_color(sig.border)
                                .child(
                                    text(SharedString::from(badge))
                                        .text_size(ui_font)
                                        .text_color(sig.ink),
                                ),
                        )
                    }),
            )
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .when(download_release.is_some(), |row| {
                        let label = if matches!(status, AppUpdateStatus::Failed { .. }) {
                            "重试下载并更新"
                        } else {
                            "下载并更新"
                        };
                        let st_d = Rc::clone(&st_dl);
                        let cx_d = cx_dl.clone();
                        row.child(
                            make_action_btn("settings-download-update", label, true).on_press(
                                move || {
                                    st_d.updater.trigger_download_and_install(
                                        Rc::clone(&st_d),
                                        cx_d.clone(),
                                    );
                                },
                            ),
                        )
                    })
                    .child(
                        make_action_btn(
                            "settings-check-update",
                            if checking {
                                "正在检查更新…"
                            } else {
                                "检查更新"
                            },
                            false,
                        )
                        .when(!busy, |b| {
                            b.on_press(move || {
                                st_check.updater.trigger_check(
                                    Rc::clone(&st_check),
                                    Rc::clone(&ui_check),
                                    false,
                                );
                            })
                        }),
                    ),
            ),
    );

    match &status {
        AppUpdateStatus::Available { release } => {
            let notes = summarize_release_notes(&release.body, 3);
            if !notes.is_empty() {
                banner = banner.child(
                    text(SharedString::from(notes))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                );
            }
            if let Some(issue) = download_issue(release) {
                banner = banner.child(text(issue).text_size(ui_font).text_color(theme.text_muted));
            }
        }
        AppUpdateStatus::ReadyToOpen {
            release,
            file_path,
            instruction,
        } => {
            banner = banner.child(
                text(SharedString::from(format!(
                    "{} 已下载并通过校验。{} · {}",
                    release.tag_name,
                    instruction,
                    file_path.display()
                )))
                .text_size(ui_font)
                .text_color(theme.text_muted),
            );
        }
        AppUpdateStatus::Failed { message, .. } => {
            banner = banner.child(
                text(SharedString::from(summarize_release_notes(message, 2)))
                    .text_size(ui_font)
                    .text_color(theme.bad_ink),
            );
        }
        _ => {}
    }

    render_inspector_section(
        theme,
        "软件更新",
        Some("GitHub Releases · SHA-256 校验后自动重启升级"),
    )
    .child(view().pt(px(10.)).child(banner))
    .child(render_inspector_row(
        theme,
        "启动时自动检查更新",
        Some(SharedString::from(
            "仅检查是否有新版本，未经确认不会自动下载",
        )),
        render_boolean_choices(
            "settings-auto-check-updates",
            auto_check_updates,
            cx,
            |enabled| UiIntent::UpdatePreferencePatch(UiPreferencePatch::AutoCheckUpdates(enabled)),
            theme,
        ),
        true,
    ))
}

fn render_boolean_choices(
    id: &'static str,
    current: bool,
    cx: &FeatureCtx,
    build_intent: fn(bool) -> UiIntent,
    theme: &NshTheme,
) -> View {
    let cx_on = cx.clone();
    let cx_off = cx.clone();
    render_segmented_tray(theme)
        .child(render_choice_pill(
            &format!("{id}-on"),
            "开启",
            current,
            theme,
            move || cx_on.dispatch(build_intent(true)),
        ))
        .child(render_choice_pill(
            &format!("{id}-off"),
            "关闭",
            !current,
            theme,
            move || cx_off.dispatch(build_intent(false)),
        ))
}

fn render_theme_option_card(
    test_id: &'static str,
    mode: ThemeMode,
    title: &'static str,
    desc: &'static str,
    selected: bool,
    cx: &FeatureCtx,
    theme: &NshTheme,
) -> AnyElement {
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let cx_click = cx.clone();

    with_neutral_focus(
        view()
            .test_id(test_id)
            .flex_1()
            .p(px(12.))
            .rounded(theme.r_control)
            .cursor_pointer()
            .bg(if selected { theme.active } else { theme.inset })
            .border_1()
            .border_color(if selected { theme.brand } else { theme.line })
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(press_bg))
            .on_press(move || {
                cx_click.dispatch(UiIntent::SetThemeMode(mode));
            })
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(render_theme_mini_preview(mode, theme))
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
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
            .child(text(desc).text_size(ui_font).text_color(theme.text_muted)),
        theme,
    )
    .into_element()
}

fn render_theme_mini_preview(mode: ThemeMode, theme: &NshTheme) -> View {
    let p = ColorPalette::for_mode(mode);
    let bg = Hsla::from(rgb(p.bg));
    let panel = Hsla::from(rgb(p.panel));
    let inset = Hsla::from(rgb(p.inset));
    let line = Hsla::from(rgb(p.line)).opacity(if mode == ThemeMode::Dark { 0.14 } else { 0.18 });
    let ink = Hsla::from(rgb(p.text)).opacity(0.65);
    let brand = Hsla::from(rgb(p.brand));

    view()
        .w_full()
        .h(px(58.))
        .rounded(theme.r_chip)
        .bg(bg)
        .border_1()
        .border_color(line)
        .overflow_hidden()
        .flex()
        .flex_row()
        .child(
            view()
                .w(px(46.))
                .h_full()
                .bg(inset)
                .border_r_1()
                .border_color(line)
                .p(px(6.))
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(view().w_full().h(px(6.)).rounded(px(2.)).bg(brand))
                .child(view().w(px(28.)).h(px(4.)).rounded(px(2.)).bg(ink))
                .child(view().w(px(22.)).h(px(4.)).rounded(px(2.)).bg(ink)),
        )
        .child(
            view()
                .flex_1()
                .h_full()
                .p(px(8.))
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    view()
                        .w_full()
                        .h(px(22.))
                        .rounded(px(4.))
                        .bg(panel)
                        .border_1()
                        .border_color(line),
                )
                .child(
                    view()
                        .w(px(86.))
                        .h(px(12.))
                        .rounded(px(4.))
                        .bg(brand.opacity(0.28)),
                ),
        )
}
