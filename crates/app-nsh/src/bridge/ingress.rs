//! Single-consumer Core ingress and startup handshake sequence (`WO-200 §6.1–§6.2`).
//!
//! Guarantees that `CoreHandle::subscribe_events(DEFAULT_EVENT_CHANNEL_CAPACITY)` is established
//! **before** any initial commands (`SetWatchdogConfig`, optional `StopPeerServer`,
//! `LoadInitialState`, `HydratePinnedThreads`) are dispatched.

use std::sync::Arc;
use std::time::Duration;

use workbench_core::command::{
    CoreHandle, DEFAULT_EVENT_CHANNEL_CAPACITY, SequencedEvent, UiCommand,
};
use workbench_core::control::EventSubscription;
use workbench_core::model::DEFAULT_THREAD_SEARCH_PAGE_SIZE;

use crate::theme::UiPreferences;

/// One-shot watchdog timeout awaiting `CoreEvent::InitialStateLoaded` at startup (`F4`).
pub const INITIAL_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(6);

/// Single-use ownership handoff carrying the live [`CoreHandle`] and its sole UI
/// [`EventSubscription`] created immediately after `CoreRuntime::spawn_file`.
pub struct CoreIngress {
    pub handle: Arc<CoreHandle>,
    pub events: EventSubscription<SequencedEvent>,
}

impl CoreIngress {
    /// Creates the single explicit UI event subscription on `handle` using
    /// [`DEFAULT_EVENT_CHANNEL_CAPACITY`].
    pub fn subscribe(handle: Arc<CoreHandle>) -> Self {
        let events = handle.subscribe_events(DEFAULT_EVENT_CHANNEL_CAPACITY);
        Self { handle, events }
    }

    /// Creates an explicit UI event subscription with a custom bounded capacity (used by
    /// fault-injection tests triggering deterministic `Lagged` recovery).
    pub fn subscribe_with_capacity(handle: Arc<CoreHandle>, capacity: usize) -> Self {
        let events = handle.subscribe_events(capacity);
        Self { handle, events }
    }
}

/// Extracts local thread IDs that must be hydrated across page boundaries from persisted
/// `pinned_threads` and `session_tabs`.
pub fn collect_local_hydration_ids(prefs: &UiPreferences) -> Vec<String> {
    let mut ids = Vec::new();
    for key in prefs.pinned_threads.iter().chain(prefs.session_tabs.iter()) {
        if let Some(local_id) = key.strip_prefix("local:")
            && !local_id.is_empty()
            && !ids.iter().any(|existing| existing == local_id)
        {
            ids.push(local_id.to_owned());
        }
    }
    ids
}

/// Builds the ordered startup handshake command sequence dispatched right after the UI
/// event subscription is active (`WO-200 §6.2`, resolves `R-201` P2-6).
pub fn build_startup_commands(prefs: &UiPreferences) -> Vec<UiCommand> {
    let mut cmds = Vec::with_capacity(4);
    cmds.push(UiCommand::SetWatchdogConfig {
        config: prefs.watchdog_config(),
    });
    if !prefs.remote_access_enabled {
        cmds.push(UiCommand::StopPeerServer);
    }
    cmds.push(UiCommand::LoadInitialState {
        thread_page_size: DEFAULT_THREAD_SEARCH_PAGE_SIZE,
    });
    let hydrate_ids = collect_local_hydration_ids(prefs);
    if !hydrate_ids.is_empty() {
        cmds.push(UiCommand::HydratePinnedThreads {
            thread_ids: hydrate_ids,
        });
    }
    cmds
}

/// Builds the full live-boot startup command sequence aligned with GPUI `crates/app/src/layout/mod.rs:1561-1594`
/// (`R2-06`): syncs configured harness defaults, loads initial state & hydrated tabs/pins,
/// loads archived thread metadata, and requests initial memory telemetry unless polling is disabled.
pub fn build_startup_commands_with_options(
    prefs: &UiPreferences,
    automation_disable_polling: bool,
) -> Vec<UiCommand> {
    let mut cmds = Vec::with_capacity(7);
    let harness_defaults = prefs.to_core_harness_defaults();
    if !harness_defaults.is_empty() {
        cmds.push(UiCommand::SyncAllHarnessDefaults {
            defaults: harness_defaults,
        });
    }
    cmds.extend(build_startup_commands(prefs));
    cmds.push(UiCommand::ListArchivedThreads);
    if !automation_disable_polling {
        cmds.push(UiCommand::SampleMemoryTelemetry);
    }
    cmds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_commands_include_watchdog_peer_stop_initial_state_and_hydration() {
        let mut prefs = UiPreferences::default();
        prefs.remote_access_enabled = false;
        prefs.pinned_threads.insert("local:thr-pin-1".to_owned());
        prefs
            .pinned_threads
            .insert("remote:host-1:thr-r".to_owned());
        prefs.session_tabs.push("local:thr-tab-2".to_owned());
        prefs.session_tabs.push("local:thr-pin-1".to_owned());

        let cmds = build_startup_commands(&prefs);
        assert_eq!(cmds.len(), 4);
        assert!(matches!(cmds[0], UiCommand::SetWatchdogConfig { .. }));
        assert!(matches!(cmds[1], UiCommand::StopPeerServer));
        assert!(matches!(cmds[2], UiCommand::LoadInitialState { .. }));
        match &cmds[3] {
            UiCommand::HydratePinnedThreads { thread_ids } => {
                assert_eq!(
                    thread_ids,
                    &vec!["thr-pin-1".to_owned(), "thr-tab-2".to_owned()]
                );
            }
            other => panic!("expected HydratePinnedThreads, got {other:?}"),
        }
    }
}
