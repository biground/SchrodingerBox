//! Non-blocking single-slot Toast state machine, inline checkmark feedback, and NSH toast pill.

use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::theme::SignalPriority;

use super::tokens::NshTheme;

/// Duration for inline checkmark confirmation on copy/save buttons (`V4-08`: 1.5s auto-restore).
pub const INLINE_CHECK_DURATION: Duration = Duration::from_millis(1500);
/// Default non-blocking Toast lifetime (`V4-08`).
pub const TOAST_DEFAULT_DURATION: Duration = Duration::from_millis(2600);
/// Default action Toast lifetime (e.g. undo close tab).
pub const TOAST_ACTION_DURATION: Duration = Duration::from_secs(5);
/// Default top offset (px) for floating Toast pills in windows without a session tab strip (`WO-110`).
pub const TOAST_TOP_OFFSET_DEFAULT_PX: f32 = 56.0;
/// Top offset (px) for floating Toast pills below the main shell topbar and session tab strip (`WO-110`).
pub const TOAST_TOP_OFFSET_BELOW_TABS_PX: f32 = 92.0;
/// Minimum hit size (height/width) for destructive or high-risk actions (`V4-08`: >= 28 DIP).
pub const MIN_DANGEROUS_HIT_SIZE: f32 = 28.0;

/// Semantic tone for lightweight non-blocking Toast notifications (`V4-08`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastTone {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastTone {
    /// Icon glyph label used when rendering compact NSH toast pills without external icon packs.
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Info => "i",
            Self::Success => "✓",
            Self::Warning => "!",
            Self::Error => "×",
        }
    }

    pub const fn priority(self) -> SignalPriority {
        match self {
            Self::Info => SignalPriority::Idle,
            Self::Success => SignalPriority::Success,
            Self::Warning => SignalPriority::Pending,
            Self::Error => SignalPriority::Error,
        }
    }
}

/// Optional inline action button attached to a [`ToastItem`] (e.g. "撤销" after closing a tab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastAction {
    pub label: String,
    pub key: Option<String>,
}

impl ToastAction {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            key: None,
        }
    }

    pub fn with_key(label: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            key: Some(key.into()),
        }
    }
}

/// Single active non-blocking Toast message (`V4-08`: at most 1 visible at a time).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastItem {
    pub id: u64,
    pub tone: ToastTone,
    pub message: String,
    pub action: Option<ToastAction>,
    pub dedup_key: Option<String>,
    pub created_at: Instant,
    pub duration: Duration,
}

impl ToastItem {
    /// Convenience accessor matching GPUI's `action_label` field.
    pub fn action_label(&self) -> Option<&str> {
        self.action.as_ref().map(|a| a.label.as_str())
    }

    /// Returns `true` when this toast has outlived its bounded display duration at `now`.
    pub fn is_expired_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created_at) >= self.duration
    }
}

/// Pure, deterministic state machine governing at most 1 active Toast (`V4-08`) with
/// `active_key` / `active_seq` deduplication to prevent spam and automatic expiration cleanup.
#[derive(Debug, Clone, Default)]
pub struct ToastController {
    next_id: u64,
    active_key: Option<String>,
    active_seq: u64,
    current: Option<ToastItem>,
}

impl ToastController {
    pub fn show(&mut self, tone: ToastTone, message: impl Into<String>) -> u64 {
        self.show_with_duration(tone, message, TOAST_DEFAULT_DURATION)
    }

    pub fn show_with_action(
        &mut self,
        tone: ToastTone,
        message: impl Into<String>,
        action_label: impl Into<String>,
    ) -> u64 {
        self.show_action_at(
            tone,
            message,
            ToastAction::new(action_label),
            None,
            TOAST_ACTION_DURATION,
            Instant::now(),
        )
    }

    pub fn show_with_duration(
        &mut self,
        tone: ToastTone,
        message: impl Into<String>,
        duration: Duration,
    ) -> u64 {
        self.show_inner(tone, message.into(), None, None, duration, Instant::now())
    }

    /// Shows or refreshes a keyed toast without stacking duplicates: if the active toast already
    /// carries `dedup_key` and matches `(tone, message)`, its timestamp is refreshed in place while
    /// preserving `active_seq` to avoid toast flicker/spam.
    pub fn show_deduped(
        &mut self,
        dedup_key: impl Into<String>,
        tone: ToastTone,
        message: impl Into<String>,
        duration: Duration,
        now: Instant,
    ) -> u64 {
        let key = dedup_key.into();
        let message = message.into();
        if self.active_key.as_deref() == Some(key.as_str())
            && let Some(item) = self.current.as_mut()
            && item.tone == tone
            && item.message == message
        {
            item.created_at = now;
            item.duration = duration;
            return self.active_seq;
        }
        self.show_inner(tone, message, None, Some(key), duration, now)
    }

