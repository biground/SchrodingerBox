//! Reactive sidebar-domain local state, per-store registry, and overlay flag synchronization (`WO-206`).
//!
//! Strictly isolated to `features/sidebar/**`: never mutates `WorkbenchStore` directly and never
//! subscribes to per-token streaming row signals.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::ThreadReference;

use crate::store::{DirtyFlags, UiStore};

use super::peer_panel::{PeerHostGroupState, SidebarHostFilter, resolve_sidebar_host_filter};

/// Active right-click context menu anchored to a sidebar thread row (`M4-07`, `WO-018`, `WO-029`).
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadContextMenuState {
    pub reference: ThreadReference,
    /// Whether the underlying thread record has a non-empty `parent_thread_id` (enables Detach / Reattach).
    pub has_parent_thread: bool,
    /// Unread descendant pref keys beneath this thread, enabling「子会话全部标为已读」(`WO-029`).
    pub unread_descendant_keys: Vec<String>,
    pub x: f32,
    pub y: f32,
}

/// Active right-click context menu anchored to a sidebar workspace row (`V4-17`).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceContextMenuState {
    pub workspace_id: String,
    pub workspace_name: String,
    pub workspace_path: String,
    pub x: f32,
    pub y: f32,
}

/// Active centered modal state for renaming a local thread (`WO-007`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameThreadModalState {
    pub thread_id: String,
    pub original_title: String,
    pub draft_title: String,
}

/// Active secondary confirmation dialog state for cascading local thread archive (`WO-007`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveThreadConfirmState {
    pub thread_id: String,
    pub title: String,
    /// Fallback descendant count from loaded tree; authoritative count from
    /// `transient.thread_descendant_counts` takes precedence once received.
    pub fallback_descendant_count: usize,
}

/// Local UI state owned by the left sidebar feature (`WO-206`).
///
/// Bound to a single [`UiStore`] instance via `sidebar_state_for(store)` so main sidebar,
/// narrow-screen overlay drawer, menus, modals, intent handlers, and event observers share one
/// consistent state without colliding across parallel unit tests.
pub struct SidebarState {
    pub search_query: Signal<String>,
    pub inbox_only: Signal<bool>,
    pub needs_you_expanded: Signal<bool>,
    pub running_section_collapsed: Signal<bool>,
    pub host_filter: Signal<SidebarHostFilter>,
    pub collapsed_workspaces: Signal<BTreeSet<String>>,
    pub collapsed_parents: Signal<BTreeSet<String>>,
    pub expanded_workspace_roots: Signal<BTreeSet<String>>,
    pub expanded_children_parents: Signal<BTreeSet<String>>,
    pub peer_host_groups: Signal<PeerHostGroupState>,
    pub thread_menu: Signal<Option<ThreadContextMenuState>>,
    pub workspace_menu: Signal<Option<WorkspaceContextMenuState>>,
    pub new_thread_menu_open: Signal<bool>,
    pub add_workspace_menu_open: Signal<bool>,
    pub rename_modal: Signal<Option<RenameThreadModalState>>,
    pub archive_confirm: Signal<Option<ArchiveThreadConfirmState>>,
    /// Latest `(trimmed_query, inbox_only)` confirmed by `CoreEvent::SearchResults` for Sidebar (`P1-2`).
    pub confirmed_sqlite_search: Signal<Option<(String, bool)>>,
    /// Fine-grained B4 directional scan clock (ms), read only by leaf glint `dynamic` scopes (`P2-1`).
    pub b4_elapsed_ms: Signal<u64>,
    /// Tracks whether `store.overlays.dangerous_confirm_open` was raised by this sidebar domain so
    /// closing sidebar modals never clobbers another domain's dangerous confirm (`P1-3`).
    sidebar_owns_dangerous_confirm: Cell<bool>,
    /// Monotonic counter bumped when sidebar-local menus/modals change.
    pub local_rev: Signal<u64>,
    /// Live focus target for `ShellFocusRegion::Sidebar` (`F6`), cleared automatically on unmount.
    pub focus_target: RefCell<Option<ElementRef>>,
    /// Live focus target for the narrow-drawer search input (when narrow drawer is open).
    pub narrow_focus_target: RefCell<Option<ElementRef>>,
}

