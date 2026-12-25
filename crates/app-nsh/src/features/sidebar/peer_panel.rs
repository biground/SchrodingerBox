//! Remote peer host filter tabs, host-group state, and Peer panel view (`WO-206`).
//!
//! 1:1 parity with `crates/app/src/sidebar/peer_panel.rs`:
//! - Top host switcher tabs (`本机` / `远程1..N` / `全部`) with collision-avoiding 6-color host palette;
//! - Paired host groups showing connection state, transport channel, error status, shared workspace list,
//!   and on-demand remote thread loading (`UiCommand::LoadRemoteHostThreads`);
//! - Remote thread rows emit `UiIntent::SelectThread { host_id: Some(..), shared_workspace_id, thread_id, target_seq: None }`
//!   and expose `DraggedThreadRef` payloads via `contracts::thread_drag_value`;
//! - Quick entry to `UiIntent::OpenSettings(SettingsSection::Peers)` and remote new-thread creation
//!   via `UiIntent::NewThread { workspace_id: None, harness: None, host_id: Some(..), shared_workspace_id: Some(..) }`.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{PeerConnectionStatus, PeerTransportKind, WorkbenchStore};
use workbench_core::peer::{PairedPeerRecord, RemoteThreadSummary};
use workbench_core::theme::ThemeMode;

use crate::contracts::{FeatureCtx, OverlayDismissTarget, UiIntent, thread_drag_value};
use crate::theme::{NshTheme, TurnOutcome, with_neutral_focus};
use crate::window::SettingsSection;

use super::needs_you::remote_host_pending_truth_label;
use super::state::{SidebarState, ThreadContextMenuState};
use super::tree::{
    SidebarHarnessIcon, SidebarRemoteWorkspaceSection, SidebarWorkspaceSection,
    build_sidebar_projection_with_unread, render_remote_family_rows, render_thread_drag_preview,
    strip_sidebar_markdown_bold,
};

/// Active host filter tab in the left sidebar (`WO-015`).
///
/// Defaults to `Local` so boot stays zero-prefetch and local-first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SidebarHostFilter {
    #[default]
    Local,
    Remote(String),
    All,
}

impl SidebarHostFilter {
    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    pub fn remote_host_id(&self) -> Option<&str> {
        match self {
            Self::Remote(host_id) => Some(host_id.as_str()),
            Self::Local | Self::All => None,
        }
    }
}

/// Resolves `filter` against the current `paired_peers` list, automatically falling back to
/// `SidebarHostFilter::Local` if no paired peers exist or if the selected remote host was removed.
pub fn resolve_sidebar_host_filter(
    filter: &SidebarHostFilter,
    paired_peers: &[PairedPeerRecord],
) -> SidebarHostFilter {
    if paired_peers.is_empty() {
        return SidebarHostFilter::Local;
    }
    match filter {
        SidebarHostFilter::Local => SidebarHostFilter::Local,
        SidebarHostFilter::All => SidebarHostFilter::All,
        SidebarHostFilter::Remote(host_id) => {
            if paired_peers
                .iter()
                .any(|peer| peer.host_id == *host_id && !peer.revoked)
            {
                SidebarHostFilter::Remote(host_id.clone())
            } else {
                SidebarHostFilter::Local
            }
        }
    }
}

/// Number of distinct remote host accent slots.
pub const REMOTE_HOST_PALETTE_LEN: usize = 6;

const REMOTE_HOST_PALETTE_DARK: [u32; REMOTE_HOST_PALETTE_LEN] = [
    0x6cb6ff, // Blue
    0xb392f0, // Violet
    0x56d4dd, // Cyan
    0xf2b866, // Amber
    0xf48fb1, // Rose
    0x6ee7b7, // Emerald
];

const REMOTE_HOST_PALETTE_LIGHT: [u32; REMOTE_HOST_PALETTE_LEN] = [
    0x2563eb, // Blue
    0x7c3aed, // Violet
    0x0891b2, // Cyan
    0xb45309, // Amber
    0xbe185d, // Rose
    0x059669, // Emerald
];

