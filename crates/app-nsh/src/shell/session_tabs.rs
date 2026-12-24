//! Top session tab strip state machine (`WO-026`, `A/layout/session_tabs.rs`).
//!
//! Synchronizes bidirectionally with `UiPreferences.session_tabs`, supports pinned/active tabs,
//! bounded closed-tab undo stack (`Ctrl+Shift+T`), child-dropdown keyboard navigation
//! (`↑` / `↓` / `Enter` / `Esc`), and cross-page reconciliation against `WorkbenchStore`.

use std::collections::BTreeSet;

use workbench_core::model::WorkbenchStore;

use crate::theme::{MAX_SESSION_TABS, UiPreferences};

/// Total height of the top session tab strip (`36 DIP` bar + `1px` bottom border).
pub const TAB_STRIP_HEIGHT: f32 = 37.0;
/// Maximum number of tabs seeded automatically on first switch to `Tabs` mode.
pub const INITIAL_SEED_TAB_LIMIT: usize = 8;
/// Maximum number of closed tabs retained in memory for Undo / `Ctrl+Shift+T`.
pub const CLOSED_TABS_UNDO_CAP: usize = 10;
/// Synthetic pref key for an active unsaved new-session draft tab (never persisted).
pub const DRAFT_TAB_KEY: &str = "__draft__";

/// Floating overlay owned by the top session tab strip (`WO-026`).
#[derive(Debug, Clone, PartialEq)]
pub enum SessionTabMenuState {
    ChildDropdown {
        tab_key: String,
        anchor_x: f32,
        selected_idx: usize,
        child_count: usize,
    },
    AllTabsPopover,
    TabContextMenu {
        tab_key: String,
        x: f32,
        y: f32,
    },
}

/// Pure session tabs runtime state mirrored with `UiPreferences`.
#[derive(Debug, Clone, Default)]
pub struct SessionTabsState {
    pub tabs: Vec<String>,
    pub active_tab: Option<String>,
    pub closed_stack: Vec<String>,
    pub menu: Option<SessionTabMenuState>,
}

impl SessionTabsState {
    /// Synchronizes open tabs & active key from persisted [`UiPreferences`].
    pub fn sync_from_preferences(&mut self, prefs: &UiPreferences) {
        self.tabs = prefs.session_tabs.clone();
        self.active_tab = prefs.session_tab_active.clone();
    }

    /// Prunes tabs confirmed deleted/archived or whose remote peer host was revoked.
    pub fn reconcile_with_store(&mut self, store: &WorkbenchStore) -> bool {
        let local_ids: BTreeSet<&str> = store
            .threads
            .iter()
            .filter(|t| !store.is_thread_archived(&t.id))
            .map(|t| t.id.as_str())
            .collect();
        let revoked_hosts: BTreeSet<&str> = store
            .paired_peers
            .iter()
            .filter(|p| p.revoked)
            .map(|p| p.host_id.as_str())
            .collect();

        let before = self.tabs.len();
        self.tabs.retain(|key| {
            if let Some(lid) = key.strip_prefix("local:") {
                local_ids.contains(lid)
            } else if let Some(rest) = key.strip_prefix("remote:")
                && let Some((hid, _)) = rest.split_once(':')
            {
                !revoked_hosts.contains(hid)
            } else {
                false
            }
        });
        if let Some(active) = self.active_tab.as_deref()
            && active != DRAFT_TAB_KEY
            && !self.tabs.iter().any(|k| k == active)
        {
            self.active_tab = self.tabs.first().cloned();
            return true;
        }
        self.tabs.len() != before
    }

    /// Opens or focuses `tab_key` in the tab strip (respecting [`MAX_SESSION_TABS`]).
    pub fn open_tab(&mut self, tab_key: impl Into<String>) {
        let key = tab_key.into();
        if key.is_empty() || key == DRAFT_TAB_KEY {
            return;
        }
        if !self.tabs.iter().any(|existing| existing == &key) {
            self.tabs.insert(0, key.clone());
            if self.tabs.len() > MAX_SESSION_TABS {
                self.tabs.truncate(MAX_SESSION_TABS);
            }
        }
        self.active_tab = Some(key);
    }

    /// Marks `tab_key` active if present (or opens it).
    pub fn set_active(&mut self, tab_key: &str) {
        if !self.tabs.iter().any(|k| k == tab_key) && tab_key != DRAFT_TAB_KEY {
            self.open_tab(tab_key.to_owned());
        } else {
            self.active_tab = Some(tab_key.to_owned());
        }
    }