impl SidebarState {
    /// Creates a fresh [`SidebarState`] under the active NSH reactive owner.
    pub fn new() -> Self {
        Self {
            search_query: signal(String::new()),
            inbox_only: signal(false),
            needs_you_expanded: signal(false),
            running_section_collapsed: signal(false),
            host_filter: signal(SidebarHostFilter::Local),
            collapsed_workspaces: signal(BTreeSet::new()),
            collapsed_parents: signal(BTreeSet::new()),
            expanded_workspace_roots: signal(BTreeSet::new()),
            expanded_children_parents: signal(BTreeSet::new()),
            peer_host_groups: signal(PeerHostGroupState::new()),
            thread_menu: signal(None),
            workspace_menu: signal(None),
            new_thread_menu_open: signal(false),
            add_workspace_menu_open: signal(false),
            rename_modal: signal(None),
            archive_confirm: signal(None),
            confirmed_sqlite_search: signal(None),
            b4_elapsed_ms: signal(0),
            sidebar_owns_dangerous_confirm: Cell::new(false),
            local_rev: signal(0),
            focus_target: RefCell::new(None),
            narrow_focus_target: RefCell::new(None),
        }
    }

    pub fn bump_local_rev(&self) {
        let next = self.local_rev.get_untracked().saturating_add(1);
        self.local_rev.set(next);
    }

    /// Records the latest Sidebar-owned SQLite search `(query, inbox_only)` confirmed by Core (`P1-2`).
    pub fn record_confirmed_sqlite_search(&self, query: &str, inbox_only: bool) {
        self.confirmed_sqlite_search
            .set(Some((query.trim().to_owned(), inbox_only)));
    }

    /// Clears the confirmed SQLite search snapshot (e.g. after `InitialStateLoaded`).
    pub fn clear_confirmed_sqlite_search(&self) {
        if self.confirmed_sqlite_search.get_untracked().is_some() {
            self.confirmed_sqlite_search.set(None);
        }
    }

    /// Returns `true` when the latest confirmed SQLite search matches `(query, inbox_only)`.
    pub fn sqlite_search_matches(&self, query: &str, inbox_only: bool) -> bool {
        self.confirmed_sqlite_search
            .get()
            .is_some_and(|(q, inbox)| q == query.trim() && inbox == inbox_only)
    }

    /// Synchronizes every sidebar-owned menu/modal visibility flag into `store.overlays` and
    /// bumps `store.signals.overlay_rev` so parent shell `Esc` & bare-key (`q/a/b`) guards
    /// recompute immediately (`WO-206`, `F7`, `P1-3`).
    pub fn sync_overlay_flags(&self, store: &UiStore) {
        let thread_open = self.thread_menu.get_untracked().is_some();
        let workspace_open = self.workspace_menu.get_untracked().is_some();
        let new_thread_open = self.new_thread_menu_open.get_untracked();
        let add_workspace_open = self.add_workspace_menu_open.get_untracked();
        let rename_open = self.rename_modal.get_untracked().is_some();
        let archive_open = self.archive_confirm.get_untracked().is_some();
        let sidebar_dangerous = archive_open || rename_open;
        let prev_owned_dangerous = self.sidebar_owns_dangerous_confirm.get();

        let changed = {
            let mut overlays = store.overlays.borrow_mut();
            let prev = (
                overlays.thread_context_menu_open,
                overlays.workspace_context_menu_open,
                overlays.new_thread_menu_open,
                overlays.add_workspace_menu_open,
                overlays.rename_modal_open,
                overlays.archive_confirm_open,
                overlays.dangerous_confirm_open,
            );
            overlays.thread_context_menu_open = thread_open;
            overlays.workspace_context_menu_open = workspace_open;
            overlays.new_thread_menu_open = new_thread_open;
            overlays.add_workspace_menu_open = add_workspace_open;
            overlays.rename_modal_open = rename_open;
            overlays.archive_confirm_open = archive_open;
            if sidebar_dangerous {
                overlays.dangerous_confirm_open = true;
                self.sidebar_owns_dangerous_confirm.set(true);
            } else if prev_owned_dangerous {
                overlays.dangerous_confirm_open = false;
                self.sidebar_owns_dangerous_confirm.set(false);
            }
            let next = (
                overlays.thread_context_menu_open,
                overlays.workspace_context_menu_open,
                overlays.new_thread_menu_open,
                overlays.add_workspace_menu_open,
                overlays.rename_modal_open,
                overlays.archive_confirm_open,
                overlays.dangerous_confirm_open,
            );
            prev != next
        };

        if changed {
            let mut dirty = DirtyFlags::default();
            dirty.overlay = true;
            store.commit_dirty(&dirty);
        }
        self.bump_local_rev();
    }

