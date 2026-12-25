//! Decoupled full-window Image & Table Lightbox overlay (`WO-210`, `WO-200 §5.2`,
//! GPUI `table.rs` & `thread/mod.rs` 1:1).
//!
//! Guarantees:
//! - Image lightbox captures full-window wheel events on a non-scrolling modal root so
//!   background transcript scrolling/zooming is strictly 0.
//! - Supports 4 zoom levels (`Fit`, `100%`, `150%`, `200%`), `Shift+Wheel` / plain wheel zoom,
//!   drag panning clamped strictly within overflow margin, `0` / `+` / `-` reset/step, and `Esc`
//!   dismissal.
//! - Table lightbox provides bidirectional scrolling (`Shift+Wheel` horizontal mapping when
//!   overflowing), keyboard navigation (`Up/Down` 64 DIP, `Left/Right` 80 DIP, `PageUp/PageDown`
//!   260 DIP), Markdown copy, and `Esc` dismissal.
//! - Synchronously updates `store.overlays.lightbox_open` & `signals.overlay_rev` and invokes
//!   `restore_focus` on close.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use nsh_base::{MarkdownOptions, text_view};
use nsh_core::element::{ImageSrc, try_os};
use nsh_core::prelude::*;
use workbench_core::model::{
    ImageAttachment, MAX_IMAGE_ATTACHMENT_BYTES, TranscriptItem, attachments_dir_for_db_path,
    normalize_supported_mime_type, resolve_attachment_path, validate_image_dimensions,
};

use crate::contracts::{FeatureCtx, LightboxOpenRequest, LightboxTargetKind};
use crate::runtime::bootstrap_snapshot;
use crate::store::{DirtyFlags, Origin, RowKey, UiStore};
use crate::theme::current_theme;

use super::table_scroll::{ParsedTableBlock, table_scrollbar_theme};
use super::{MessageExtrasController, extras_prose_font_px, extras_ui_font_px};

/// Standard image lightbox zoom multipliers (`0.0` = Fit to viewport; `1..=3` = `1x`, `1.5x`, `2x`).
pub const IMAGE_ZOOM_LEVELS: [f32; 4] = [0.0, 1.0, 1.5, 2.0];

/// Library inspector image lightbox zoom multipliers (`WO-200 §5.2`).
pub const LIBRARY_ZOOM_LEVELS: [f32; 4] = [1.0, 1.35, 1.8, 2.4];

/// Keyboard scroll step constants matching GPUI `TableLightbox` 1:1 (`WO-200 §5.1`).
pub const TABLE_KEY_STEP_Y_DIP: f32 = 64.0;
pub const TABLE_KEY_STEP_X_DIP: f32 = 80.0;
pub const TABLE_KEY_PAGE_Y_DIP: f32 = 260.0;

/// Active image lightbox presentation & pan/zoom state.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageLightboxState {
    pub row_key: RowKey,
    pub source_id: String,
    pub resolved_uri: Option<String>,
    pub title: String,
    pub mime_type: Option<String>,
    pub natural_size: Option<(u32, u32)>,
    pub zoom_level: usize,
    pub pan_x: f32,
    pub pan_y: f32,
    pub dragging: bool,
    pub drag_origin: Point<Points>,
    pub drag_start_pan: (f32, f32),
    pub error: Option<String>,
}

impl ImageLightboxState {
    pub fn zoom_label(&self) -> &'static str {
        match self.zoom_level {
            0 => "适应窗口",
            1 => "100%",
            2 => "150%",
            _ => "200%",
        }
    }

    pub fn effective_scale(&self, scale_factor: f32) -> Option<f32> {
        let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let mult = IMAGE_ZOOM_LEVELS
            .get(self.zoom_level)
            .copied()
            .unwrap_or(0.0);
        (mult > 0.0).then_some(mult / sf)
    }

    pub fn set_zoom_level(&mut self, next: usize) -> bool {
        let clamped = next.min(IMAGE_ZOOM_LEVELS.len().saturating_sub(1));
        if self.zoom_level != clamped {
            self.zoom_level = clamped;
            // Changing zoom level always resets pan offset (`WO-200 §5.2`).
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            self.dragging = false;
            true
        } else {
            false
        }
    }

    pub fn reset_view(&mut self) {
        self.zoom_level = 0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.dragging = false;
    }
}

/// Active fullscreen table lightbox state.
#[derive(Debug, Clone, PartialEq)]
pub struct TableLightboxState {
    pub row_key: RowKey,
    pub table: ParsedTableBlock,
    pub title: String,
    pub copied: bool,
    pub scroll_x: f32,
    pub scroll_y: f32,
}

/// Unified modal lightbox content owned by [`MessageExtrasController`].
#[derive(Debug, Clone, PartialEq)]
pub enum LightboxContent {
    Image(ImageLightboxState),
    Table(TableLightboxState),
}

