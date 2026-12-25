//! Pinned "Needs You" inbox & "Running" multi-active projections and NSH views (`WO-206`).
//!
//! 1:1 parity with `crates/app/src/sidebar/mod.rs`:
//! - `NEEDS_YOU_PINNED_LIMIT = 3` + expand/collapse toggle;
//! - Truthful `UncertainRemoteHost` indicators (never fabricates "0 待处理" for offline/unsynced peers);
//! - Multi-active "进行中" section aggregating all `Running` / `NeedsAttention` local & remote threads
//!   with `theme::motion::render_doing_glint` (B4 directional scan, strictly honoring `reduce_motion`);
//! - Both sections produce `DraggedThreadRef` drag payloads via `contracts::thread_drag_value`.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use nsh_core::prelude::*;
use workbench_core::delegation::DelegationPhase;
use workbench_core::model::{
    HarnessKind, PeerConnectionStatus, PendingInteractionKind, ThreadReference, ThreadRunState,
    WorkbenchStore, compact_single_line,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, OverlayDismissTarget, UiIntent, thread_drag_value};
use crate::theme::{NshTheme, render_doing_glint, with_neutral_focus};

use super::peer_panel::format_short_host_tag;
use super::state::SidebarState;
use super::tree::{
    SidebarHarnessIcon, local_thread_is_running, render_thread_drag_preview,
    strip_sidebar_markdown_bold,
};

/// Maximum number of pinned pending items shown in the collapsed "需要你" section (`V4-18`).
pub const NEEDS_YOU_PINNED_LIMIT: usize = 3;

/// Source target of a global "需要你" pending item (`V4-18`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedsYouSource {
    Local {
        thread_id: String,
        workspace_id: String,
        harness: HarnessKind,
    },
    Remote {
        host_id: String,
        host_display_name: String,
        shared_workspace_id: String,
        thread_id: String,
        harness: HarnessKind,
    },
}

/// Single pending approval or question surfaced in the pinned "需要你" section (`V4-18`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedsYouEntry {
    pub interaction_id: String,
    pub kind: PendingInteractionKind,
    pub thread_title: String,
    pub summary: String,
    pub updated_at_ms: i64,
    pub source: NeedsYouSource,
}

impl NeedsYouEntry {
    /// Converts this Needs You item into a cross-pane draggable [`ThreadReference`] (`WO-206`).
    pub fn to_thread_reference(&self) -> ThreadReference {
        match &self.source {
            NeedsYouSource::Local {
                thread_id, harness, ..
            } => ThreadReference::local(thread_id.clone(), self.thread_title.clone(), *harness),
            NeedsYouSource::Remote {
                host_id,
                thread_id,
                harness,
                ..
            } => ThreadReference::remote(
                host_id.clone(),
                thread_id.clone(),
                self.thread_title.clone(),
                *harness,
            ),
        }
    }

    /// Builds the typed [`UiIntent::SelectThread`] emitted when clicking this item.
    pub fn select_intent(&self) -> UiIntent {
        match &self.source {
            NeedsYouSource::Local { thread_id, .. } => UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: thread_id.clone(),
                target_seq: None,
            },
            NeedsYouSource::Remote {
                host_id,
                shared_workspace_id,
                thread_id,
                ..
            } => UiIntent::SelectThread {
                host_id: Some(host_id.clone()),
                shared_workspace_id: Some(shared_workspace_id.clone()),
                thread_id: thread_id.clone(),
                target_seq: None,
            },
        }
    }
}

/// Paired remote host whose pending count is currently unknown (unsynced / offline / reconnecting).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncertainRemoteHost {
    pub host_id: String,
    pub display_name: String,
    pub status: PeerConnectionStatus,
    pub truth_label: String,
}

/// Projection for the pinned global "需要你" section (`V4-18`).
///
/// Strictly independent of search query, pagination (`sqlite_search_result_ids`), inbox filter,
/// and workspace/parent collapse state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedsYouProjection {
    pub total_count: usize,
    pub visible_items: Vec<NeedsYouEntry>,
    pub has_overflow: bool,
    pub expanded: bool,
    pub uncertain_remote_hosts: Vec<UncertainRemoteHost>,
}

impl NeedsYouProjection {
    pub fn is_hidden(&self) -> bool {
        self.total_count == 0 && self.uncertain_remote_hosts.is_empty()
    }
}