/// Deterministic FNV-1a base palette slot for a remote `host_id`.
pub fn remote_host_color_index(host_id: &str) -> usize {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in host_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    (hash as usize) % REMOTE_HOST_PALETTE_LEN
}

/// Resolves a stable, collision-avoiding palette slot for `host_id` within `paired_peers`.
pub fn remote_host_color_index_for_peers(
    host_id: &str,
    paired_peers: &[PairedPeerRecord],
) -> usize {
    let mut used = [false; REMOTE_HOST_PALETTE_LEN];
    for peer in paired_peers {
        let base = remote_host_color_index(&peer.host_id);
        let slot = (0..REMOTE_HOST_PALETTE_LEN)
            .map(|offset| (base + offset) % REMOTE_HOST_PALETTE_LEN)
            .find(|&candidate| !used[candidate])
            .unwrap_or(base);
        used[slot] = true;
        if peer.host_id == host_id {
            return slot;
        }
    }
    remote_host_color_index(host_id)
}

/// Returns the theme-calibrated accent color for a remote host dot & badge.
pub fn remote_host_accent_color(
    host_id: &str,
    paired_peers: &[PairedPeerRecord],
    mode: ThemeMode,
) -> Hsla {
    let slot = remote_host_color_index_for_peers(host_id, paired_peers);
    let hex = match mode {
        ThemeMode::Dark => REMOTE_HOST_PALETTE_DARK[slot],
        ThemeMode::Light => REMOTE_HOST_PALETTE_LIGHT[slot],
    };
    Hsla::from(rgb(hex))
}

/// One tab entry in the sidebar top host switcher bar (`WO-015`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarHostTabItem {
    pub filter: SidebarHostFilter,
    pub label: String,
    pub full_label: String,
    pub selected: bool,
    pub color_index: Option<usize>,
    pub peer_status: Option<PeerConnectionStatus>,
    pub transport: Option<PeerTransportKind>,
    pub revoked: bool,
}

/// Builds the ordered top host switcher tabs when paired remote hosts exist (`WO-015`).
///
/// Strictly orders tabs as: `本机` -> `远程1..N` -> `全部`.
pub fn build_sidebar_host_tabs(
    store: &WorkbenchStore,
    active_filter: &SidebarHostFilter,
) -> Vec<SidebarHostTabItem> {
    if store.paired_peers.is_empty() {
        return Vec::new();
    }
    let resolved = resolve_sidebar_host_filter(active_filter, &store.paired_peers);
    let mut tabs = Vec::with_capacity(store.paired_peers.len() + 2);

    tabs.push(SidebarHostTabItem {
        filter: SidebarHostFilter::Local,
        label: "本机".to_owned(),
        full_label: "本机".to_owned(),
        selected: resolved == SidebarHostFilter::Local,
        color_index: None,
        peer_status: None,
        transport: None,
        revoked: false,
    });

    for peer in &store.paired_peers {
        let filter = SidebarHostFilter::Remote(peer.host_id.clone());
        let status = store.peer_connection_status(peer);
        let transport = store.peer_transport_kind(peer);
        let color_index = remote_host_color_index_for_peers(&peer.host_id, &store.paired_peers);
        tabs.push(SidebarHostTabItem {
            selected: resolved == filter,
            filter,
            label: format_short_host_tag(&peer.display_name),
            full_label: peer.display_name.clone(),
            color_index: Some(color_index),
            peer_status: Some(status),
            transport: Some(transport),
            revoked: peer.revoked,
        });
    }

    tabs.push(SidebarHostTabItem {
        filter: SidebarHostFilter::All,
        label: "全部".to_owned(),
        full_label: "全部主机".to_owned(),
        selected: resolved == SidebarHostFilter::All,
        color_index: None,
        peer_status: None,
        transport: None,
        revoked: false,
    });

    tabs
}

