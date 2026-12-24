//! Per-row reactive slots created lazily under the app owner (`WO-200 §6.4`).
//!
//! Guarantees:
//! - Inactive or unvisited historical rows never pre-allocate permanent `RowSlot` owners.
//! - Every [`RowSlot`] owns its own [`Owner`] created via [`create_root`] on demand and calls
//!   [`Owner::dispose`] upon virtualization recycle, thread archive/close, or app shutdown.

use std::collections::{HashMap, HashSet};

use nsh_core::element::create_root;
use nsh_core::prelude::*;

/// Origin scope disambiguating local threads from identically named remote threads.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    Local,
    Remote { host: String },
}

/// Stable identity key for a single transcript row across local and remote sessions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowKey {
    pub origin: Origin,
    pub thread: String,
    pub item: String,
}

impl RowKey {
    pub fn local(thread: impl Into<String>, item: impl Into<String>) -> Self {
        Self {
            origin: Origin::Local,
            thread: thread.into(),
            item: item.into(),
        }
    }

    pub fn remote(
        host: impl Into<String>,
        thread: impl Into<String>,
        item: impl Into<String>,
    ) -> Self {
        Self {
            origin: Origin::Remote { host: host.into() },
            thread: thread.into(),
            item: item.into(),
        }
    }
}

/// Dynamically owned reactive revision counters for a single mounted transcript row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowSlot {
    pub owner: Owner,
    pub content_rev: Signal<u64>,
    pub meta_rev: Signal<u64>,
}

/// Manages lazy [`RowSlot`] instances and per-thread ordered row key lists.
pub struct RowStore {
    app_owner: Owner,
    slots: HashMap<RowKey, RowSlot>,
    thread_keys: HashMap<(Origin, String), (Owner, Signal<Vec<RowKey>>)>,
}

impl RowStore {
    /// Creates a new [`RowStore`] anchored under `app_owner`.
    pub fn new(app_owner: Owner) -> Self {
        Self {
            app_owner,
            slots: HashMap::new(),
            thread_keys: HashMap::new(),
        }
    }

    /// Returns the number of live [`RowSlot`] entries.
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Returns the number of live thread key list signals.
    pub fn thread_list_count(&self) -> usize {
        self.thread_keys.len()
    }

    /// Returns an existing [`RowSlot`] without creating one.
    pub fn get_slot(&self, key: &RowKey) -> Option<RowSlot> {
        self.slots.get(key).copied()
    }

    /// Retrieves or lazily creates a [`RowSlot`] under its own child root [`Owner`].
    pub fn ensure_slot(&mut self, key: RowKey) -> RowSlot {
        if let Some(existing) = self.slots.get(&key) {
            return *existing;
        }
        let slot = self.app_owner.run(|| {
            let (owner, (content_rev, meta_rev)) = create_root(|| (signal(0u64), signal(0u64)));
            RowSlot {
                owner,
                content_rev,
                meta_rev,
            }
        });
        self.slots.insert(key, slot);
        slot
    }

    /// Increments only `key`'s `content_rev`, leaving all other rows and thread lists untouched.
    pub fn bump_content(&mut self, key: RowKey) -> u64 {
        let slot = self.ensure_slot(key);
        let next = slot.content_rev.get_untracked().saturating_add(1);
        slot.content_rev.set(next);
        next
    }

    /// Increments only `key`'s `meta_rev` (e.g. tool expansion, status, or annotation metadata).
    pub fn bump_meta(&mut self, key: RowKey) -> u64 {
        let slot = self.ensure_slot(key);
        let next = slot.meta_rev.get_untracked().saturating_add(1);
        slot.meta_rev.set(next);
        next
    }

    /// Returns or creates the ordered [`RowKey`] list signal for `(origin, thread)`.
    pub fn ensure_thread_keys_signal(
        &mut self,
        origin: Origin,
        thread: String,
    ) -> Signal<Vec<RowKey>> {
        let map_key = (origin, thread);
        if let Some((_, sig)) = self.thread_keys.get(&map_key) {
            return *sig;
        }
        let entry = self
            .app_owner
            .run(|| create_root(|| signal(Vec::<RowKey>::new())));
        let sig = entry.1;
        self.thread_keys.insert(map_key, entry);
        sig
    }

    /// Synchronizes the ordered row list for `(origin, thread)`, notifying only when the key
    /// sequence actually changes and disposing any evicted row slots for that thread.
    ///
    /// Per `WO-200 §6.4`: does **not** eagerly create `RowSlot` owners for unvisited historical
    /// rows; slots are created lazily when mounted or updated via [`Self::ensure_slot`] /
    /// [`Self::bump_content`] / [`Self::bump_meta`].
    pub fn sync_thread_keys(&mut self, origin: Origin, thread: String, next_keys: Vec<RowKey>) {
        let next_set: HashSet<&RowKey> = next_keys.iter().collect();
        let stale: Vec<RowKey> = self
            .slots
            .keys()
            .filter(|k| k.origin == origin && k.thread == thread && !next_set.contains(*k))
            .cloned()
            .collect();
        for key in stale {
            let _ = self.dispose_row(&key);
        }

        let sig = self.ensure_thread_keys_signal(origin, thread);
        let unchanged = sig.with_untracked(|current| *current == next_keys);
        if !unchanged {
            sig.set(next_keys);
        }
    }