/// Formats a truthful pending-status label for a paired remote host without ever fabricating
/// `"0 待处理"` when the host has not yet synced, is reconnecting, or is offline (`V4-18`).
pub fn remote_host_pending_truth_label(
    store: &WorkbenchStore,
    peer: &workbench_core::peer::PairedPeerRecord,
) -> Option<String> {
    if peer.revoked {
        return None;
    }
    let status = store.peer_connection_status(peer);
    let host_state = store.remote_host_states.get(&peer.host_id);
    if status != PeerConnectionStatus::Online
        || host_state.is_none()
        || host_state.is_some_and(|s| s.last_error.is_some())
    {
        return Some(match status {
            PeerConnectionStatus::Idle => "未同步 · 待处理未知".to_owned(),
            PeerConnectionStatus::Reconnecting => "重连中 · 待处理未知".to_owned(),
            PeerConnectionStatus::Offline => "离线 · 待处理未知".to_owned(),
            PeerConnectionStatus::Online => "同步异常 · 待处理未知".to_owned(),
            PeerConnectionStatus::Revoked => return None,
        });
    }
    let count = host_state.map_or(0, |s| s.pending_interactions.len());
    if count > 0 {
        Some(format!("{count} 待处理"))
    } else {
        None
    }
}

/// Builds the global "需要你" projection across all local threads and non-revoked remote hosts (`V4-18`).
pub fn build_needs_you_projection(store: &WorkbenchStore, expanded: bool) -> NeedsYouProjection {
    let mut entries: Vec<NeedsYouEntry> = Vec::new();

    for thread in &store.threads {
        for pending in &thread.pending_interactions {
            entries.push(NeedsYouEntry {
                interaction_id: pending.id.clone(),
                kind: pending.kind,
                thread_title: thread.title.clone(),
                summary: pending.summary.clone(),
                updated_at_ms: thread.updated_at_ms,
                source: NeedsYouSource::Local {
                    thread_id: thread.id.clone(),
                    workspace_id: thread.workspace_id.clone(),
                    harness: thread.harness,
                },
            });
        }
    }

    for (host_id, st) in &store.remote_host_states {
        let is_revoked = store
            .paired_peers
            .iter()
            .find(|p| p.host_id == *host_id)
            .is_some_and(|p| p.revoked);
        if is_revoked {
            continue;
        }
        let host_display_name = store.peer_display_name(host_id);
        for item in &st.pending_interactions {
            entries.push(NeedsYouEntry {
                interaction_id: item.interaction_id.clone(),
                kind: item.kind,
                thread_title: item.thread_title.clone(),
                summary: item.summary.clone(),
                updated_at_ms: item.updated_at_ms,
                source: NeedsYouSource::Remote {
                    host_id: item.host_id.clone(),
                    host_display_name: host_display_name.clone(),
                    shared_workspace_id: item.shared_workspace_id.clone(),
                    thread_id: item.thread_id.clone(),
                    harness: item.harness,
                },
            });
        }
    }

    entries.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.interaction_id.cmp(&b.interaction_id))
    });

    let total_count = entries.len();
    let has_overflow = total_count > NEEDS_YOU_PINNED_LIMIT;
    let visible_items = if expanded || !has_overflow {
        entries
    } else {
        entries.into_iter().take(NEEDS_YOU_PINNED_LIMIT).collect()
    };

    let uncertain_remote_hosts = store
        .paired_peers
        .iter()
        .filter(|peer| !peer.revoked)
        .filter_map(|peer| {
            let status = store.peer_connection_status(peer);
            let host_state = store.remote_host_states.get(&peer.host_id);
            let uncertain = status != PeerConnectionStatus::Online
                || host_state.is_none()
                || host_state.is_some_and(|s| s.last_error.is_some());
            if !uncertain {
                return None;
            }
            let truth_label = remote_host_pending_truth_label(store, peer)
                .unwrap_or_else(|| "待处理未知".to_owned());
            Some(UncertainRemoteHost {
                host_id: peer.host_id.clone(),
                display_name: peer.display_name.clone(),
                status,
                truth_label,
            })
        })
        .collect();

    NeedsYouProjection {
        total_count,
        visible_items,
        has_overflow,
        expanded,
        uncertain_remote_hosts,
    }
}

/// Source identity of one active session shown in the "进行中" multi-active section (`WO-206`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunningSessionSource {
    Local {
        thread_id: String,
        workspace_id: String,
    },
    Remote {
        host_id: String,
        host_display_name: String,
        shared_workspace_id: String,
        thread_id: String,
        offline: bool,
    },
}

/// One actively running or attention-requiring local/remote session in the "进行中" section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningSessionEntry {
    pub title: String,
    pub harness: HarnessKind,
    pub model_id: Option<String>,
    pub needs_attention: bool,
    pub action_summary: Option<String>,
    pub updated_at_ms: i64,
    pub source: RunningSessionSource,
}