    pub fn show_action_at(
        &mut self,
        tone: ToastTone,
        message: impl Into<String>,
        action: ToastAction,
        dedup_key: Option<String>,
        duration: Duration,
        now: Instant,
    ) -> u64 {
        self.show_inner(tone, message.into(), Some(action), dedup_key, duration, now)
    }

    fn show_inner(
        &mut self,
        tone: ToastTone,
        message: String,
        action: Option<ToastAction>,
        dedup_key: Option<String>,
        duration: Duration,
        now: Instant,
    ) -> u64 {
        self.next_id = self.next_id.saturating_add(1);
        let id = self.next_id;
        self.active_seq = id;
        self.active_key = dedup_key.clone();
        self.current = Some(ToastItem {
            id,
            tone,
            message,
            action,
            dedup_key,
            created_at: now,
            duration,
        });
        id
    }

    pub fn current(&self) -> Option<&ToastItem> {
        self.current.as_ref()
    }

    pub fn active_key(&self) -> Option<&str> {
        self.active_key.as_deref()
    }

    pub fn active_seq(&self) -> u64 {
        self.active_seq
    }

    pub fn is_visible(&self) -> bool {
        self.current.is_some()
    }

    /// Clears the active toast if its display duration has elapsed at `now`.
    pub fn prune_expired(&mut self, now: Instant) -> bool {
        if self
            .current
            .as_ref()
            .is_some_and(|item| item.is_expired_at(now))
        {
            self.current = None;
            self.active_key = None;
            true
        } else {
            false
        }
    }

    pub fn dismiss(&mut self) -> bool {
        self.active_key = None;
        self.current.take().is_some()
    }

    pub fn dismiss_if_id(&mut self, id: u64) -> bool {
        if self.current.as_ref().is_some_and(|item| item.id == id) {
            self.current = None;
            self.active_key = None;
            true
        } else {
            false
        }
    }
}

/// Pure state machine for 1.5s inline checkmark feedback on copy/save triggers (`V4-08`).
#[derive(Debug, Clone, Default)]
pub struct InlineCheckState {
    next_seq: u64,
    active_key: Option<String>,
    active_seq: u64,
}

impl InlineCheckState {
    pub fn trigger(&mut self, key: impl Into<String>) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.active_seq = self.next_seq;
        self.active_key = Some(key.into());
        self.active_seq
    }

    pub fn active_key(&self) -> Option<&str> {
        self.active_key.as_deref()
    }

    pub fn active_seq(&self) -> u64 {
        self.active_seq
    }

    pub fn is_active(&self, key: &str) -> bool {
        self.active_key.as_deref() == Some(key)
    }

    pub fn clear_if_seq(&mut self, seq: u64) -> bool {
        if self.active_key.is_some() && self.active_seq == seq {
            self.active_key = None;
            true
        } else {
            false
        }
    }
}

/// Renders the single floating non-blocking Toast pill anchored cleanly at top-center (`V4-08`).
pub fn render_toast_overlay<F>(
    theme: &NshTheme,
    item: &ToastItem,
    id_prefix: &'static str,
    on_dismiss: F,
) -> impl IntoElement
where
    F: Fn() + 'static,
{
    render_toast_overlay_with_action(theme, item, id_prefix, on_dismiss, None::<fn()>)
}

pub fn render_toast_overlay_with_action<F, A>(
    theme: &NshTheme,
    item: &ToastItem,
    id_prefix: &'static str,
    on_dismiss: F,
    on_action: Option<A>,
) -> impl IntoElement
where
    F: Fn() + 'static,
    A: Fn() + 'static,
{
    render_toast_overlay_with_action_at_top(
        theme,
        item,
        id_prefix,
        on_dismiss,
        on_action,
        TOAST_TOP_OFFSET_DEFAULT_PX,
    )
}