    pub fn close_all_menus(&self, store: &UiStore) {
        batch(|| {
            self.thread_menu.set(None);
            self.workspace_menu.set(None);
            self.new_thread_menu_open.set(false);
            self.add_workspace_menu_open.set(false);
        });
        self.sync_overlay_flags(store);
    }

    pub fn open_thread_menu(&self, store: &UiStore, menu: ThreadContextMenuState) {
        batch(|| {
            self.workspace_menu.set(None);
            self.new_thread_menu_open.set(false);
            self.add_workspace_menu_open.set(false);
            self.thread_menu.set(Some(menu));
        });
        self.sync_overlay_flags(store);
    }

    pub fn open_workspace_menu(&self, store: &UiStore, menu: WorkspaceContextMenuState) {
        batch(|| {
            self.thread_menu.set(None);
            self.new_thread_menu_open.set(false);
            self.add_workspace_menu_open.set(false);
            self.workspace_menu.set(Some(menu));
        });
        self.sync_overlay_flags(store);
    }

    pub fn open_new_thread_menu(&self, store: &UiStore) {
        batch(|| {
            self.thread_menu.set(None);
            self.workspace_menu.set(None);
            self.add_workspace_menu_open.set(false);
            self.new_thread_menu_open.set(true);
        });
        self.sync_overlay_flags(store);
    }

    pub fn open_add_workspace_menu(&self, store: &UiStore) {
        batch(|| {
            self.thread_menu.set(None);
            self.workspace_menu.set(None);
            self.new_thread_menu_open.set(false);
            self.add_workspace_menu_open.set(true);
        });
        self.sync_overlay_flags(store);
    }

    pub fn open_rename_modal(&self, store: &UiStore, thread_id: String, original_title: String) {
        batch(|| {
            self.thread_menu.set(None);
            self.workspace_menu.set(None);
            self.new_thread_menu_open.set(false);
            self.add_workspace_menu_open.set(false);
            self.archive_confirm.set(None);
            self.rename_modal.set(Some(RenameThreadModalState {
                thread_id,
                draft_title: original_title.clone(),
                original_title,
            }));
        });
        self.sync_overlay_flags(store);
    }

    pub fn close_rename_modal(&self, store: &UiStore) {
        if self.rename_modal.get_untracked().is_some() {
            self.rename_modal.set(None);
            self.sync_overlay_flags(store);
        }
    }

    pub fn open_archive_confirm(
        &self,
        store: &UiStore,
        thread_id: String,
        title: String,
        fallback_descendant_count: usize,
    ) {
        batch(|| {
            self.thread_menu.set(None);
            self.workspace_menu.set(None);
            self.new_thread_menu_open.set(false);
            self.add_workspace_menu_open.set(false);
            self.rename_modal.set(None);
            self.archive_confirm.set(Some(ArchiveThreadConfirmState {
                thread_id,
                title,
                fallback_descendant_count,
            }));
        });
        self.sync_overlay_flags(store);
    }

    pub fn close_archive_confirm(&self, store: &UiStore) {
        if self.archive_confirm.get_untracked().is_some() {
            self.archive_confirm.set(None);
            self.sync_overlay_flags(store);
        }
    }

    pub fn toggle_workspace_collapsed(&self, workspace_key: &str) {
        let mut set = self.collapsed_workspaces.get_untracked();
        if !set.remove(workspace_key) {
            set.insert(workspace_key.to_owned());
        }
        self.collapsed_workspaces.set(set);
    }

    pub fn toggle_parent_collapsed(&self, parent_key: &str) {
        let mut set = self.collapsed_parents.get_untracked();
        if !set.remove(parent_key) {
            set.insert(parent_key.to_owned());
        }
        self.collapsed_parents.set(set);
    }

    pub fn toggle_workspace_roots_expanded(&self, workspace_id: &str) {
        let mut set = self.expanded_workspace_roots.get_untracked();
        if !set.remove(workspace_id) {
            set.insert(workspace_id.to_owned());
        }
        self.expanded_workspace_roots.set(set);
    }

    pub fn toggle_parent_children_expanded(&self, parent_pref_key: &str) {
        let mut set = self.expanded_children_parents.get_untracked();
        if !set.remove(parent_pref_key) {
            set.insert(parent_pref_key.to_owned());
        }
        self.expanded_children_parents.set(set);
    }

    /// Registers the active focus element ref; returns a guard closure that clears it on unmount
    /// so `F6` never invokes a dead/unmounted ref (`R2 §四`).
    pub fn attach_focus_target(&self, handle: ElementRef, narrow: bool) {
        if narrow {
            *self.narrow_focus_target.borrow_mut() = Some(handle);
        } else {
            *self.focus_target.borrow_mut() = Some(handle);
        }
    }