impl RunningSessionEntry {
    /// Converts this running entry into a cross-pane draggable [`ThreadReference`] (`WO-206`).
    pub fn to_thread_reference(&self) -> ThreadReference {
        match &self.source {
            RunningSessionSource::Local { thread_id, .. } => {
                ThreadReference::local(thread_id.clone(), self.title.clone(), self.harness)
            }
            RunningSessionSource::Remote {
                host_id, thread_id, ..
            } => ThreadReference::remote(
                host_id.clone(),
                thread_id.clone(),
                self.title.clone(),
                self.harness,
            ),
        }
    }

    /// Builds the typed [`UiIntent::SelectThread`] emitted when clicking this entry.
    pub fn select_intent(&self) -> UiIntent {
        match &self.source {
            RunningSessionSource::Local { thread_id, .. } => UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: thread_id.clone(),
                target_seq: None,
            },
            RunningSessionSource::Remote {
                host_id,
                shared_workspace_id,
                thread_id,
                ..
            } => UiIntent::SelectThread {
                host_id: Some(host_id.clone()),
                shared_workspace_id: Some(shared_workspace_id.clone()),
                thread_id: thread_id.clone(),
                target_seq: None,
            },
        }
    }

    pub fn is_offline(&self) -> bool {
        matches!(
            self.source,
            RunningSessionSource::Remote { offline: true, .. }
        )
    }
}

/// Builds the "进行中" multi-active session projection covering ALL local and remote threads
/// currently in `Running` or `NeedsAttention` (or active delegation phase / pending interaction).
pub fn build_running_sessions_projection(store: &WorkbenchStore) -> Vec<RunningSessionEntry> {
    let mut entries = Vec::new();
    let mut seen_remote: BTreeSet<(String, String)> = BTreeSet::new();

    for thread in &store.threads {
        let needs_attention =
            thread.has_pending_interactions() || thread.state == ThreadRunState::NeedsAttention;
        let running = local_thread_is_running(thread, store);
        if !running && !needs_attention {
            continue;
        }
        let action_summary = match &thread.state {
            ThreadRunState::Running { action_summary } if !action_summary.trim().is_empty() => {
                Some(compact_single_line(action_summary, 48))
            }
            _ => thread
                .first_pending_interaction()
                .map(|p| compact_single_line(&p.summary, 48)),
        };
        entries.push(RunningSessionEntry {
            title: thread.title.clone(),
            harness: thread.harness,
            model_id: thread.model_id.clone(),
            needs_attention,
            action_summary,
            updated_at_ms: thread.updated_at_ms,
            source: RunningSessionSource::Local {
                thread_id: thread.id.clone(),
                workspace_id: thread.workspace_id.clone(),
            },
        });
    }

    for peer in &store.paired_peers {
        if peer.revoked {
            continue;
        }
        let status = store.peer_connection_status(peer);
        let offline = status != PeerConnectionStatus::Online;
        let Some(host_state) = store.remote_host_states.get(&peer.host_id) else {
            continue;
        };
        let host_display_name = store.peer_display_name(&peer.host_id);
        for rt in &host_state.threads {
            let needs_attention =
                rt.pending_interaction_count > 0 || rt.state == ThreadRunState::NeedsAttention;
            let active_delegation = matches!(
                rt.delegation_phase,
                Some(
                    DelegationPhase::Registered
                        | DelegationPhase::Dispatching
                        | DelegationPhase::Accepted
                )
            );
            let running = rt.state.is_running() || active_delegation;
            if !running && !needs_attention {
                continue;
            }
            if !seen_remote.insert((peer.host_id.clone(), rt.thread_id.clone())) {
                continue;
            }
            let action_summary = match &rt.state {
                ThreadRunState::Running { action_summary } if !action_summary.trim().is_empty() => {
                    Some(compact_single_line(action_summary, 48))
                }
                _ => None,
            };
            entries.push(RunningSessionEntry {
                title: rt.title.clone(),
                harness: rt.harness,
                model_id: rt.model_id.clone(),
                needs_attention,
                action_summary,
                updated_at_ms: rt.updated_at_ms,
                source: RunningSessionSource::Remote {
                    host_id: peer.host_id.clone(),
                    host_display_name: host_display_name.clone(),
                    shared_workspace_id: rt.shared_workspace_id.clone(),
                    thread_id: rt.thread_id.clone(),
                    offline,
                },
            });
        }
    }

    // NeedsAttention first, then most recently updated.
    entries.sort_by(|a, b| {
        b.needs_attention
            .cmp(&a.needs_attention)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.title.cmp(&b.title))
    });
    entries
}