/// Renders the floating Toast pill with an explicit top offset in logical pixels (`WO-110`).
pub fn render_toast_overlay_with_action_at_top<F, A>(
    theme: &NshTheme,
    item: &ToastItem,
    id_prefix: &'static str,
    on_dismiss: F,
    on_action: Option<A>,
    top_offset_px: f32,
) -> impl IntoElement
where
    F: Fn() + 'static,
    A: Fn() + 'static,
{
    let sig = theme.signal(item.tone.priority());
    let icon_color = if item.tone == ToastTone::Info {
        theme.text_muted
    } else {
        sig.ink
    };
    let border_color = if item.tone == ToastTone::Info {
        theme.line_strong
    } else {
        sig.border
    };
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let accent_soft = theme.accent_soft;
    let accent_ink = theme.accent_ink;
    let brand_border = theme.brand.opacity(0.35);
    let r_chip = theme.r_chip;
    let caption_size = theme.typo.caption_size;
    let action_id = format!("{id_prefix}-toast-action");

    view()
        .test_id(&format!("{id_prefix}-toast-host"))
        .absolute()
        .top(px(top_offset_px))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .justify_center()
        .px(px(16.))
        .child(
            view()
                .test_id(&format!("{id_prefix}-toast-pill"))
                .max_w(px(460.))
                .min_h(px(32.))
                .px(px(12.))
                .py(px(6.))
                .rounded(theme.r_control)
                .bg(theme.floating)
                .border_1()
                .border_color(border_color)
                .shadow(theme.sh_floating.clone())
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(press_bg))
                .on_press(move || on_dismiss())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    text(item.tone.glyph())
                        .text_size(px(theme.typo.ui_sm_size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(icon_color)
                        .flex_shrink_0(),
                )
                .child(
                    text(SharedString::from(item.message.clone()))
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(theme.typo.ui_sm_size))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text),
                )
                .when_some(
                    item.action_label().map(str::to_owned).zip(on_action),
                    move |row, (label, handler)| {
                        row.child(
                            view()
                                .test_id(&action_id)
                                .h(px(24.))
                                .px(px(8.))
                                .rounded(r_chip)
                                .bg(accent_soft)
                                .border_1()
                                .border_color(brand_border)
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || handler())
                                .child(
                                    text(SharedString::from(label))
                                        .text_size(px(caption_size))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(accent_ink),
                                ),
                        )
                    },
                )
                .child(
                    text("Esc")
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_faint)
                        .flex_shrink_0(),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_controller_handles_single_slot_dedup_action_undo_and_expiry() {
        assert_eq!(INLINE_CHECK_DURATION, Duration::from_millis(1500));
        assert!(MIN_DANGEROUS_HIT_SIZE >= 28.0);

        let t0 = Instant::now();
        let mut toast = ToastController::default();
        assert!(!toast.is_visible());

        // Deduplicated toast refreshes timestamp without bumping active_seq.
        let seq1 = toast.show_deduped(
            "copy-id",
            ToastTone::Info,
            "已复制会话 ID",
            TOAST_DEFAULT_DURATION,
            t0,
        );
        assert_eq!(toast.active_key(), Some("copy-id"));
        assert_eq!(toast.active_seq(), seq1);

        let seq1_repeat = toast.show_deduped(
            "copy-id",
            ToastTone::Info,
            "已复制会话 ID",
            TOAST_DEFAULT_DURATION,
            t0 + Duration::from_millis(500),
        );
        assert_eq!(seq1_repeat, seq1);
        assert!(!toast.prune_expired(t0 + TOAST_DEFAULT_DURATION));
        assert!(toast.prune_expired(t0 + Duration::from_millis(500) + TOAST_DEFAULT_DURATION));
        assert!(!toast.is_visible());
        assert_eq!(toast.active_key(), None);

        // Action toast (e.g. undo closed session tab).
        let seq2 = toast.show_with_action(ToastTone::Info, "已关闭标签页", "撤销");
        assert!(seq2 > seq1);
        assert_eq!(
            toast.current().and_then(ToastItem::action_label),
            Some("撤销")
        );
        assert!(!toast.dismiss_if_id(seq1));
        assert!(toast.dismiss_if_id(seq2));
        assert!(!toast.is_visible());

        // Inline checkmark sequence guard.
        let mut inline = InlineCheckState::default();
        let c1 = inline.trigger("save-codex");
        assert!(inline.is_active("save-codex"));
        let c2 = inline.trigger("save-template");
        assert!(!inline.is_active("save-codex"));
        assert!(inline.is_active("save-template"));
        assert!(!inline.clear_if_seq(c1));
        assert!(inline.clear_if_seq(c2));
        assert!(!inline.is_active("save-template"));
    }
}