/// Pure image lightbox wheel zoom transition (`WO-200 §5.2`).
///
/// - Reads `dy = event.delta.points(px(20.)).y.0`.
/// - NSH positive `dy` zooms out (decreases level), negative `dy` zooms in (increases level),
///   strictly clamped to `0..=3`.
/// - Pure horizontal input (`|dy| < 0.01`, e.g. OS-swapped `Shift+Wheel`) is absorbed without
///   guessing direction or changing zoom level.
pub fn image_wheel(level: usize, event: &WheelEvent) -> usize {
    let dy = event.delta.points(px(20.0)).y.0;
    if !dy.is_finite() || dy.abs() < 0.01 {
        return level.min(3);
    }
    if dy < 0.0 {
        level.saturating_add(1).min(3)
    } else {
        level.saturating_sub(1)
    }
}

/// Clamps image drag pan `(pan_x, pan_y)` strictly within the overflow margin relative to the
/// viewport (`WO-200 §5.2`).
pub fn clamp_image_pan(
    pan_x: f32,
    pan_y: f32,
    scaled_w: f32,
    scaled_h: f32,
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32) {
    let max_x = ((scaled_w - viewport_w) * 0.5).max(0.0);
    let max_y = ((scaled_h - viewport_h) * 0.5).max(0.0);
    let cx = if pan_x.is_finite() {
        pan_x.clamp(-max_x, max_x)
    } else {
        0.0
    };
    let cy = if pan_y.is_finite() {
        pan_y.clamp(-max_y, max_y)
    } else {
        0.0
    };
    (cx, cy)
}

/// Computes horizontal scroll delta in the table lightbox for explicit `Shift + pure vertical wheel`
/// when horizontal overflow exists (`WO-200 §5.1`).
pub fn table_lightbox_shift_wheel_target(
    event: &WheelEvent,
    current_x: f32,
    max_x: f32,
) -> Option<f32> {
    if !event.modifiers.shift || !max_x.is_finite() || max_x <= 0.5 {
        return None;
    }
    let delta = event.delta.points(px(20.0));
    let dx = delta.x.0;
    let dy = delta.y.0;
    if !dx.is_finite() || !dy.is_finite() || dx.abs() >= 0.01 || dy.abs() < 0.01 {
        return None;
    }
    Some((current_x + dy).clamp(0.0, max_x))
}

/// Returns `true` strictly for allowed inline image URI schemes (`P2-5`).
///
/// Permits `http://`, `https://`, `data:image/`, and `workbench-attachment://`; explicitly
/// rejects `file://`, arbitrary local/UNC filesystem paths, `javascript:`, and control chars.
pub fn is_allowed_inline_image_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("data:image/")
        || lower.starts_with("workbench-attachment://")
}

/// Resolves an image source (either a persisted `ImageAttachment` validated for size, dimensions,
/// MIME, and relative path safety, or an allowlisted inline image URI).
pub fn resolve_image_lightbox_state(ui: &UiStore, req: &LightboxOpenRequest) -> ImageLightboxState {
    let attachment = find_image_attachment(ui, &req.row_key, &req.source_id);
    if let Some(att) = attachment {
        let title = req
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| att.display_name());
        let validation_err = validate_image_attachment_for_lightbox(&att);
        let resolved_uri = if validation_err.is_none() {
            resolve_attachment_file_uri(&att.rel_path)
        } else {
            None
        };
        let error = validation_err.or_else(|| {
            if resolved_uri.is_none() {
                Some(format!("无法解析本地图片路径：{}", att.rel_path))
            } else {
                None
            }
        });
        return ImageLightboxState {
            row_key: req.row_key.clone(),
            source_id: req.source_id.clone(),
            resolved_uri,
            title,
            mime_type: Some(att.mime_type),
            natural_size: Some((att.width, att.height)),
            zoom_level: 0,
            pan_x: 0.0,
            pan_y: 0.0,
            dragging: false,
            drag_origin: Point::default(),
            drag_start_pan: (0.0, 0.0),
            error,
        };
    }

    let trimmed = req.source_id.trim();
    let title = req
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| {
            if trimmed.is_empty() {
                "图片预览".to_owned()
            } else {
                trimmed.to_owned()
            }
        });
    let (resolved_uri, error) = if trimmed.is_empty() {
        (None, Some("图片来源为空，无法打开灯箱".to_owned()))
    } else if !is_allowed_inline_image_uri(trimmed) {
        (
            None,
            Some(
                "不支持或受限的图片 URI 协议（仅允许 http/https/data:image/workbench-attachment）"
                    .to_owned(),
            ),
        )
    } else {
        (Some(trimmed.to_owned()), None)
    };
    ImageLightboxState {
        row_key: req.row_key.clone(),
        source_id: req.source_id.clone(),
        resolved_uri,
        title,
        mime_type: None,
        natural_size: None,
        zoom_level: 0,
        pan_x: 0.0,
        pan_y: 0.0,
        dragging: false,
        drag_origin: Point::default(),
        drag_start_pan: (0.0, 0.0),
        error,
    }
}