/// Deterministic left-sidebar host-group expand/collapse state (`M6-06`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerHostGroupState {
    pub local_collapsed: bool,
    pub expanded_remote_hosts: BTreeSet<String>,
    pub last_success_at: BTreeMap<String, String>,
}

impl PeerHostGroupState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_host_success(&mut self, host_id: &str, time_label: String) {
        self.last_success_at.insert(host_id.to_owned(), time_label);
    }

    pub fn last_success_label(&self, host_id: &str) -> Option<&str> {
        self.last_success_at.get(host_id).map(String::as_str)
    }

    pub fn clear_host(&mut self, host_id: &str) {
        self.expanded_remote_hosts.remove(host_id);
        self.last_success_at.remove(host_id);
    }

    pub fn is_remote_expanded(&self, host_id: &str) -> bool {
        self.expanded_remote_hosts.contains(host_id)
    }

    pub fn toggle_local(&mut self) -> bool {
        self.local_collapsed = !self.local_collapsed;
        !self.local_collapsed
    }

    /// Toggles expansion for remote `host_id`. Returns `true` iff transitioned collapsed -> expanded.
    pub fn toggle_remote_host(&mut self, host_id: &str) -> bool {
        if self.expanded_remote_hosts.remove(host_id) {
            false
        } else {
            self.expanded_remote_hosts.insert(host_id.to_owned());
            true
        }
    }

    pub fn mark_remote_expanded(&mut self, host_id: &str) -> bool {
        self.expanded_remote_hosts.insert(host_id.to_owned())
    }

    pub fn expanded_remote_host_ids(&self) -> Vec<String> {
        self.expanded_remote_hosts.iter().cloned().collect()
    }
}

/// Filters an expanded remote host's loaded thread summaries against the sidebar search query.
pub fn filter_remote_threads<'a>(
    threads: &'a [RemoteThreadSummary],
    search_query: &str,
) -> Vec<&'a RemoteThreadSummary> {
    let needle = search_query.trim().to_lowercase();
    if needle.is_empty() {
        return threads.iter().collect();
    }
    threads
        .iter()
        .filter(|t| {
            t.title.to_lowercase().contains(&needle)
                || t.shared_workspace_id.to_lowercase().contains(&needle)
                || t.thread_id.to_lowercase().contains(&needle)
        })
        .collect()
}