    /// Closes `tab_key`, pushes it onto the bounded undo stack, and returns the next active tab.
    pub fn close_tab(&mut self, tab_key: &str) -> Option<String> {
        let pos = self.tabs.iter().position(|k| k == tab_key)?;
        let removed = self.tabs.remove(pos);
        self.closed_stack.retain(|k| k != &removed);
        self.closed_stack.push(removed);
        if self.closed_stack.len() > CLOSED_TABS_UNDO_CAP {
            let overflow = self.closed_stack.len() - CLOSED_TABS_UNDO_CAP;
            self.closed_stack.drain(0..overflow);
        }
        if self.active_tab.as_deref() == Some(tab_key) {
            let next = if pos < self.tabs.len() {
                self.tabs.get(pos).cloned()
            } else {
                self.tabs.last().cloned()
            };
            self.active_tab = next;
        }
        self.active_tab.clone()
    }

    /// Restores the most recently closed tab (`Ctrl+Shift+T`).
    pub fn reopen_last_closed(&mut self) -> Option<String> {
        let restored = self.closed_stack.pop()?;
        self.open_tab(restored.clone());
        Some(restored)
    }

    /// Cycles active tab forward (`reverse == false`) or backward (`reverse == true`).
    pub fn cycle_tab(&mut self, reverse: bool) -> Option<String> {
        if self.tabs.is_empty() {
            return None;
        }
        let next_idx = self
            .active_tab
            .as_deref()
            .and_then(|active| self.tabs.iter().position(|k| k == active))
            .map(|pos| {
                if reverse {
                    (pos + self.tabs.len() - 1) % self.tabs.len()
                } else {
                    (pos + 1) % self.tabs.len()
                }
            })
            .unwrap_or(0);
        let next = self.tabs.get(next_idx).cloned()?;
        self.active_tab = Some(next.clone());
        Some(next)
    }

    /// Jumps to 1-based tab shortcut index (`Ctrl+1..9`; `9` selects the last tab when `len > 9`).
    pub fn jump_to_shortcut(&mut self, one_based: usize) -> Option<String> {
        if self.tabs.is_empty() || one_based == 0 {
            return None;
        }
        let idx = if one_based == 9 {
            self.tabs.len().saturating_sub(1)
        } else {
            (one_based - 1).min(self.tabs.len().saturating_sub(1))
        };
        let next = self.tabs.get(idx).cloned()?;
        self.active_tab = Some(next.clone());
        Some(next)
    }

    /// Moves selection inside an open `ChildDropdown` by `delta` (`-1` for ↑, `+1` for ↓).
    pub fn step_child_dropdown(&mut self, delta: isize) -> Option<usize> {
        let Some(SessionTabMenuState::ChildDropdown {
            selected_idx,
            child_count,
            ..
        }) = self.menu.as_mut()
        else {
            return None;
        };
        if *child_count == 0 {
            return None;
        }
        let next = (*selected_idx as isize + delta).rem_euclid(*child_count as isize) as usize;
        *selected_idx = next;
        Some(next)
    }

    /// Dismisses any active session-tab dropdown/context menu.
    pub fn dismiss_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_tabs_cycle_jump_close_undo_and_dropdown_navigation() {
        let mut state = SessionTabsState::default();
        state.open_tab("local:t1");
        state.open_tab("local:t2");
        state.open_tab("local:t3");
        // Most recently opened is at index 0.
        assert_eq!(state.tabs, vec!["local:t3", "local:t2", "local:t1"]);
        assert_eq!(state.active_tab.as_deref(), Some("local:t3"));

        assert_eq!(state.cycle_tab(false).as_deref(), Some("local:t2"));
        assert_eq!(state.cycle_tab(true).as_deref(), Some("local:t3"));
        assert_eq!(state.jump_to_shortcut(3).as_deref(), Some("local:t1"));

        let next = state.close_tab("local:t1");
        assert_eq!(next.as_deref(), Some("local:t2"));
        assert_eq!(state.closed_stack, vec!["local:t1"]);

        let restored = state.reopen_last_closed();
        assert_eq!(restored.as_deref(), Some("local:t1"));
        assert_eq!(state.active_tab.as_deref(), Some("local:t1"));

        state.menu = Some(SessionTabMenuState::ChildDropdown {
            tab_key: "local:t1".to_owned(),
            anchor_x: 120.0,
            selected_idx: 0,
            child_count: 3,
        });
        assert_eq!(state.step_child_dropdown(-1), Some(2));
        assert_eq!(state.step_child_dropdown(1), Some(0));
        assert!(state.dismiss_menu());
    }
}