    pub fn detach_focus_target(&self, handle: ElementRef, narrow: bool) {
        let slot = if narrow {
            &self.narrow_focus_target
        } else {
            &self.focus_target
        };
        let mut guard = slot.borrow_mut();
        if guard.is_some_and(|cur| cur.node() == handle.node()) {
            *guard = None;
        }
    }

    /// Focuses the live mounted sidebar landmark (`ShellFocusRegion::Sidebar`).
    /// Returns `false` once unmounted or when no live node carries the handle.
    pub fn focus_sidebar_landmark(&self, narrow_open: bool) -> bool {
        if narrow_open
            && let Some(narrow_ref) = *self.narrow_focus_target.borrow()
            && narrow_ref.node().is_some()
        {
            narrow_ref.focus();
            return true;
        }
        if let Some(main_ref) = *self.focus_target.borrow()
            && main_ref.node().is_some()
        {
            main_ref.focus();
            return true;
        }
        false
    }

    /// Prunes stale UI references (archived/deleted threads, removed workspaces, removed/revoked
    /// remote peers) after authoritative Core events or snapshots (`R-205d R2 N-04`).
    pub fn reconcile_against_store(&self, store: &UiStore) {
        let (live_thread_ids, live_workspace_ids, peers) = {
            let model = store.model.borrow();
            let tids: BTreeSet<String> = model.threads.iter().map(|t| t.id.clone()).collect();
            let wids: BTreeSet<String> = model.workspaces.iter().map(|w| w.id.clone()).collect();
            (tids, wids, model.paired_peers.clone())
        };
        let live_peer_ids: BTreeSet<String> = peers
            .iter()
            .filter(|p| !p.revoked)
            .map(|p| p.host_id.clone())
            .collect();

        let mut overlay_changed = false;

        // 1. Reconcile active host filter against paired peers.
        let cur_filter = self.host_filter.get_untracked();
        let next_filter = resolve_sidebar_host_filter(&cur_filter, &peers);
        if next_filter != cur_filter {
            self.host_filter.set(next_filter);
        }

        // 2. Clean expanded/collapsed sets for removed workspaces & archived threads.
        let mut collapsed_ws = self.collapsed_workspaces.get_untracked();
        let ws_before = collapsed_ws.len();
        collapsed_ws.retain(|key| {
            if let Some(rest) = key.strip_prefix("remote_ws:") {
                rest.split_once(':')
                    .is_some_and(|(h, _)| live_peer_ids.contains(h))
            } else {
                live_workspace_ids.contains(key)
            }
        });
        if collapsed_ws.len() != ws_before {
            self.collapsed_workspaces.set(collapsed_ws);
        }

        let mut expanded_roots = self.expanded_workspace_roots.get_untracked();
        let exp_before = expanded_roots.len();
        expanded_roots.retain(|ws_id| live_workspace_ids.contains(ws_id));
        if expanded_roots.len() != exp_before {
            self.expanded_workspace_roots.set(expanded_roots);
        }

        let mut collapsed_parents = self.collapsed_parents.get_untracked();
        let cp_before = collapsed_parents.len();
        collapsed_parents.retain(|key| {
            if let Some(rest) = key.strip_prefix("remote:") {
                rest.split_once(':')
                    .is_some_and(|(h, _)| live_peer_ids.contains(h))
            } else {
                live_thread_ids.contains(key)
            }
        });
        if collapsed_parents.len() != cp_before {
            self.collapsed_parents.set(collapsed_parents);
        }

        let mut exp_children = self.expanded_children_parents.get_untracked();
        let ec_before = exp_children.len();
        exp_children.retain(|key| {
            if let Some(tid) = key.strip_prefix("local:") {
                live_thread_ids.contains(tid)
            } else if let Some(rest) = key.strip_prefix("remote:") {
                rest.split_once(':')
                    .is_some_and(|(h, _)| live_peer_ids.contains(h))
            } else {
                false
            }
        });
        if exp_children.len() != ec_before {
            self.expanded_children_parents.set(exp_children);
        }

        // 3. Reconcile peer host group state for removed/revoked peers.
        let mut peer_groups = self.peer_host_groups.get_untracked();
        let expanded_hosts = peer_groups.expanded_remote_host_ids();
        let mut pg_changed = false;
        for host_id in expanded_hosts {
            if !live_peer_ids.contains(&host_id) {
                peer_groups.clear_host(&host_id);
                pg_changed = true;
            }
        }
        if pg_changed {
            self.peer_host_groups.set(peer_groups);
        }

        // 4. Dismiss stale thread/workspace context menus & modals targeting removed items.
        if let Some(menu) = self.thread_menu.get_untracked() {
            let still_valid = if let Some(host_id) = menu.reference.host_id.as_deref() {
                live_peer_ids.contains(host_id)
            } else {
                live_thread_ids.contains(&menu.reference.thread_id)
            };
            if !still_valid {
                self.thread_menu.set(None);
                overlay_changed = true;
            }
        }
        if let Some(menu) = self.workspace_menu.get_untracked()
            && !live_workspace_ids.contains(&menu.workspace_id)
        {
            self.workspace_menu.set(None);
            overlay_changed = true;
        }
        if let Some(modal) = self.rename_modal.get_untracked()
            && !live_thread_ids.contains(&modal.thread_id)
        {
            self.rename_modal.set(None);
            overlay_changed = true;
        }
        if let Some(confirm) = self.archive_confirm.get_untracked()
            && !live_thread_ids.contains(&confirm.thread_id)
        {
            self.archive_confirm.set(None);
            overlay_changed = true;
        }

        if overlay_changed {
            self.sync_overlay_flags(store);
        } else {
            self.bump_local_rev();
        }
    }