fn validate_image_attachment_for_lightbox(att: &ImageAttachment) -> Option<String> {
    if normalize_supported_mime_type(&att.mime_type).is_none() {
        return Some(format!("不支持的图片 MIME 类型：{}", att.mime_type));
    }
    if att.byte_len == 0 || att.byte_len > MAX_IMAGE_ATTACHMENT_BYTES as u64 {
        return Some(format!("图片体积超出安全上限：{}", att.format_size()));
    }
    if let Err(err) = validate_image_dimensions(att.width, att.height) {
        return Some(err);
    }
    if let Some(root) = attachments_root_dir()
        && let Err(err) = resolve_attachment_path(&root, &att.rel_path)
    {
        return Some(err);
    }
    None
}

fn attachments_root_dir() -> Option<PathBuf> {
    bootstrap_snapshot()
        .and_then(|snap| snap.db_path)
        .map(|db| attachments_dir_for_db_path(&db))
}

fn resolve_attachment_file_uri(rel_path: &str) -> Option<String> {
    let root = attachments_root_dir()?;
    let abs = resolve_attachment_path(&root, rel_path).ok()?;
    let normalized = abs.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        Some(format!("file://{normalized}"))
    } else {
        Some(format!("file:///{normalized}"))
    }
}

fn find_image_attachment(
    ui: &UiStore,
    row_key: &RowKey,
    source_id: &str,
) -> Option<ImageAttachment> {
    let model = ui.model.borrow();
    let transcript: &[TranscriptItem] = match &row_key.origin {
        Origin::Local => model
            .threads
            .iter()
            .find(|t| t.id == row_key.thread)
            .or_else(|| {
                model
                    .viewing_archived_thread
                    .as_ref()
                    .filter(|t| t.id == row_key.thread)
            })
            .map(|t| t.transcript.as_slice())?,
        Origin::Remote { host } => model
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == *host && r.summary.thread_id == row_key.thread)
            .map(|r| r.thread.transcript.as_slice())?,
    };
    let item = transcript.iter().find(|it| it.id() == row_key.item)?;
    let TranscriptItem::UserMessage { images, .. } = item else {
        return None;
    };
    images
        .iter()
        .find(|img| img.sha256 == source_id || img.id == source_id || img.rel_path == source_id)
        .cloned()
}

/// Opens the lightbox overlay, synchronizing `store.overlays.lightbox_open = true` and bumping
/// `signals.overlay_rev`.
pub fn open_lightbox(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    req: LightboxOpenRequest,
    restore_focus: Option<Rc<dyn Fn()>>,
) {
    let content = match req.kind {
        LightboxTargetKind::Image => LightboxContent::Image(resolve_image_lightbox_state(ui, &req)),
        LightboxTargetKind::Table => {
            if let Some(pending_table) = ctrl.pending_table_lightbox.borrow_mut().take() {
                let title = req.title.clone().unwrap_or_else(|| {
                    format!("表格全屏视图 · {}", pending_table.dimensions_label())
                });
                LightboxContent::Table(TableLightboxState {
                    row_key: req.row_key,
                    table: pending_table,
                    title,
                    copied: false,
                    scroll_x: 0.0,
                    scroll_y: 0.0,
                })
            } else {
                let fallback = ParsedTableBlock {
                    markdown: SharedString::from(req.source_id.clone()),
                    plain_text: SharedString::from(req.source_id.clone()),
                    headers: Vec::new(),
                    rows: Vec::new(),
                    col_count: 0,
                    body_row_count: 0,
                    inline_preferred_width_px: 480.0,
                    fullscreen_preferred_width_px: 640.0,
                    span: None,
                    block_index: None,
                };
                LightboxContent::Table(TableLightboxState {
                    row_key: req.row_key,
                    table: fallback,
                    title: req.title.unwrap_or_else(|| "表格全屏视图".to_owned()),
                    copied: false,
                    scroll_x: 0.0,
                    scroll_y: 0.0,
                })
            }
        }
    };

    *ctrl.lightbox.borrow_mut() = Some(content);
    if let Some(rf) = restore_focus {
        *ctrl.lightbox_restore_focus.borrow_mut() = Some(rf);
    }
    ctrl.bump_lightbox();

    ui.overlays.borrow_mut().lightbox_open = true;
    let mut dirty = DirtyFlags::default();
    dirty.overlay = true;
    ui.commit_dirty(&dirty);
}