    /// Disposes a single recycled row slot and releases its reactive signals.
    pub fn dispose_row(&mut self, key: &RowKey) -> bool {
        if let Some(slot) = self.slots.remove(key) {
            slot.owner.dispose();
            true
        } else {
            false
        }
    }

    /// Disposes all row slots and the ordered key signal belonging to `(origin, thread)`.
    pub fn dispose_thread(&mut self, origin: &Origin, thread: &str) -> usize {
        let doomed: Vec<RowKey> = self
            .slots
            .keys()
            .filter(|k| &k.origin == origin && k.thread == thread)
            .cloned()
            .collect();
        let count = doomed.len();
        for key in doomed {
            let _ = self.dispose_row(&key);
        }
        if let Some((owner, _)) = self
            .thread_keys
            .remove(&(origin.clone(), thread.to_string()))
        {
            owner.dispose();
        }
        count
    }

    /// Disposes every remaining dynamic slot and thread key list (called on app root cleanup).
    pub fn dispose_all(&mut self) {
        for (_, slot) in self.slots.drain() {
            slot.owner.dispose();
        }
        for (_, (owner, _)) in self.thread_keys.drain() {
            owner.dispose();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use nsh_core::element::reactive::Runtime;

    use super::*;

    #[test]
    fn row_slot_dynamic_lifecycle_and_single_row_locality() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (app_owner, ()) = create_root(|| {});

        let mut rows = RowStore::new(app_owner);
        let key_a = RowKey::local("thr-1", "msg-1");
        let key_b = RowKey::local("thr-1", "msg-2");
        let key_remote = RowKey::remote("host-b", "thr-1", "msg-1");

        // Syncing thread keys must NOT eagerly allocate RowSlot owners for unvisited rows.
        rows.sync_thread_keys(
            Origin::Local,
            "thr-1".to_owned(),
            vec![key_a.clone(), key_b.clone()],
        );
        assert_eq!(rows.slot_count(), 0);

        let slot_a = rows.ensure_slot(key_a.clone());
        let slot_b = rows.ensure_slot(key_b.clone());
        let slot_remote = rows.ensure_slot(key_remote.clone());
        assert_eq!(rows.slot_count(), 3);

        let a_hits = Rc::new(Cell::new(0usize));
        let b_hits = Rc::new(Cell::new(0usize));
        let remote_hits = Rc::new(Cell::new(0usize));

        let (eff_owner, ()) = create_root(|| {
            let a_hits_c = Rc::clone(&a_hits);
            effect(move || {
                let _ = slot_a.content_rev.get();
                a_hits_c.set(a_hits_c.get() + 1);
            });
            let b_hits_c = Rc::clone(&b_hits);
            effect(move || {
                let _ = slot_b.content_rev.get();
                b_hits_c.set(b_hits_c.get() + 1);
            });
            let r_hits_c = Rc::clone(&remote_hits);
            effect(move || {
                let _ = slot_remote.content_rev.get();
                r_hits_c.set(r_hits_c.get() + 1);
            });
        });

        assert_eq!(a_hits.get(), 1);
        assert_eq!(b_hits.get(), 1);
        assert_eq!(remote_hits.get(), 1);

        // Streaming token update to local `msg-1` only triggers `slot_a`.
        assert_eq!(rows.bump_content(key_a.clone()), 1);
        assert_eq!(rows.bump_content(key_a.clone()), 2);
        assert_eq!(a_hits.get(), 3);
        assert_eq!(b_hits.get(), 1);
        assert_eq!(remote_hits.get(), 1);

        // Disposing `key_a` disposes its owner and marks its signals dead (zero leaks).
        assert!(rows.dispose_row(&key_a));
        assert_eq!(rows.slot_count(), 2);
        assert_eq!(slot_a.content_rev.try_get(), None);
        assert_eq!(slot_b.content_rev.try_get(), Some(0));

        // Disposing the local thread leaves identically named remote thread untouched.
        assert_eq!(rows.dispose_thread(&Origin::Local, "thr-1"), 1);
        assert_eq!(rows.slot_count(), 1);
        assert_eq!(slot_b.content_rev.try_get(), None);
        assert_eq!(slot_remote.content_rev.try_get(), Some(0));

        rows.dispose_all();
        assert_eq!(rows.slot_count(), 0);
        assert_eq!(slot_remote.content_rev.try_get(), None);

        eff_owner.dispose();
        app_owner.dispose();
    }
}