/// Formats a compact host badge label for cross-host chips & drag previews.
pub fn format_short_host_tag(host_label: &str) -> String {
    let trimmed = host_label.trim();
    if trimmed.is_empty() {
        return "远程".to_owned();
    }
    let mut chars = trimmed.chars();
    let short: String = chars.by_ref().take(12).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

/// Formats a truthful compact peer micro-badge label without fabricating latency (`WO-049`).
pub fn format_remote_peer_micro_label(
    display_name: &str,
    status: PeerConnectionStatus,
    transport: PeerTransportKind,
) -> String {
    let short = format_short_host_tag(display_name);
    match status {
        PeerConnectionStatus::Online => {
            if transport == PeerTransportKind::Relay {
                format!("{short} · Relay")
            } else {
                format!("{short} · 在线")
            }
        }
        PeerConnectionStatus::Reconnecting => format!("{short} · 重连中"),
        PeerConnectionStatus::Offline => format!("{short} · 离线"),
        PeerConnectionStatus::Idle => format!("{short} · 待同步"),
        PeerConnectionStatus::Revoked => format!("{short} · 已吊销"),
    }
}

/// Formats the sidebar footer connection summary (`WO-049`).
pub fn format_sidebar_footer_status(store: &WorkbenchStore, local_connected: bool) -> String {
    if !local_connected {
        return "本机 · 离线".to_owned();
    }
    let online_peers: Vec<&str> = store
        .paired_peers
        .iter()
        .filter(|peer| {
            !peer.revoked && store.peer_connection_status(peer) == PeerConnectionStatus::Online
        })
        .map(|peer| peer.display_name.as_str())
        .collect();
    match online_peers.as_slice() {
        [] => "本机 · 已连接".to_owned(),
        [single] => format!("本机 · {} 在线", format_short_host_tag(single)),
        many => format!("本机 · {} 台远端在线", many.len()),
    }
}

/// Builds the typed [`UiIntent::NewThread`] for creating a session inside a remote shared workspace.
pub fn remote_new_thread_intent(
    host_id: impl Into<String>,
    shared_workspace_id: impl Into<String>,
) -> UiIntent {
    UiIntent::NewThread {
        workspace_id: None,
        harness: None,
        host_id: Some(host_id.into()),
        shared_workspace_id: Some(shared_workspace_id.into()),
    }
}

/// Builds the typed [`UiIntent::SelectThread`] for opening a remote session.
pub fn remote_select_thread_intent(
    host_id: impl Into<String>,
    shared_workspace_id: impl Into<String>,
    thread_id: impl Into<String>,
) -> UiIntent {
    UiIntent::SelectThread {
        host_id: Some(host_id.into()),
        shared_workspace_id: Some(shared_workspace_id.into()),
        thread_id: thread_id.into(),
        target_seq: None,
    }
}

/// Renders the horizontal host-switcher tabs (`本机` / `远程1..N` / `全部`) when peers exist.
pub fn render_host_tabs(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    tabs: &[SidebarHostTabItem],
) -> Option<AnyElement> {
    if tabs.is_empty() {
        return None;
    }
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_chip = theme.r_chip;

    let mut row = view()
        .test_id("sidebar-host-tabs")
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(4.));

    for tab in tabs {
        let next_filter = tab.filter.clone();
        let state_c = Rc::clone(state);
        let cx_c = cx.clone();
        let dot_color = tab.color_index.map(|idx| {
            let hex = match theme.mode {
                ThemeMode::Dark => REMOTE_HOST_PALETTE_DARK[idx % REMOTE_HOST_PALETTE_LEN],
                ThemeMode::Light => REMOTE_HOST_PALETTE_LIGHT[idx % REMOTE_HOST_PALETTE_LEN],
            };
            Hsla::from(rgb(hex))
        });
        let bg = if tab.selected {
            theme.active
        } else {
            Hsla::transparent_black()
        };
        let border = if tab.selected {
            theme.line_strong
        } else {
            theme.line
        };
        let tid = match &tab.filter {
            SidebarHostFilter::Local => "sidebar-host-tab-local".to_owned(),
            SidebarHostFilter::All => "sidebar-host-tab-all".to_owned(),
            SidebarHostFilter::Remote(h) => format!("sidebar-host-tab-remote-{h}"),
        };

        let btn = with_neutral_focus(
            view()
                .test_id(&tid)
                .h(px(28.))
                .px(px(8.))
                .rounded(r_chip)
                .bg(bg)
                .border_1()
                .border_color(border)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    state_c.host_filter.set(next_filter.clone());
                    if let SidebarHostFilter::Remote(ref host_id) = next_filter {
                        let mut groups = state_c.peer_host_groups.get_untracked();
                        let newly_expanded = groups.mark_remote_expanded(host_id);
                        state_c.peer_host_groups.set(groups);
                        if newly_expanded {
                            cx_c.dispatch(UiIntent::DispatchCore(Box::new(
                                UiCommand::LoadRemoteHostThreads {
                                    host_id: host_id.clone(),
                                    shared_workspace_id: None,
                                    search: None,
                                    cursor: None,
                                    limit: 50,
                                },
                            )));
                        }
                    }
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .when_some(dot_color, |el, color| {
                    el.child(view().size(px(7.)).rounded_full().bg(color))
                })
                .child(
                    text(SharedString::from(tab.label.clone()))
                        .text_size(ui_font)
                        .font_weight(if tab.selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if tab.revoked {
                            theme.text_faint
                        } else if tab.selected {
                            theme.text
                        } else {
                            theme.text_muted
                        }),
                ),
            theme,
        );
        row = row.child(btn);
    }

    Some(row.into_element())
}