/// Closes the lightbox overlay, synchronously resets `store.overlays.lightbox_open = false`,
/// bumps `signals.overlay_rev`, and invokes `restore_focus` once if present.
pub fn close_lightbox(ui: &UiStore, ctrl: &MessageExtrasController) -> bool {
    let had_content = ctrl.lightbox.borrow_mut().take().is_some();
    let restore = ctrl.lightbox_restore_focus.borrow_mut().take();
    let was_flag = {
        let mut overlays = ui.overlays.borrow_mut();
        let prev = overlays.lightbox_open;
        overlays.lightbox_open = false;
        prev
    };
    if had_content || was_flag {
        ctrl.bump_lightbox();
        let mut dirty = DirtyFlags::default();
        dirty.overlay = true;
        ui.commit_dirty(&dirty);
        if let Some(cb) = restore {
            cb();
        }
        true
    } else {
        false
    }
}

/// Renders the full-window image or table lightbox overlay when active.
pub fn render_lightbox_overlay(
    cx: &FeatureCtx,
    ctrl: &Rc<MessageExtrasController>,
) -> Option<AnyElement> {
    let _ = ctrl.lightbox_rev.get();
    let snapshot = ctrl.lightbox.borrow().clone()?;
    match snapshot {
        LightboxContent::Image(state) => Some(render_image_lightbox(cx, ctrl, state)),
        LightboxContent::Table(state) => Some(render_table_lightbox(cx, ctrl, state)),
    }
}