/// Renders the pinned "需要你" inbox section with drag-source support and uncertain remote host notices.
pub fn render_needs_you_section(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    projection: &NeedsYouProjection,
    in_narrow_drawer: bool,
) -> Option<AnyElement> {
    if projection.is_hidden() {
        return None;
    }
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let sig_pending = theme.signal(SignalPriority::Pending);
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let r_chip = theme.r_chip;

    let mut container = view()
        .test_id("sidebar-needs-you-section")
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .border_b_1()
        .border_color(theme.line);

    // Header row
    let header_label = if projection.total_count > 0 {
        format!("需要你 · {}", projection.total_count)
    } else {
        "需要你".to_owned()
    };
    let mut header = view()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    view()
                        .size(px(8.))
                        .rounded_full()
                        .bg(if projection.total_count > 0 {
                            sig_pending.dot
                        } else {
                            theme.text_faint
                        }),
                )
                .child(
                    text(SharedString::from(header_label))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if projection.total_count > 0 {
                            sig_pending.ink
                        } else {
                            theme.text_muted
                        }),
                ),
        );

    if projection.has_overflow {
        let toggle_state = Rc::clone(state);
        let expanded = projection.expanded;
        let remain = projection
            .total_count
            .saturating_sub(NEEDS_YOU_PINNED_LIMIT);
        let btn_label = if expanded {
            "收起".to_owned()
        } else {
            format!("+{remain} 更多")
        };
        header = header.child(with_neutral_focus(
            view()
                .test_id("sidebar-needs-you-toggle")
                .px(px(6.))
                .h(px(24.))
                .rounded(r_chip)
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    toggle_state.needs_you_expanded.set(!expanded);
                })
                .child(
                    text(SharedString::from(btn_label))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            theme,
        ));
    }
    container = container.child(header);

    // Pending items (each is a DraggedThreadRef drag source!)
    for entry in &projection.visible_items {
        let reference = entry.to_thread_reference();
        let select_intent = entry.select_intent();
        let cx_click = cx.clone();
        let host_tag = match &entry.source {
            NeedsYouSource::Local { .. } => None,
            NeedsYouSource::Remote {
                host_display_name, ..
            } => Some(format_short_host_tag(host_display_name)),
        };
        let preview = render_thread_drag_preview(theme, &reference, host_tag.as_deref());
        let title_clean = strip_sidebar_markdown_bold(&entry.thread_title);
        let summary_clean = compact_single_line(&entry.summary, 64);
        let kind_badge = entry.kind.badge();
        let test_id = format!("sidebar-needs-you-item-{}", entry.interaction_id);

        let row = with_neutral_focus(
            view()
                .test_id(&test_id)
                .w_full()
                .px(px(8.))
                .py(px(6.))
                .rounded(r_control)
                .bg(sig_pending.bg)
                .border_1()
                .border_color(sig_pending.border)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .drag_value(thread_drag_value(reference))
                .drag_preview(preview)
                .on_press(move || {
                    cx_click.dispatch(select_intent.clone());
                    if in_narrow_drawer {
                        cx_click.dispatch(UiIntent::DismissOverlay(
                            OverlayDismissTarget::NarrowSidebarDrawer,
                        ));
                    }
                })
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(title_clean))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .truncate(),
                        )
                        .child(
                            text(SharedString::from(kind_badge))
                                .text_size(ui_font)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(sig_pending.ink)
                                .whitespace_nowrap(),
                        ),
                )
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(summary_clean))
                                .text_size(ui_font)
                                .text_color(theme.text_muted)
                                .truncate(),
                        )
                        .when_some(host_tag, |el, tag| {
                            el.child(
                                text(SharedString::from(tag))
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint)
                                    .whitespace_nowrap(),
                            )
                        }),
                ),
            theme,
        );
        container = container.child(row);
    }

    // Truthful uncertain remote host banners (V4-18)
    for host in &projection.uncertain_remote_hosts {
        let label = format!(
            "{} · {}",
            format_short_host_tag(&host.display_name),
            host.truth_label
        );
        container = container.child(
            view()
                .test_id(&format!("sidebar-uncertain-host-{}", host.host_id))
                .w_full()
                .px(px(8.))
                .py(px(4.))
                .rounded(r_chip)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    text(SharedString::from(label))
                        .text_size(ui_font)
                        .text_color(theme.text_faint)
                        .truncate(),
                ),
        );
    }

    Some(container.into_element())
}