/// Projects remote workspace sections for the Peer panel independently of `SidebarHostFilter::Local`
/// (`P1-4`), so expanding any paired peer host card under the default「本机」tab renders its loaded
/// remote sessions, unloaded pending items, `DraggedThreadRef` sources, and `SelectThread` targets.
#[allow(clippy::too_many_arguments)]
pub fn project_peer_panel_remote_sections<'a>(
    store: &'a WorkbenchStore,
    collapsed_parents: &BTreeSet<String>,
    host_filter: &SidebarHostFilter,
    pinned_threads: &BTreeSet<String>,
    detached_threads: &BTreeSet<String>,
    hidden_workspaces: &BTreeSet<String>,
    unread_threads: &BTreeMap<String, TurnOutcome>,
    query_override: Option<&str>,
    inbox_only_override: Option<bool>,
) -> Vec<SidebarRemoteWorkspaceSection<'a>> {
    let effective = resolve_sidebar_host_filter(host_filter, &store.paired_peers);
    let empty_pinned = BTreeSet::new();
    let (panel_filter, effective_pinned) = match effective {
        SidebarHostFilter::Remote(host_id) => (SidebarHostFilter::Remote(host_id), pinned_threads),
        SidebarHostFilter::All => (SidebarHostFilter::All, pinned_threads),
        // Under the default `Local` tab, the top「置顶」section only renders local pinned items;
        // keep pinned remote threads inside their expanded peer host card so none are hidden.
        SidebarHostFilter::Local => (SidebarHostFilter::All, &empty_pinned),
    };
    let proj = build_sidebar_projection_with_unread(
        store,
        collapsed_parents,
        &panel_filter,
        effective_pinned,
        detached_threads,
        hidden_workspaces,
        unread_threads,
        query_override,
        inbox_only_override,
    );
    proj.workspaces
        .into_iter()
        .filter_map(|sec| match sec {
            SidebarWorkspaceSection::Remote(remote) => Some(remote),
            SidebarWorkspaceSection::Local(_) => None,
        })
        .collect()
}