fn render_image_lightbox(
    cx: &FeatureCtx,
    ctrl: &Rc<MessageExtrasController>,
    state: ImageLightboxState,
) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(extras_ui_font_px(&theme));
    let vw = cx.store.signals.viewport_width.get().max(360.0);
    let vh = cx.store.signals.viewport_height.get().max(260.0);
    let canvas_w = (vw - 64.0).max(280.0);
    let canvas_h = (vh - 120.0).max(200.0);
    let hover_bg = theme.hover;

    let ctrl_key = Rc::clone(ctrl);
    let ui_key = Rc::clone(&cx.store);
    let ctrl_wheel = Rc::clone(ctrl);
    let ctrl_backdrop = Rc::clone(ctrl);
    let ui_backdrop = Rc::clone(&cx.store);
    let ctrl_close = Rc::clone(ctrl);
    let ui_close = Rc::clone(&cx.store);
    let ctrl_zoom_out = Rc::clone(ctrl);
    let ctrl_zoom_in = Rc::clone(ctrl);
    let ctrl_reset = Rc::clone(ctrl);

    let zoom_label = state.zoom_label();
    let can_zoom_out = state.zoom_level > 0;
    let can_zoom_in = state.zoom_level < 3;
    let scale_factor = if try_os().is_some() {
        pixel_ratio().max(0.5)
    } else {
        1.0
    };
    let scale_val = state.effective_scale(scale_factor);
    let (display_w, display_h) = match (state.natural_size, scale_val) {
        (Some((nw, nh)), Some(s)) => ((nw as f32 * s).max(64.0), (nh as f32 * s).max(64.0)),
        (Some((nw, nh)), None) => {
            let ratio = (canvas_w / (nw.max(1) as f32))
                .min(canvas_h / (nh.max(1) as f32))
                .min(1.0);
            ((nw as f32 * ratio).max(64.0), (nh as f32 * ratio).max(64.0))
        }
        (None, Some(s)) => (canvas_w * s, canvas_h * s),
        (None, None) => (canvas_w, canvas_h),
    };
    let (pan_x, pan_y) = clamp_image_pan(
        state.pan_x,
        state.pan_y,
        display_w,
        display_h,
        canvas_w,
        canvas_h,
    );

    let ctrl_move = Rc::clone(ctrl);
    let ctrl_up = Rc::clone(ctrl);
    let ctrl_down = Rc::clone(ctrl);

    let stage_child = if let Some(err) = state.error.as_deref() {
        view()
            .test_id("image-lightbox-error")
            .px(px(20.))
            .py(px(14.))
            .rounded(theme.r_shell)
            .bg(theme.panel)
            .border_1()
            .border_color(theme.signal_error)
            .child(
                text(SharedString::from(err.to_owned()))
                    .text_size(ui_font)
                    .text_color(theme.signal_error_ink),
            )
            .into_element()
    } else if let Some(uri) = state.resolved_uri.as_deref() {
        let src = ImageSrc::from(SharedString::from(uri.to_owned()));
        let ctrl_loaded = Rc::clone(ctrl);
        let ctrl_err = Rc::clone(ctrl);
        let expected_id = state.source_id.clone();
        let expected_id_err = state.source_id.clone();
        image(src)
            .test_id("image-lightbox-img")
            .w(px(display_w))
            .h(px(display_h))
            .object_fit(ResizeMode::Contain)
            .translate_x(px(pan_x))
            .translate_y(px(pan_y))
            .on_load(move |sz: &Size<DevicePixels>| {
                let mut guard = ctrl_loaded.lightbox.borrow_mut();
                if let Some(LightboxContent::Image(img)) = guard.as_mut()
                    && img.source_id == expected_id
                    && sz.width.0 > 0
                    && sz.height.0 > 0
                {
                    img.natural_size = Some((sz.width.0 as u32, sz.height.0 as u32));
                    drop(guard);
                    ctrl_loaded.bump_lightbox();
                }
            })
            .on_error(move |msg: &str| {
                let mut guard = ctrl_err.lightbox.borrow_mut();
                if let Some(LightboxContent::Image(img)) = guard.as_mut()
                    && img.source_id == expected_id_err
                {
                    img.error = Some(format!("图片加载失败：{msg}"));
                    drop(guard);
                    ctrl_err.bump_lightbox();
                }
            })
            .into_element()
    } else {
        view().w(px(0.)).h(px(0.)).into_element()
    };

    let modal_ref = if try_os().is_some() {
        let r = element_ref();
        r.focus();
        Some(r)
    } else {
        None
    };

    let mut root = view()
        .test_id("image-fullscreen-lightbox")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .bg(Hsla::from(rgba(0x07080be8)))
        .focusable(true)
        .flex()
        .flex_col()
        // Non-scrolling full-window wheel consumer (`WO-200 §5.2`): absorbs all wheel input
        // (normal, Shift+Wheel, pure horizontal dx) so background transcript never moves.
        .on_wheel(move |ev: &WheelEvent| {
            let mut guard = ctrl_wheel.lightbox.borrow_mut();
            if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                let next = image_wheel(img.zoom_level, ev);
                if img.set_zoom_level(next) {
                    drop(guard);
                    ctrl_wheel.bump_lightbox();
                }
            }
        })
        .on_key_down(move |ev: &KeyEvent| match ev.key.as_ref() {
            "Escape" | "escape" => {
                let _ = close_lightbox(&ui_key, &ctrl_key);
            }
            "0" => {
                let mut guard = ctrl_key.lightbox.borrow_mut();
                if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                    img.reset_view();
                    drop(guard);
                    ctrl_key.bump_lightbox();
                }
            }
            "+" | "=" => {
                let mut guard = ctrl_key.lightbox.borrow_mut();
                if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                    let next = img.zoom_level.saturating_add(1).min(3);
                    if img.set_zoom_level(next) {
                        drop(guard);
                        ctrl_key.bump_lightbox();
                    }
                }
            }
            "-" | "_" => {
                let mut guard = ctrl_key.lightbox.borrow_mut();
                if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                    let next = img.zoom_level.saturating_sub(1);
                    if img.set_zoom_level(next) {
                        drop(guard);
                        ctrl_key.bump_lightbox();
                    }
                }
            }
            _ => {}
        })
        // Header toolbar
        .child(
            view()
                .test_id("image-lightbox-toolbar")
                .w_full()
                .flex_shrink_0()
                .px(px(20.))
                .py(px(12.))
                .bg(theme.raised)
                .border_b_1()
                .border_color(theme.line_strong)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            text(SharedString::from(state.title.clone()))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .when_some(state.natural_size, |r, (w, h)| {
                            r.child(
                                text(SharedString::from(format!("{w} × {h}")))
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint),
                            )
                        }),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            view()
                                .test_id("btn-image-lightbox-zoom-out")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line)
                                .when(can_zoom_out, |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_press(
                                        move || {
                                            let mut guard = ctrl_zoom_out.lightbox.borrow_mut();
                                            if let Some(LightboxContent::Image(img)) =
                                                guard.as_mut()
                                            {
                                                let next = img.zoom_level.saturating_sub(1);
                                                if img.set_zoom_level(next) {
                                                    drop(guard);
                                                    ctrl_zoom_out.bump_lightbox();
                                                }
                                            }
                                        },
                                    )
                                })
                                .child(text("缩小 -").text_size(ui_font).text_color(
                                    if can_zoom_out {
                                        theme.text
                                    } else {
                                        theme.text_ghost
                                    },
                                )),
                        )
                        .child(
                            view()
                                .test_id("btn-image-lightbox-reset")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    let mut guard = ctrl_reset.lightbox.borrow_mut();
                                    if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                                        img.reset_view();
                                        drop(guard);
                                        ctrl_reset.bump_lightbox();
                                    }
                                })
                                .child(
                                    text(SharedString::from(format!("{zoom_label} (0)")))
                                        .text_size(ui_font)
                                        .text_color(theme.text),
                                ),
                        )
                        .child(
                            view()
                                .test_id("btn-image-lightbox-zoom-in")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line)
                                .when(can_zoom_in, |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_press(
                                        move || {
                                            let mut guard = ctrl_zoom_in.lightbox.borrow_mut();
                                            if let Some(LightboxContent::Image(img)) =
                                                guard.as_mut()
                                            {
                                                let next = img.zoom_level.saturating_add(1).min(3);
                                                if img.set_zoom_level(next) {
                                                    drop(guard);
                                                    ctrl_zoom_in.bump_lightbox();
                                                }
                                            }
                                        },
                                    )
                                })
                                .child(text("放大 +").text_size(ui_font).text_color(
                                    if can_zoom_in {
                                        theme.text
                                    } else {
                                        theme.text_ghost
                                    },
                                )),
                        )
                        .child(
                            view()
                                .test_id("btn-image-lightbox-close")
                                .px(px(12.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    let _ = close_lightbox(&ui_close, &ctrl_close);
                                })
                                .child(
                                    text("关闭 · Esc").text_size(ui_font).text_color(theme.text),
                                ),
                        ),
                ),
        )
        // Main stage with backdrop dismiss + drag panning when zoomed
        .child(
            view()
                .test_id("image-lightbox-stage")
                .relative()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    view()
                        .test_id("image-lightbox-backdrop")
                        .absolute()
                        .top(px(0.))
                        .bottom(px(0.))
                        .left(px(0.))
                        .right(px(0.))
                        .on_press(move || {
                            let _ = close_lightbox(&ui_backdrop, &ctrl_backdrop);
                        }),
                )
                .child(
                    view()
                        .test_id("image-lightbox-pan-host")
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_press(move |_ev: &PressEvent| {
                            let mut guard = ctrl_down.lightbox.borrow_mut();
                            if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                                img.dragging = false;
                            }
                        })
                        .on_mouse_move(move |ev: &MouseEvent| {
                            if ev.pressed_button == Some(MouseButton::Left) {
                                let mut guard = ctrl_move.lightbox.borrow_mut();
                                if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                                    if img.zoom_level == 0 {
                                        return;
                                    }
                                    if !img.dragging {
                                        img.dragging = true;
                                        img.drag_origin = ev.page_position;
                                        img.drag_start_pan = (img.pan_x, img.pan_y);
                                        return;
                                    }
                                    let dx = ev.page_position.x.0 - img.drag_origin.x.0;
                                    let dy = ev.page_position.y.0 - img.drag_origin.y.0;
                                    let (nx, ny) = clamp_image_pan(
                                        img.drag_start_pan.0 + dx,
                                        img.drag_start_pan.1 + dy,
                                        display_w,
                                        display_h,
                                        canvas_w,
                                        canvas_h,
                                    );
                                    if (nx - img.pan_x).abs() > 0.25
                                        || (ny - img.pan_y).abs() > 0.25
                                    {
                                        img.pan_x = nx;
                                        img.pan_y = ny;
                                        drop(guard);
                                        ctrl_move.bump_lightbox();
                                    }
                                }
                            }
                        })
                        .on_mouse_up(move |_ev: &MouseEvent| {
                            let mut guard = ctrl_up.lightbox.borrow_mut();
                            if let Some(LightboxContent::Image(img)) = guard.as_mut() {
                                img.dragging = false;
                            }
                        })
                        .child(stage_child),
                ),
        );

    if let Some(r) = modal_ref {
        root = root.element_ref(&r);
    }
    root.into_element()
}

