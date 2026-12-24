//! Keyboard focus ring state tracking (`FocusRingRegistry`) and NSH focus-visible helpers (`V4-07`).

use std::cell::RefCell;
use std::collections::BTreeMap;

use nsh_core::platform::InputModality;
use nsh_core::prelude::*;

use super::tokens::NshTheme;

/// Stable key handle issued by [`FocusRingRegistry`] for keyboard-navigable controls.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FocusTarget {
    pub key: String,
    pub tab_index: usize,
}

/// Registry tracking keyboard-navigable focus targets and focus-visible ring state (`V4-07`).
///
/// Ensures focus rings appear cleanly during keyboard navigation (`Tab` / arrows / `Esc`)
/// without visually cluttering pointer clicks.
#[derive(Debug, Default)]
pub struct FocusRingRegistry {
    targets: RefCell<BTreeMap<String, usize>>,
    next_order: RefCell<usize>,
    active_key: RefCell<Option<String>>,
    keyboard_modality: RefCell<bool>,
}

impl FocusRingRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers (or retrieves) a stable keyboard focus target for `key`.
    pub fn register(&self, key: &str) -> FocusTarget {
        if let Some(&tab_index) = self.targets.borrow().get(key) {
            return FocusTarget {
                key: key.to_string(),
                tab_index,
            };
        }
        let mut next = self.next_order.borrow_mut();
        let tab_index = *next;
        *next = next.saturating_add(1);
        self.targets.borrow_mut().insert(key.to_string(), tab_index);
        FocusTarget {
            key: key.to_string(),
            tab_index,
        }
    }

    /// Records that `key` received focus under `modality`.
    pub fn on_focus(&self, key: &str, modality: InputModality) {
        let _ = self.register(key);
        *self.active_key.borrow_mut() = Some(key.to_string());
        *self.keyboard_modality.borrow_mut() = modality == InputModality::Keyboard;
    }

    /// Records that `key` lost focus (no-op if another target is currently focused).
    pub fn on_blur(&self, key: &str) -> bool {
        let mut active = self.active_key.borrow_mut();
        if active.as_deref() == Some(key) {
            *active = None;
            true
        } else {
            false
        }
    }

    /// Updates the last observed input modality (keyboard shows focus ring; pointer hides it).
    pub fn set_modality(&self, modality: InputModality) {
        *self.keyboard_modality.borrow_mut() = modality == InputModality::Keyboard;
    }

    /// Synchronizes modality from NSH's ambient `input_modality()` when inside a live NSH engine.
    pub fn sync_from_nsh_modality(&self) {
        if try_os().is_some()
            && let Some(modality) = input_modality()
        {
            self.set_modality(modality);
        }
    }

    /// Returns the currently focused key, if any.
    pub fn active_key(&self) -> Option<String> {
        self.active_key.borrow().clone()
    }

    /// Returns `true` when `key` is focused and should display a keyboard focus ring.
    pub fn is_focus_visible(&self, key: &str) -> bool {
        *self.keyboard_modality.borrow() && self.active_key.borrow().as_deref() == Some(key)
    }

    /// Returns all registered keys ordered by registration tab index.
    pub fn tab_order(&self) -> Vec<String> {
        let mut pairs: Vec<(usize, String)> = self
            .targets
            .borrow()
            .iter()
            .map(|(k, &idx)| (idx, k.clone()))
            .collect();
        pairs.sort_by_key(|(idx, _)| *idx);
        pairs.into_iter().map(|(_, k)| k).collect()
    }

    /// Removes all focus state (e.g. when resetting a modal or test harness).
    pub fn clear(&self) {
        self.targets.borrow_mut().clear();
        *self.next_order.borrow_mut() = 0;
        *self.active_key.borrow_mut() = None;
        *self.keyboard_modality.borrow_mut() = false;
    }
}

/// Attaches keyboard focusability and SchrodingerBox's restrained outer focus ring (`focus_visible`)
/// to any NSH interactive element (`V4-07`).
pub fn with_neutral_focus<T: Interactive + Styled>(el: T, theme: &NshTheme) -> T {
    let ring = theme.focus_ring_shadow();
    el.focusable(true).focus_visible(move |s| s.shadow([ring]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_ring_registry_tracks_stable_keys_and_keyboard_visibility() {
        let registry = FocusRingRegistry::new();
        let a = registry.register("nav-home");
        let b = registry.register("nav-settings");
        assert_eq!(registry.register("nav-home"), a);
        assert_eq!(registry.tab_order(), vec!["nav-home", "nav-settings"]);
        assert!(a.tab_index < b.tab_index);

        // Pointer focus suppresses visual focus ring.
        registry.on_focus("nav-home", InputModality::Pointer);
        assert_eq!(registry.active_key().as_deref(), Some("nav-home"));
        assert!(!registry.is_focus_visible("nav-home"));

        // Keyboard focus reveals focus ring strictly on the active control.
        registry.on_focus("nav-settings", InputModality::Keyboard);
        assert!(registry.is_focus_visible("nav-settings"));
        assert!(!registry.is_focus_visible("nav-home"));

        // Stale blur from previous control does not clear current focus.
        assert!(!registry.on_blur("nav-home"));
        assert!(registry.is_focus_visible("nav-settings"));

        // Blurring the active control clears focus ring.
        assert!(registry.on_blur("nav-settings"));
        assert!(!registry.is_focus_visible("nav-settings"));
        assert_eq!(registry.active_key(), None);
    }
}