/// Fine-grained reactive B4 directional scan indicator (`WO-206`, `P2-1`).
///
/// Subscribes only to `state.b4_elapsed_ms` at the leaf glint element so 12Hz animation ticks
/// never rebuild the surrounding sidebar tree, search bar, or menus.
pub fn render_reactive_doing_glint(
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    offline: bool,
) -> AnyElement {
    if theme.reduce_motion {
        return render_doing_glint(theme, Duration::ZERO, offline);
    }
    let b4_signal = state.b4_elapsed_ms;
    let theme_snapshot = theme.clone();
    dynamic(move || {
        let elapsed = Duration::from_millis(b4_signal.get());
        render_doing_glint(&theme_snapshot, elapsed, offline)
    })
    .into_element()
}

/// Renders the "进行中" multi-active section with B4 directional scan indicators and drag sources.
pub fn render_running_section(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    entries: &[RunningSessionEntry],
    in_narrow_drawer: bool,
) -> Option<AnyElement> {
    if entries.is_empty() {
        return None;
    }
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let collapsed = state.running_section_collapsed.get();
    let toggle_state = Rc::clone(state);

    let mut container = view()
        .test_id("sidebar-running-section")
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .border_b_1()
        .border_color(theme.line);

    let header = with_neutral_focus(
        view()
            .test_id("sidebar-running-header")
            .w_full()
            .h(px(28.))
            .px(px(4.))
            .rounded(r_control)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_press(move || {
                toggle_state.running_section_collapsed.set(!collapsed);
            })
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        text(if collapsed { "▸" } else { "▾" })
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    )
                    .child(
                        text(SharedString::from(format!("进行中 · {}", entries.len())))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_muted),
                    ),
            )
            .child(render_reactive_doing_glint(state, theme, false)),
        theme,
    );
    container = container.child(header);

    if collapsed {
        return Some(container.into_element());
    }

    let active_sig = cx.store.signals.active_thread.get();

    for entry in entries {
        let reference = entry.to_thread_reference();
        let select_intent = entry.select_intent();
        let cx_click = cx.clone();
        let (is_selected, host_tag, row_id) = match &entry.source {
            RunningSessionSource::Local { thread_id, .. } => (
                active_sig.remote_thread_id.is_none()
                    && active_sig.local_thread_id.as_deref() == Some(thread_id.as_str()),
                None,
                format!("sidebar-running-local-{thread_id}"),
            ),
            RunningSessionSource::Remote {
                host_id,
                host_display_name,
                thread_id,
                ..
            } => (
                active_sig.remote_host_id.as_deref() == Some(host_id.as_str())
                    && active_sig.remote_thread_id.as_deref() == Some(thread_id.as_str()),
                Some(format_short_host_tag(host_display_name)),
                format!("sidebar-running-remote-{host_id}-{thread_id}"),
            ),
        };
        let preview = render_thread_drag_preview(theme, &reference, host_tag.as_deref());
        let icon =
            SidebarHarnessIcon::from_harness_and_model(entry.harness, entry.model_id.as_deref());
        let icon_color = icon.color(theme.mode);
        let title_clean = strip_sidebar_markdown_bold(&entry.title);
        let row_bg = if is_selected {
            theme.active
        } else {
            Hsla::transparent_black()
        };
        let sig_pending = theme.signal(SignalPriority::Pending);

        let trailing = if entry.needs_attention {
            text("!")
                .text_size(ui_font)
                .font_weight(FontWeight::BOLD)
                .text_color(sig_pending.ink)
                .into_element()
        } else {
            render_reactive_doing_glint(state, theme, entry.is_offline())
        };

        let row = with_neutral_focus(
            view()
                .test_id(&row_id)
                .w_full()
                .h(px(32.))
                .px(px(8.))
                .rounded(r_control)
                .bg(row_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .drag_value(thread_drag_value(reference))
                .drag_preview(preview)
                .on_press(move || {
                    cx_click.dispatch(select_intent.clone());
                    if in_narrow_drawer {
                        cx_click.dispatch(UiIntent::DismissOverlay(
                            OverlayDismissTarget::NarrowSidebarDrawer,
                        ));
                    }
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    text(SharedString::from(icon.glyph()))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(icon_color),
                )
                .child(
                    view().flex_1().min_w(px(0.)).overflow_hidden().child(
                        text(SharedString::from(title_clean))
                            .text_size(ui_font)
                            .font_weight(if is_selected || entry.needs_attention {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if entry.is_offline() {
                                theme.text_faint
                            } else {
                                theme.text
                            })
                            .truncate(),
                    ),
                )
                .when_some(host_tag, |el, tag| {
                    el.child(
                        text(SharedString::from(tag))
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .whitespace_nowrap(),
                    )
                })
                .child(trailing),
            theme,
        );
        container = container.child(row);
    }

    Some(container.into_element())
}