fn render_table_lightbox(
    cx: &FeatureCtx,
    ctrl: &Rc<MessageExtrasController>,
    state: TableLightboxState,
) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(extras_ui_font_px(&theme));
    let prose_font = px(extras_prose_font_px(&theme));
    let vw = cx.store.signals.viewport_width.get().max(360.0);
    let vh = cx.store.signals.viewport_height.get().max(260.0);
    let panel_w = (vw - 64.0).clamp(320.0, 1720.0);
    let panel_h = (vh - 64.0).clamp(220.0, 1080.0);
    let hover_bg = theme.hover;

    let v_scroll_ref = try_os().map(|_| element_ref());
    let h_scroll_ref = try_os().map(|_| element_ref());
    let max_x_cell = Rc::new(RefCell::new(0.0_f32));
    let max_y_cell = Rc::new(RefCell::new(0.0_f32));

    let ctrl_key = Rc::clone(ctrl);
    let ui_key = Rc::clone(&cx.store);
    let max_x_key = Rc::clone(&max_x_cell);
    let max_y_key = Rc::clone(&max_y_cell);

    let ctrl_backdrop = Rc::clone(ctrl);
    let ui_backdrop = Rc::clone(&cx.store);
    let ctrl_close = Rc::clone(ctrl);
    let ui_close = Rc::clone(&cx.store);
    let ctrl_copy = Rc::clone(ctrl);
    let md_copy = state.table.markdown.to_string();

    let ctrl_wheel = Rc::clone(ctrl);
    let max_x_wheel = Rc::clone(&max_x_cell);
    let h_ref_wheel = h_scroll_ref;

    let ctrl_hscroll = Rc::clone(ctrl);
    let max_x_hscroll = Rc::clone(&max_x_cell);
    let ctrl_vscroll = Rc::clone(ctrl);
    let max_y_vscroll = Rc::clone(&max_y_cell);

    let mut h_scroll = scroll()
        .test_id("table-lightbox-h-scroll")
        .horizontal()
        .scrollbar(table_scrollbar_theme())
        .w_full()
        .on_scroll(move |ev: &ScrollEvent| {
            let max_x = (ev.content_size.width.0 - ev.size.width.0).max(0.0);
            *max_x_hscroll.borrow_mut() = max_x;
            if let Some(LightboxContent::Table(t)) = ctrl_hscroll.lightbox.borrow_mut().as_mut() {
                t.scroll_x = ev.offset.x.0.clamp(0.0, max_x);
            }
        })
        .child(
            view()
                .min_w(px(panel_w))
                .w(px(
                    (state.table.fullscreen_preferred_width_px + 32.0).max(panel_w)
                ))
                .p(px(16.))
                .text_size(prose_font)
                .text_color(theme.text)
                .child(
                    text_view()
                        .markdown(state.table.markdown.clone())
                        .options(MarkdownOptions {
                            preserve_line_breaks: false,
                            streaming: false,
                            ..MarkdownOptions::default()
                        })
                        .selectable(true),
                ),
        );
    if let Some(hr) = h_scroll_ref {
        h_scroll = h_scroll.element_ref(&hr);
    }

    let mut v_scroll = scroll()
        .test_id("table-lightbox-v-scroll")
        .scrollbar(table_scrollbar_theme())
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .on_scroll(move |ev: &ScrollEvent| {
            let max_y = (ev.content_size.height.0 - ev.size.height.0).max(0.0);
            *max_y_vscroll.borrow_mut() = max_y;
            if let Some(LightboxContent::Table(t)) = ctrl_vscroll.lightbox.borrow_mut().as_mut() {
                t.scroll_y = ev.offset.y.0.clamp(0.0, max_y);
            }
        })
        .on_wheel(move |ev: &WheelEvent| {
            let max_x = *max_x_wheel.borrow();
            let cur_x = match ctrl_wheel.lightbox.borrow().as_ref() {
                Some(LightboxContent::Table(t)) => t.scroll_x,
                _ => 0.0,
            };
            if let Some(next_x) = table_lightbox_shift_wheel_target(ev, cur_x, max_x) {
                if let Some(LightboxContent::Table(t)) = ctrl_wheel.lightbox.borrow_mut().as_mut() {
                    t.scroll_x = next_x;
                }
                if let Some(hr) = h_ref_wheel
                    && try_os().is_some()
                {
                    hr.scroll_to(point(px(next_x), px(0.0)), false);
                }
            }
        })
        .child(h_scroll);
    if let Some(vr) = v_scroll_ref {
        v_scroll = v_scroll.element_ref(&vr);
    }

    let modal_ref = if try_os().is_some() {
        let r = element_ref();
        r.focus();
        Some(r)
    } else {
        None
    };

    let mut root = view()
        .test_id("table-fullscreen-lightbox")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .focusable(true)
        .flex()
        .items_center()
        .justify_center()
        .on_key_down(move |ev: &KeyEvent| match ev.key.as_ref() {
            "Escape" | "escape" => {
                let _ = close_lightbox(&ui_key, &ctrl_key);
            }
            "ArrowUp" | "up" => {
                step_table_scroll(
                    &ctrl_key,
                    v_scroll_ref,
                    h_scroll_ref,
                    0.0,
                    -TABLE_KEY_STEP_Y_DIP,
                    *max_x_key.borrow(),
                    *max_y_key.borrow(),
                );
            }
            "ArrowDown" | "down" => {
                step_table_scroll(
                    &ctrl_key,
                    v_scroll_ref,
                    h_scroll_ref,
                    0.0,
                    TABLE_KEY_STEP_Y_DIP,
                    *max_x_key.borrow(),
                    *max_y_key.borrow(),
                );
            }
            "ArrowLeft" | "left" => {
                step_table_scroll(
                    &ctrl_key,
                    v_scroll_ref,
                    h_scroll_ref,
                    -TABLE_KEY_STEP_X_DIP,
                    0.0,
                    *max_x_key.borrow(),
                    *max_y_key.borrow(),
                );
            }
            "ArrowRight" | "right" => {
                step_table_scroll(
                    &ctrl_key,
                    v_scroll_ref,
                    h_scroll_ref,
                    TABLE_KEY_STEP_X_DIP,
                    0.0,
                    *max_x_key.borrow(),
                    *max_y_key.borrow(),
                );
            }
            "PageUp" | "pageup" => {
                step_table_scroll(
                    &ctrl_key,
                    v_scroll_ref,
                    h_scroll_ref,
                    0.0,
                    -TABLE_KEY_PAGE_Y_DIP,
                    *max_x_key.borrow(),
                    *max_y_key.borrow(),
                );
            }
            "PageDown" | "pagedown" => {
                step_table_scroll(
                    &ctrl_key,
                    v_scroll_ref,
                    h_scroll_ref,
                    0.0,
                    TABLE_KEY_PAGE_Y_DIP,
                    *max_x_key.borrow(),
                    *max_y_key.borrow(),
                );
            }
            _ => {}
        })
        // Sibling backdrop absorbs clicks/wheel outside the modal panel
        .child(
            view()
                .test_id("table-fullscreen-backdrop")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bg(Hsla::from(rgba(0x07080be8)))
                .on_wheel(|_: &WheelEvent| {})
                .on_press(move || {
                    let _ = close_lightbox(&ui_backdrop, &ctrl_backdrop);
                }),
        )
        .child(
            view()
                .test_id("table-fullscreen-panel")
                .relative()
                .w(px(panel_w))
                .h(px(panel_h))
                .rounded(theme.r_shell)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line_strong)
                .shadow(theme.sh_overlay.clone())
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(
                    view()
                        .w_full()
                        .flex_shrink_0()
                        .px(px(16.))
                        .py(px(10.))
                        .bg(theme.raised)
                        .border_b_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    text(SharedString::from(state.title.clone()))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text),
                                )
                                .child(
                                    text("上下 / 左右滚动（Shift+滚轮横向）· 支持框选复制")
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint),
                                ),
                        )
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    view()
                                        .test_id("btn-table-lightbox-copy")
                                        .px(px(12.))
                                        .py(px(5.))
                                        .rounded(theme.r_control)
                                        .bg(if state.copied {
                                            theme.signal_success.opacity(0.14)
                                        } else {
                                            theme.panel
                                        })
                                        .border_1()
                                        .border_color(if state.copied {
                                            theme.signal_success.opacity(0.45)
                                        } else {
                                            theme.line
                                        })
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_press(move || {
                                            if !md_copy.is_empty() && try_os().is_some() {
                                                let _ = set_clipboard_text(md_copy.clone());
                                            }
                                            if let Some(LightboxContent::Table(t)) =
                                                ctrl_copy.lightbox.borrow_mut().as_mut()
                                            {
                                                t.copied = true;
                                            }
                                            ctrl_copy.bump_lightbox();
                                        })
                                        .child(
                                            text(if state.copied {
                                                "已复制"
                                            } else {
                                                "复制 Markdown"
                                            })
                                            .text_size(ui_font)
                                            .text_color(if state.copied {
                                                theme.good_ink
                                            } else {
                                                theme.text_muted
                                            }),
                                        ),
                                )
                                .child(
                                    view()
                                        .test_id("btn-table-lightbox-close")
                                        .px(px(12.))
                                        .py(px(5.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_press(move || {
                                            let _ = close_lightbox(&ui_close, &ctrl_close);
                                        })
                                        .child(
                                            text("关闭 · Esc")
                                                .text_size(ui_font)
                                                .text_color(theme.text),
                                        ),
                                ),
                        ),
                )
                .child(v_scroll),
        );

    if let Some(r) = modal_ref {
        root = root.element_ref(&r);
    }
    root.into_element()
}

fn step_table_scroll(
    ctrl: &MessageExtrasController,
    v_ref: Option<ElementRef>,
    h_ref: Option<ElementRef>,
    dx: f32,
    dy: f32,
    max_x: f32,
    max_y: f32,
) {
    let mut guard = ctrl.lightbox.borrow_mut();
    let Some(LightboxContent::Table(t)) = guard.as_mut() else {
        return;
    };
    if dx.abs() > 0.01 {
        let next_x = (t.scroll_x + dx).clamp(0.0, max_x.max(0.0));
        t.scroll_x = next_x;
        if let Some(hr) = h_ref
            && try_os().is_some()
        {
            hr.scroll_to(point(px(next_x), px(0.0)), true);
        }
    }
    if dy.abs() > 0.01 {
        let next_y = (t.scroll_y + dy).clamp(0.0, max_y.max(0.0));
        t.scroll_y = next_y;
        if let Some(vr) = v_ref
            && try_os().is_some()
        {
            vr.scroll_to(point(px(0.0), px(next_y)), true);
        }
    }
}