/// Renders the remote Peers panel section: paired host groups, connection status / error / transport,
/// shared workspace lists, remote threads (clickable + draggable), remote new-thread button, and
/// shortcut to `SettingsSection::Peers`.
#[allow(clippy::too_many_arguments)]
pub fn render_peer_panel(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    store: &WorkbenchStore,
    remote_sections: &[&SidebarRemoteWorkspaceSection<'_>],
    unread_threads: &BTreeMap<String, TurnOutcome>,
    in_narrow_drawer: bool,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let r_chip = theme.r_chip;
    let groups_state = state.peer_host_groups.get();
    let active_filter = resolve_sidebar_host_filter(&state.host_filter.get(), &store.paired_peers);
    let reconciled_host = cx
        .store
        .transient
        .borrow()
        .last_remote_delegations_reconciled
        .as_ref()
        .map(|snap| (snap.host_id.clone(), snap.updated.len()));

    let cx_peers_settings = cx.clone();

    let mut panel = view()
        .test_id("sidebar-peer-panel")
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .border_t_1()
        .border_color(theme.line);

    // Header + shortcut to Settings -> Peers
    let header = view()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            text(SharedString::from(format!(
                "远端节点 · {}",
                store.paired_peers.len()
            )))
            .text_size(ui_font)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text_muted),
        )
        .child(with_neutral_focus(
            view()
                .test_id("sidebar-open-peers-settings")
                .h(px(28.))
                .px(px(8.))
                .rounded(r_chip)
                .border_1()
                .border_color(theme.line)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx_peers_settings.dispatch(UiIntent::OpenSettings(SettingsSection::Peers));
                    if in_narrow_drawer {
                        cx_peers_settings.dispatch(UiIntent::DismissOverlay(
                            OverlayDismissTarget::NarrowSidebarDrawer,
                        ));
                    }
                })
                .flex()
                .items_center()
                .child(
                    text("配对管理")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            theme,
        ));
    panel = panel.child(header);

    if store.paired_peers.is_empty() {
        panel = panel.child(
            view()
                .px(px(8.))
                .py(px(6.))
                .rounded(r_control)
                .bg(theme.inset)
                .child(
                    text("尚未配对远端主机，点击「配对管理」添加节点")
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        );
        return panel.into_element();
    }

    for peer in &store.paired_peers {
        if let SidebarHostFilter::Remote(ref selected_host) = active_filter
            && selected_host != &peer.host_id
        {
            continue;
        }
        let status = store.peer_connection_status(peer);
        let transport = store.peer_transport_kind(peer);
        let accent = remote_host_accent_color(&peer.host_id, &store.paired_peers, theme.mode);
        let host_state = store.remote_host_states.get(&peer.host_id);
        let expanded = groups_state.is_remote_expanded(&peer.host_id)
            || matches!(&active_filter, SidebarHostFilter::Remote(h) if h == &peer.host_id);
        let status_label = format_remote_peer_micro_label(&peer.display_name, status, transport);
        let pending_truth = remote_host_pending_truth_label(store, peer);
        let err_msg = host_state.and_then(|s| s.last_error.clone());
        let is_loading = host_state.is_some_and(|s| s.loading);
        let reconciled_count = reconciled_host
            .as_ref()
            .filter(|(h, _)| h == &peer.host_id)
            .map(|(_, n)| *n)
            .filter(|&n| n > 0);

        let host_id_toggle = peer.host_id.clone();
        let state_toggle = Rc::clone(state);
        let cx_toggle = cx.clone();
        let is_revoked = peer.revoked;

        let host_header = with_neutral_focus(
            view()
                .test_id(&format!("sidebar-peer-host-{}", peer.host_id))
                .w_full()
                .min_h(px(32.))
                .px(px(6.))
                .py(px(4.))
                .rounded(r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    if is_revoked {
                        return;
                    }
                    let mut next = state_toggle.peer_host_groups.get_untracked();
                    let opened = next.toggle_remote_host(&host_id_toggle);
                    state_toggle.peer_host_groups.set(next);
                    if opened {
                        cx_toggle.dispatch(UiIntent::DispatchCore(Box::new(
                            UiCommand::LoadRemoteHostThreads {
                                host_id: host_id_toggle.clone(),
                                shared_workspace_id: None,
                                search: None,
                                cursor: None,
                                limit: 50,
                            },
                        )));
                    }
                })
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            text(if expanded { "▾" } else { "▸" })
                                .text_size(ui_font)
                                .text_color(theme.text_faint),
                        )
                        .child(view().size(px(8.)).rounded_full().bg(if peer.revoked {
                            theme.text_ghost
                        } else {
                            accent
                        }))
                        .child(
                            text(SharedString::from(status_label))
                                .text_size(ui_font)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if peer.revoked {
                                    theme.text_faint
                                } else {
                                    theme.text
                                })
                                .truncate(),
                        ),
                )
                .when_some(reconciled_count, |row, count| {
                    row.child(
                        text(SharedString::from(format!("对账 {count}")))
                            .text_size(ui_font)
                            .text_color(theme.text_faint)
                            .whitespace_nowrap(),
                    )
                }),
            theme,
        );

        let mut host_card = view()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(host_header);

        if let Some(truth) = pending_truth {
            host_card = host_card.child(
                view().pl(px(22.)).child(
                    text(SharedString::from(truth))
                        .text_size(ui_font)
                        .text_color(theme.text_faint)
                        .truncate(),
                ),
            );
        }

        if let Some(err) = err_msg {
            host_card = host_card.child(
                view().pl(px(22.)).pr(px(4.)).child(
                    text(SharedString::from(format!("连接异常：{err}")))
                        .text_size(ui_font)
                        .text_color(theme.bad_ink)
                        .truncate(),
                ),
            );
        }

        if expanded && !peer.revoked {
            if is_loading {
                host_card = host_card.child(
                    view().pl(px(22.)).child(
                        text("正在加载远端会话…")
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    ),
                );
            }

            let matching_sections: Vec<&&SidebarRemoteWorkspaceSection<'_>> = remote_sections
                .iter()
                .filter(|sec| sec.host_id == peer.host_id)
                .collect();

            if matching_sections.is_empty() && !is_loading {
                let sw_list = host_state
                    .map(|s| s.shared_workspaces.as_slice())
                    .unwrap_or(&[]);
                if sw_list.is_empty() {
                    host_card = host_card.child(
                        view().pl(px(22.)).child(
                            text("暂无已授权共享工作区或会话")
                                .text_size(ui_font)
                                .text_color(theme.text_faint),
                        ),
                    );
                } else {
                    for sw in sw_list {
                        let cx_new = cx.clone();
                        let hid = peer.host_id.clone();
                        let sw_id = sw.shared_workspace_id.clone();
                        host_card = host_card.child(
                            view()
                                .pl(px(18.))
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    text(SharedString::from(sw.name.clone()))
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted)
                                        .truncate(),
                                )
                                .child(with_neutral_focus(
                                    view()
                                        .test_id(&format!(
                                            "sidebar-remote-new-{}-{}",
                                            peer.host_id, sw.shared_workspace_id
                                        ))
                                        .h(px(26.))
                                        .px(px(6.))
                                        .rounded(r_chip)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_press(move || {
                                            cx_new.dispatch(remote_new_thread_intent(
                                                hid.clone(),
                                                sw_id.clone(),
                                            ));
                                            if in_narrow_drawer {
                                                cx_new.dispatch(UiIntent::DismissOverlay(
                                                    OverlayDismissTarget::NarrowSidebarDrawer,
                                                ));
                                            }
                                        })
                                        .flex()
                                        .items_center()
                                        .child(
                                            text("+ 新建")
                                                .text_size(ui_font)
                                                .text_color(theme.text_muted),
                                        ),
                                    theme,
                                )),
                        );
                    }
                }
            } else {
                for sec in matching_sections {
                    let ws_key = super::tree::remote_workspace_collapse_key(
                        sec.host_id,
                        &sec.shared_workspace_id,
                    );
                    let ws_collapsed = state.collapsed_workspaces.get().contains(&ws_key);
                    let state_ws = Rc::clone(state);
                    let ws_key_c = ws_key.clone();
                    let cx_new = cx.clone();
                    let hid_new = sec.host_id.to_owned();
                    let sw_new = sec.shared_workspace_id.clone();

                    let sw_header = view()
                        .pl(px(14.))
                        .w_full()
                        .h(px(30.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .child(with_neutral_focus(
                            view()
                                .flex_1()
                                .min_w(px(0.))
                                .h(px(28.))
                                .px(px(4.))
                                .rounded(r_control)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    state_ws.toggle_workspace_collapsed(&ws_key_c);
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.))
                                .child(
                                    text(if ws_collapsed { "▸" } else { "▾" })
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint),
                                )
                                .child(
                                    text(SharedString::from(sec.workspace_name.clone()))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text_muted)
                                        .truncate(),
                                ),
                            theme,
                        ))
                        .child(with_neutral_focus(
                            view()
                                .test_id(&format!(
                                    "sidebar-remote-new-{}-{}",
                                    sec.host_id, sec.shared_workspace_id
                                ))
                                .h(px(26.))
                                .px(px(6.))
                                .rounded(r_chip)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    cx_new.dispatch(remote_new_thread_intent(
                                        hid_new.clone(),
                                        sw_new.clone(),
                                    ));
                                    if in_narrow_drawer {
                                        cx_new.dispatch(UiIntent::DismissOverlay(
                                            OverlayDismissTarget::NarrowSidebarDrawer,
                                        ));
                                    }
                                })
                                .flex()
                                .items_center()
                                .child(
                                    text("+")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text_muted),
                                ),
                            theme,
                        ));

                    host_card = host_card.child(sw_header);

                    if !ws_collapsed {
                        let offline = sec.peer_status != PeerConnectionStatus::Online;
                        for entry in &sec.families {
                            let rows = render_remote_family_rows(
                                cx,
                                state,
                                theme,
                                entry.host_id,
                                &entry.host_display_name,
                                entry.shared_workspace_id,
                                &entry.family,
                                unread_threads,
                                offline,
                                in_narrow_drawer,
                            );
                            for row in rows {
                                host_card = host_card.child(row);
                            }
                        }

                        // Lightweight remote pending entries when full threads are not yet loaded
                        for pending in &sec.pending_unloaded {
                            let reference = workbench_core::model::ThreadReference::remote(
                                pending.host_id.clone(),
                                pending.thread_id.clone(),
                                pending.thread_title.clone(),
                                pending.harness,
                            );
                            let host_tag = format_short_host_tag(&pending.host_display_name);
                            let preview =
                                render_thread_drag_preview(theme, &reference, Some(&host_tag));
                            let cx_sel = cx.clone();
                            let hid = pending.host_id.clone();
                            let sw_id = pending.shared_workspace_id.clone();
                            let tid = pending.thread_id.clone();
                            let state_ctx = Rc::clone(state);
                            let store_ctx = Rc::clone(&cx.store);
                            let ref_ctx = reference.clone();
                            let icon =
                                SidebarHarnessIcon::from_harness_and_model(pending.harness, None);
                            let title_clean = strip_sidebar_markdown_bold(&pending.thread_title);
                            let row_test_id = format!(
                                "sidebar-remote-pending-{}-{}",
                                pending.host_id, pending.thread_id
                            );

                            let row = with_neutral_focus(
                                view()
                                    .test_id(&row_test_id)
                                    .w_full()
                                    .h(px(32.))
                                    .pl(px(22.))
                                    .pr(px(8.))
                                    .rounded(r_control)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .drag_value(thread_drag_value(reference))
                                    .drag_preview(preview)
                                    .on_press(move || {
                                        cx_sel.dispatch(remote_select_thread_intent(
                                            hid.clone(),
                                            sw_id.clone(),
                                            tid.clone(),
                                        ));
                                        if in_narrow_drawer {
                                            cx_sel.dispatch(UiIntent::DismissOverlay(
                                                OverlayDismissTarget::NarrowSidebarDrawer,
                                            ));
                                        }
                                    })
                                    .on_context_menu(move |ev: &ContextMenuEvent| {
                                        state_ctx.open_thread_menu(
                                            &store_ctx,
                                            ThreadContextMenuState {
                                                reference: ref_ctx.clone(),
                                                has_parent_thread: false,
                                                unread_descendant_keys: Vec::new(),
                                                x: ev.page_position.x.0,
                                                y: ev.page_position.y.0,
                                            },
                                        );
                                    })
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        text(SharedString::from(icon.glyph()))
                                            .text_size(ui_font)
                                            .text_color(icon.color(theme.mode)),
                                    )
                                    .child(
                                        view().flex_1().min_w(px(0.)).overflow_hidden().child(
                                            text(SharedString::from(title_clean))
                                                .text_size(ui_font)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.text)
                                                .truncate(),
                                        ),
                                    )
                                    .child(
                                        text(SharedString::from(format!(
                                            "!{}",
                                            pending.pending_count.max(1)
                                        )))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.signal_pending_ink),
                                    ),
                                theme,
                            );
                            host_card = host_card.child(row);
                        }
                    }
                }
            }
        }

        panel = panel.child(host_card);
    }

    panel.into_element()
}