    /// Prunes specific archived local thread IDs immediately when `CoreEvent::ThreadArchived` arrives.
    pub fn prune_archived_threads(&self, store: &UiStore, archived_ids: &[String]) {
        if archived_ids.is_empty() {
            return;
        }
        let archived_set: BTreeSet<&str> = archived_ids.iter().map(String::as_str).collect();
        let mut collapsed_parents = self.collapsed_parents.get_untracked();
        let prev_cp = collapsed_parents.len();
        collapsed_parents.retain(|k| !archived_set.contains(k.as_str()));
        if collapsed_parents.len() != prev_cp {
            self.collapsed_parents.set(collapsed_parents);
        }

        let mut exp_children = self.expanded_children_parents.get_untracked();
        let prev_ec = exp_children.len();
        exp_children.retain(|k| {
            k.strip_prefix("local:")
                .is_none_or(|id| !archived_set.contains(id))
        });
        if exp_children.len() != prev_ec {
            self.expanded_children_parents.set(exp_children);
        }

        let mut overlay_changed = false;
        if let Some(menu) = self.thread_menu.get_untracked()
            && menu.reference.host_id.is_none()
            && archived_set.contains(menu.reference.thread_id.as_str())
        {
            self.thread_menu.set(None);
            overlay_changed = true;
        }
        if let Some(modal) = self.rename_modal.get_untracked()
            && archived_set.contains(modal.thread_id.as_str())
        {
            self.rename_modal.set(None);
            overlay_changed = true;
        }
        if let Some(confirm) = self.archive_confirm.get_untracked()
            && archived_set.contains(confirm.thread_id.as_str())
        {
            self.archive_confirm.set(None);
            overlay_changed = true;
        }
        if overlay_changed {
            self.sync_overlay_flags(store);
        } else {
            self.bump_local_rev();
        }
    }
}

impl Default for SidebarState {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    /// Per-`UiStore` instance state map keyed by raw `UiStore` address (cleaned up when
    /// `store.app_owner` disposes). Ensures multiple stores in tests never share state.
    static SIDEBAR_STATES: RefCell<BTreeMap<usize, Rc<SidebarState>>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn store_key(store: &UiStore) -> usize {
    std::ptr::from_ref(store) as usize
}

/// Returns the authoritative [`SidebarState`] bound to `store`, creating it under
/// `store.app_owner` on first access and cleaning up automatically when `store.app_owner` disposes.
pub fn sidebar_state_for(store: &UiStore) -> Rc<SidebarState> {
    let key = store_key(store);
    if let Some(existing) = SIDEBAR_STATES.with(|m| m.borrow().get(&key).cloned()) {
        return existing;
    }
    let state = store.app_owner.run(|| {
        let created = Rc::new(SidebarState::new());
        cleanup(move || {
            SIDEBAR_STATES.with(|m| {
                m.borrow_mut().remove(&key);
            });
        });
        created
    });
    SIDEBAR_STATES.with(|m| {
        m.borrow_mut().insert(key, Rc::clone(&state));
    });
    state
}

/// Drops any cached [`SidebarState`] associated with `store` (used in tests).
#[cfg(test)]
pub fn clear_sidebar_state_for(store: &UiStore) {
    let key = store_key(store);
    SIDEBAR_STATES.with(|m| {
        m.borrow_mut().remove(&key);
    });
}
