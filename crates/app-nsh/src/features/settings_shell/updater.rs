//! In-app update check, SHA-256 verified download, and installer launch state machine (`WO-214`).
//!
//! Strictly reads the compile-time `SB_APP_VERSION` injected by `crates/app-nsh/build.rs`
//! (never hardcoding an old version string) and synchronizes the topbar update availability pill
//! via `UiStore::signals.update_pill_label`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use nsh_core::element::try_os;
use nsh_core::prelude::*;
use workbench_core::updater::{
    UpdateCheckOutcome, UpdateInstallAction, UpdateReleaseInfo, check_latest_release,
    download_and_verify_release, launch_downloaded_update,
};

use crate::contracts::{FeatureCtx, UiIntent};
use crate::store::UiStore;

/// Authoritative application version compiled in by `crates/app-nsh/build.rs`.
pub fn current_app_version() -> &'static str {
    env!("SB_APP_VERSION")
}

/// Finite state machine for checking, verifying, downloading, and installing updates.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AppUpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate {
        latest: String,
    },
    Available {
        release: UpdateReleaseInfo,
    },
    Downloading {
        release: UpdateReleaseInfo,
    },
    ReadyToOpen {
        release: UpdateReleaseInfo,
        file_path: PathBuf,
        instruction: String,
    },
    Installing {
        release: UpdateReleaseInfo,
    },
    Failed {
        message: String,
        retry_release: Option<UpdateReleaseInfo>,
    },
}

impl AppUpdateStatus {
    /// Returns whether a new check (`silent` = startup auto-check vs manual click) may start.
    /// Ensures in-flight checks/downloads/installs are never duplicated and startup silent checks
    /// never overwrite manual work.
    pub fn can_check(&self, silent: bool) -> bool {
        match self {
            Self::Idle => true,
            Self::Checking | Self::Downloading { .. } | Self::Installing { .. } => false,
            _ => !silent,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Installing { .. }
        )
    }
}

/// Validates whether `release` satisfies in-app verified installation requirements:
/// both a matching platform package and `SHA256SUMS.txt` checksum manifest must exist.
pub fn download_issue(release: &UpdateReleaseInfo) -> Option<&'static str> {
    if release.target_asset.is_none() {
        Some("此版本暂未提供适用于当前系统的更新包。")
    } else if release.checksums_asset.is_none() {
        Some("发布页缺少 SHA256SUMS.txt，暂时无法校验更新包。请稍后重新检查。")
    } else {
        None
    }
}

/// Pure status transition mapping a release-check result into [`AppUpdateStatus`].
/// Only silent startup checks suppress network errors back to `Idle`.
pub fn check_status(result: Result<UpdateCheckOutcome, String>, silent: bool) -> AppUpdateStatus {
    match result {
        Ok(UpdateCheckOutcome::UpToDate { latest, .. }) => AppUpdateStatus::UpToDate { latest },
        Ok(UpdateCheckOutcome::UpdateAvailable { release, .. }) => {
            AppUpdateStatus::Available { release }
        }
        Err(_) if silent => AppUpdateStatus::Idle,
        Err(message) => AppUpdateStatus::Failed {
            message,
            retry_release: None,
        },
    }
}

/// Pure status transition mapping a download+launch result into [`AppUpdateStatus`].
pub fn install_status(
    release: UpdateReleaseInfo,
    result: Result<UpdateInstallAction, String>,
) -> AppUpdateStatus {
    match result {
        Ok(UpdateInstallAction::LaunchedInstallerAndShouldExit { .. }) => {
            AppUpdateStatus::Installing { release }
        }
        Ok(UpdateInstallAction::OpenedDownloadFolder {
            file_path,
            instruction,
        }) => AppUpdateStatus::ReadyToOpen {
            release,
            file_path,
            instruction,
        },
        Err(message) => AppUpdateStatus::Failed {
            message,
            retry_release: Some(release),
        },
    }
}

