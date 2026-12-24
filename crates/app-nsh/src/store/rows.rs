//! Per-row reactive slots created lazily under the app owner (`WO-200 §6.4`, `F5`).
//!
//! Guarantees:
//! - Inactive or unvisited historical rows NEVER pre-allocate permanent `RowSlot` owners.
//! - `bump_content` / `bump_meta` only update **already-mounted** slots (never fabricating new
//!   `create_root` owners for unvisited historical rows).
//! - Every [`RowSlot`] owns its own [`Owner`] created via [`create_root`] on demand and calls
//!   [`Owner::dispose`] upon virtualization recycle, thread eviction/archive/close, or shutdown.
//! - Actively streaming rows and active reveal/navigation anchors can be protected from eviction.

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
    protected_keys: HashSet<RowKey>,
    thread_keys: HashMap<(Origin, String), (Owner, Signal<Vec<RowKey>>)>,
}

impl RowStore {
    /// Creates a new [`RowStore`] anchored under `app_owner`.
    pub fn new(app_owner: Owner) -> Self {
        Self {
            app_owner,
            slots: HashMap::new(),
            protected_keys: HashSet::new(),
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

    /// Marks `key` as protected (e.g. actively streaming row or active anchor) so thread-eviction
    /// sweeps never prematurely dispose its slot.
    pub fn protect_row(&mut self, key: RowKey) {
        self.protected_keys.insert(key);
    }

    /// Removes eviction protection for `key`.
    pub fn unprotect_row(&mut self, key: &RowKey) {
        self.protected_keys.remove(key);
    }

    /// Retrieves or lazily creates a [`RowSlot`] under its own child root [`Owner`].
    /// Call ONLY when a view actually mounts the row (or explicitly pins a streaming/anchor row).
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

    /// Increments `key`'s `content_rev` ONLY if `key` currently has a mounted slot (`F5`: never
    /// creates `create_root` slots for unvisited historical rows).
    pub fn bump_content(&mut self, key: &RowKey) -> Option<u64> {
        let slot = *self.slots.get(key)?;
        let next = slot.content_rev.get_untracked().saturating_add(1);
        slot.content_rev.set(next);
        Some(next)
    }

    /// Increments `key`'s `meta_rev` ONLY if `key` currently has a mounted slot (`F5`).
    pub fn bump_meta(&mut self, key: &RowKey) -> Option<u64> {
        let slot = *self.slots.get(key)?;
        let next = slot.meta_rev.get_untracked().saturating_add(1);
        slot.meta_rev.set(next);
        Some(next)
    }

    /// Refreshes both `content_rev` and `meta_rev` for every **already-mounted** slot belonging
    /// to `(origin, thread)` (used on same-key authoritative page replacement, `F5`).
    pub fn bump_mounted_thread_rows(&mut self, origin: &Origin, thread: &str) -> usize {
        let mut bumped = 0usize;
        for (key, slot) in &self.slots {
            if &key.origin == origin && key.thread == thread {
                let next_c = slot.content_rev.get_untracked().saturating_add(1);
                let next_m = slot.meta_rev.get_untracked().saturating_add(1);
                slot.content_rev.set(next_c);
                slot.meta_rev.set(next_m);
                bumped += 1;
            }
        }
        bumped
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
    pub fn sync_thread_keys(&mut self, origin: Origin, thread: String, next_keys: Vec<RowKey>) {
        let next_set: HashSet<&RowKey> = next_keys.iter().collect();
        let stale: Vec<RowKey> = self
            .slots
            .keys()
            .filter(|k| {
                k.origin == origin
                    && k.thread == thread
                    && !next_set.contains(*k)
                    && !self.protected_keys.contains(*k)
            })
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

    /// Disposes all non-protected row slots and thread key lists whose `(origin, thread)` is no
    /// longer resident in `WorkbenchStore` (bounding memory across repeated thread switches, `F5`).
    pub fn evict_threads_not_in(&mut self, resident: &HashSet<(Origin, String)>) -> usize {
        let stale_keys: Vec<RowKey> = self
            .slots
            .keys()
            .filter(|k| {
                !resident.contains(&(k.origin.clone(), k.thread.clone()))
                    && !self.protected_keys.contains(*k)
            })
            .cloned()
            .collect();
        let mut disposed = 0usize;
        for key in stale_keys {
            if self.dispose_row(&key) {
                disposed += 1;
            }
        }

        let stale_threads: Vec<(Origin, String)> = self
            .thread_keys
            .keys()
            .filter(|pair| {
                !resident.contains(*pair)
                    && !self
                        .protected_keys
                        .iter()
                        .any(|pk| pk.origin == pair.0 && pk.thread == pair.1)
            })
            .cloned()
            .collect();
        for pair in stale_threads {
            if let Some((owner, _)) = self.thread_keys.remove(&pair) {
                owner.dispose();
            }
        }
        disposed
    }

    /// Disposes a single recycled row slot and releases its reactive signals.
    pub fn dispose_row(&mut self, key: &RowKey) -> bool {
        self.protected_keys.remove(key);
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
        self.protected_keys
            .retain(|k| !(&k.origin == origin && k.thread == thread));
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
        self.protected_keys.clear();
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
        let key_unvisited = RowKey::local("thr-1", "msg-old");
        let key_remote = RowKey::remote("host-b", "thr-1", "msg-1");

        // Syncing thread keys must NOT eagerly allocate RowSlot owners for unvisited rows.
        rows.sync_thread_keys(
            Origin::Local,
            "thr-1".to_owned(),
            vec![key_a.clone(), key_b.clone(), key_unvisited.clone()],
        );
        assert_eq!(rows.slot_count(), 0);

        // Bumping an unvisited row MUST NOT lazily create a permanent RowSlot (`F5`).
        assert_eq!(rows.bump_content(&key_unvisited), None);
        assert_eq!(rows.bump_meta(&key_unvisited), None);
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
        assert_eq!(rows.bump_content(&key_a), Some(1));
        assert_eq!(rows.bump_content(&key_a), Some(2));
        assert_eq!(a_hits.get(), 3);
        assert_eq!(b_hits.get(), 1);
        assert_eq!(remote_hits.get(), 1);

        // Protected row survives non-resident thread eviction while unprotected rows are recycled.
        rows.protect_row(key_remote.clone());
        let mut resident = HashSet::new();
        resident.insert((Origin::Local, "thr-1".to_owned()));
        assert_eq!(rows.evict_threads_not_in(&resident), 0);
        assert_eq!(slot_remote.content_rev.try_get(), Some(0));

        rows.unprotect_row(&key_remote);
        assert_eq!(rows.evict_threads_not_in(&resident), 1);
        assert_eq!(slot_remote.content_rev.try_get(), None);

        // Disposing `key_a` disposes its owner and marks its signals dead (zero leaks).
        assert!(rows.dispose_row(&key_a));
        assert_eq!(rows.slot_count(), 1);
        assert_eq!(slot_a.content_rev.try_get(), None);
        assert_eq!(slot_b.content_rev.try_get(), Some(0));

        rows.dispose_all();
        assert_eq!(rows.slot_count(), 0);
        assert_eq!(slot_b.content_rev.try_get(), None);

        eff_owner.dispose();
        app_owner.dispose();
    }
}