/// Summarizes Markdown release notes to at most `max_lines` non-empty lines, each <= 120 chars.
pub fn summarize_release_notes(body: &str, max_lines: usize) -> String {
    body.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(max_lines)
        .map(|line| {
            let mut chars = line.chars();
            let mut text: String = chars.by_ref().take(120).collect();
            if chars.next().is_some() {
                text.pop();
                text.push('…');
            }
            text
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Formats the optional topbar update availability pill label.
pub fn format_update_pill_label(status: &AppUpdateStatus) -> Option<String> {
    match status {
        AppUpdateStatus::Available { release } | AppUpdateStatus::ReadyToOpen { release, .. } => {
            Some(format!(
                "更新 v{}",
                release.tag_name.trim_start_matches('v')
            ))
        }
        _ => None,
    }
}

/// Reactive holder for the application updater state.
pub struct AppUpdaterState {
    status: RefCell<AppUpdateStatus>,
    rev: Signal<u64>,
}

impl AppUpdaterState {
    pub fn new() -> Self {
        Self {
            status: RefCell::new(AppUpdateStatus::Idle),
            rev: signal(0),
        }
    }

    pub fn rev(&self) -> u64 {
        self.rev.get()
    }

    pub fn status(&self) -> AppUpdateStatus {
        self.status.borrow().clone()
    }

    /// Updates the status and synchronizes the topbar update pill in `ui`.
    pub fn set_status(&self, ui: &UiStore, next: AppUpdateStatus) {
        let pill = format_update_pill_label(&next);
        *self.status.borrow_mut() = next;
        let next_rev = self.rev.get_untracked().wrapping_add(1);
        batch(|| {
            self.rev.set(next_rev);
            if ui.signals.update_pill_label.get_untracked() != pill {
                ui.signals.update_pill_label.set(pill);
            }
        });
    }

    /// Runs an asynchronous GitHub Release check off the UI thread using `current_app_version()`.
    pub fn trigger_check(
        &self,
        state_holder: Rc<super::state::SettingsShellState>,
        ui: Rc<UiStore>,
        silent: bool,
    ) {
        if !self.status.borrow().can_check(silent) {
            return;
        }
        self.set_status(&ui, AppUpdateStatus::Checking);
        if try_os().is_none() {
            return;
        }
        spawn(async move {
            let version = current_app_version().to_owned();
            let (tx, rx) = flume::bounded(1);
            std::thread::spawn(move || {
                let _ = tx.send(check_latest_release(&version));
            });
            let result = match rx.recv_async().await {
                Ok(res) => res,
                Err(_) => Err("后台检查更新线程意外中止".to_owned()),
            };
            let next = check_status(result, silent);
            state_holder.updater.set_status(&ui, next);
            state_holder.bump();
        });
    }

    /// Downloads, verifies SHA-256 checksums, and launches the update installer off the UI thread.
    /// When the platform installer starts and requires app shutdown, dispatches `UiIntent::ExplicitQuit`.
    pub fn trigger_download_and_install(
        &self,
        state_holder: Rc<super::state::SettingsShellState>,
        cx: FeatureCtx,
    ) {
        let release = match &*self.status.borrow() {
            AppUpdateStatus::Available { release }
            | AppUpdateStatus::Failed {
                retry_release: Some(release),
                ..
            } if download_issue(release).is_none() => release.clone(),
            _ => return,
        };
        self.set_status(
            &cx.store,
            AppUpdateStatus::Downloading {
                release: release.clone(),
            },
        );
        if try_os().is_none() {
            return;
        }
        spawn(async move {
            let rel_bg = release.clone();
            let (tx, rx) = flume::bounded(1);
            std::thread::spawn(move || {
                let dest_dir = std::env::temp_dir().join("schrodingerbox-updates");
                let res = download_and_verify_release(&rel_bg, &dest_dir).and_then(|file_path| {
                    launch_downloaded_update(&file_path, rel_bg.is_installer)
                });
                let _ = tx.send(res);
            });
            let result = match rx.recv_async().await {
                Ok(res) => res,
                Err(_) => Err("后台下载更新线程意外中止".to_owned()),
            };
            let next = install_status(release, result);
            let should_quit = matches!(next, AppUpdateStatus::Installing { .. });
            state_holder.updater.set_status(&cx.store, next);
            state_holder.bump();
            if should_quit {
                cx.dispatch(UiIntent::ExplicitQuit);
            }
        });
    }
}

impl Default for AppUpdaterState {
    fn default() -> Self {
        Self::new()
    }
}
