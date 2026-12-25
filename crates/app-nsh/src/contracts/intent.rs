//! Strongly typed cross-domain UI intents (`WO-200 §6.5`, `F2`, `F4`, `F5`, `F6`, `F7`).
//!
//! Feature views never mutate [`crate::store::UiStore`]'s underlying `WorkbenchStore`
//! directly; they emit a [`UiIntent`] routed exclusively through `205`'s single
//! reducer/dispatcher pipeline (with optional Stage 2 custom handlers registered via
//! [`super::ports::IntentHandlerRegistry`]).

use workbench_core::command::UiCommand;
use workbench_core::model::{
    DraftAnnotation, FilePathAttachment, HarnessKind, ImageAttachment, QuestionPromptAnswer,
    ThinkingLevel, ThreadReference,
};
use workbench_core::theme::ThemeMode;

use crate::theme::{
    CodeFontSize, DefaultApprovalMode, MotionPreference, NewSessionModelPolicy, ProseFontSize,
    SessionNavMode, UiDensity, UiPreferences,
};
use crate::window::SettingsSection;

use super::ports::RightPanelRoute;

/// Prefix embedded into queued submission `draft_key`s so queue receipts never clear newer user
/// edits in the live composer draft (`F2`, parity with `crates/app/src/layout/compose.rs`).
pub const QUEUED_SUBMIT_ORIGIN_PREFIX: &str = "__queued__:";

/// Distinguishes direct interactive submits from queued follow-up dequeues and active-turn steers (`F2`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DraftSubmitSource {
    /// Immediate user send from the live composer; matching receipt clears the draft version.
    #[default]
    Direct,
    /// Dequeued from the composer's local pending-message queue; receipt must NEVER wipe newer edits.
    Queued { queue_item_id: String },
    /// Steer sent into an actively running turn.
    Steer,
}

impl DraftSubmitSource {
    /// Returns the effective `draft_key` forwarded to `CoreRuntime` so receipts distinguish queued
    /// submissions from live interactive submits.
    pub fn effective_draft_key(&self, base_draft_key: &str) -> String {
        match self {
            Self::Direct => base_draft_key.to_owned(),
            Self::Queued { queue_item_id } => {
                format!("{QUEUED_SUBMIT_ORIGIN_PREFIX}{queue_item_id}:{base_draft_key}")
            }
            Self::Steer => base_draft_key.to_owned(),
        }
    }

    pub const fn is_queued(&self) -> bool {
        matches!(self, Self::Queued { .. })
    }
}

/// Explicit draft mutation target distinguishing "current active composer owner" from an
/// explicit local blank new-thread draft (`""` in `DraftPayload::draft_key`, `None` in
/// `WorkbenchStore`) (`R2-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftTarget {
    /// Resolve to the currently active composer owner (`model.active_composer_draft_key()`).
    Current,
    /// Explicitly target the local blank new-thread draft (`None` in `WorkbenchStore`);
    /// NEVER falls back to `active_thread_id` even if the user switched threads.
    LocalNewThread,
    /// Explicitly target a named draft owner key (`thread_id`, `remote::<host>::<tid>`, or
    /// `remote_new::<host>::<shared_workspace_id>`).
    Thread(String),
}

impl DraftTarget {
    /// Maps an optional wire/intent `target_owner` string to an explicit [`DraftTarget`]:
    /// - `None` => [`Self::Current`]
    /// - `Some("")` => [`Self::LocalNewThread`] (never falls back to active thread!)
    /// - `Some(non_empty)` => [`Self::Thread`]
    pub fn from_target_owner(target_owner: Option<&str>) -> Self {
        match target_owner {
            None => Self::Current,
            Some("") => Self::LocalNewThread,
            Some(owner) => Self::Thread(owner.to_owned()),
        }
    }

    /// Converts this target back into the `target_owner` representation used by [`UiIntent::MutateDraft`].
    pub fn into_target_owner(self) -> Option<String> {
        match self {
            Self::Current => None,
            Self::LocalNewThread => Some(String::new()),
            Self::Thread(owner) => Some(owner),
        }
    }
}

/// Typed single-writer composer draft mutations routed exclusively through `205` (`F2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftMutation {
    SetText(String),
    AttachReference(ThreadReference),
    RemoveReference(String),
    UpsertAnnotation(DraftAnnotation),
    UpdateAnnotationNote { annotation_id: String, note: String },
    RemoveAnnotation(String),
    AttachImage(ImageAttachment),
    RemoveImage(String),
    AttachFile(FilePathAttachment),
    RemoveFile(String),
    ClearIfVersionMatches { expected_version: u64 },
}

/// Structured result recorded in `UiStore` after applying a [`DraftMutation`] (`F2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftMutationResult {
    pub draft_key: String,
    pub version: u64,
    pub applied: bool,
    pub error: Option<String>,
}

/// Structured payload for submitting, queueing, or steering a composer draft (`F2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendDraftPayload {
    pub workspace_id: String,
    pub thread_id: Option<String>,
    pub remote_host_id: Option<String>,
    pub remote_shared_workspace_id: Option<String>,
    pub content: String,
    pub harness: HarnessKind,
    pub model_id: Option<String>,
    pub thinking_level: Option<ThinkingLevel>,
    pub references: Vec<ThreadReference>,
    pub annotations: Vec<DraftAnnotation>,
    pub images: Vec<ImageAttachment>,
    pub files: Vec<FilePathAttachment>,
    pub request_next_prompts: bool,
    pub draft_key: String,
    pub draft_version: u64,
    pub submit_source: DraftSubmitSource,
}

/// Identifies which UI surface initiated a `SearchThreads` request (`F4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchConsumer {
    Sidebar,
    Palette,
}

/// Identifies which UI surface initiated a transcript page load (`F4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageConsumer {
    Transcript,
    LibraryInspector,
}

/// User approval action for local or remote pending approval cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalDecision {
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub thread_id: String,
    pub interaction_id: String,
    pub approved: bool,
    pub for_session: bool,
    pub note: Option<String>,
}

/// User answer payload for single-question or multi-question interactive cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionSubmission {
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub thread_id: String,
    pub interaction_id: String,
    pub selected_options: Vec<String>,
    pub free_text: Option<String>,
    pub multi_answers: Vec<QuestionPromptAnswer>,
    pub cancelled: bool,
}

/// Payload for editing a prior user message and rerunning from that turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackEditPayload {
    pub thread_id: String,
    pub item_id: String,
    pub new_content: String,
}

/// Complete reveal-annotation request retained in `UiStore` for `210` to consume (`P1-8`, `F5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevealAnnotationRequest {
    pub request_id: u64,
    pub host_id: Option<String>,
    pub thread_id: String,
    pub item_id: String,
    pub annotation_id: String,
}

/// Field-level UI preference patch merged onto the latest authoritative [`UiPreferences`] (`F6`).
///
/// Prevents a stale Settings form snapshot from clobbering concurrent main-window mutations to
/// open session tabs, unread badges, pinned items, or panel widths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiPreferencePatch {
    ProseFontSize(ProseFontSize),
    ProseFontSizePxX10(Option<u16>),
    CodeFontSize(CodeFontSize),
    CodeFontSizePxX10(Option<u16>),
    Density(UiDensity),
    Motion(MotionPreference),
    HumorousProcessCopy(bool),
    PromptPredictionEnabled(bool),
    AutoCheckUpdates(bool),
    WatchdogConfig {
        timeout_secs: Option<u64>,
        judge_harness: Option<String>,
        judge_model: Option<String>,
        auto_wake_parent: bool,
    },
    DefaultHarness(HarnessKind),
    DefaultApprovalMode(DefaultApprovalMode),
    HarnessBinaryOverride {
        harness: HarnessKind,
        path: Option<String>,
    },
    NewSessionModelPolicy(NewSessionModelPolicy),
    ManualDefaultModel {
        harness: HarnessKind,
        model_id: Option<String>,
    },
    DefaultThinkingLevel {
        harness: HarnessKind,
        level: Option<ThinkingLevel>,
    },
    SessionNavMode(SessionNavMode),
    RemoteAccessEnabled(bool),
    PeerShareChannel(String),
    CustomPublicAddr(Option<String>),
    TogglePinnedThread(String),
    SetPinnedThread {
        key: String,
        pinned: bool,
    },
    ToggleDetachedThread(String),
    SetHiddenWorkspace {
        workspace_id: String,
        hidden: bool,
    },
    SidebarWidth(Option<u32>),
    MainContentWidth(Option<u32>),
}

/// Explicit overlay/menu target closed by the Esc stack or outside click (`P1-8`, `F7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverlayDismissTarget {
    CommandPalette,
    ImportSessionsModal,
    Lightbox,
    ScratchpadConflict,
    MentionMenu,
    SlashMenu,
    HeaderMoreMenu,
    WorkspaceQuickMenu,
    NewThreadMenu,
    AddWorkspaceMenu,
    WorkspaceContextMenu,
    ThreadContextMenu,
    ComposerMenu,
    DangerousConfirm,
    SlashTemplateModal,
    PeerManagerModal,
    AnnotationPopover,
    ResponsiveDrawer,
    NarrowSidebarDrawer,
}

/// Typed action attached to an active Toast button so clicking never hardcodes one behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastActionIntent {
    ReopenClosedTab,
    RetryBackpressuredCommands,
    Custom {
        domain: &'static str,
        action: String,
    },
}

/// Unfocused transcript selection quick actions (`Ctrl+C`, `Q`, `A`, `B`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnfocusedSelectionAction {
    Copy,
    Quote,
    Annotate,
    SendToBtw,
}

/// Single cross-domain intent bus consumed by `205`'s dispatcher/reducer.
#[derive(Debug, Clone, PartialEq)]
pub enum UiIntent {
    /// Selects a local or remote thread and loads its tail transcript page.
    SelectThread {
        host_id: Option<String>,
        shared_workspace_id: Option<String>,
        thread_id: String,
        target_seq: Option<i64>,
    },
    /// Enters or creates a new local or remote thread draft (`R2-03`).
    NewThread {
        workspace_id: Option<String>,
        harness: Option<HarnessKind>,
        host_id: Option<String>,
        shared_workspace_id: Option<String>,
    },
    /// Runs a consumer-scoped thread search (`Sidebar` vs `Palette`, `F4`).
    SearchThreads {
        consumer: SearchConsumer,
        query: String,
        inbox_only: bool,
        page: usize,
        page_size: usize,
    },
    /// Loads an older transcript page scoped to `Transcript` or `LibraryInspector` (`F4`).
    LoadOlderTranscript {
        consumer: PageConsumer,
        thread_id: String,
        before_seq: i64,
        limit: usize,
    },
    /// Loads a newer transcript page scoped to `Transcript` or `LibraryInspector` (`F4`).
    LoadNewerTranscript {
        consumer: PageConsumer,
        thread_id: String,
        after_seq: i64,
        limit: usize,
    },
    /// Opens the new-thread harness picker menu (`Ctrl+Shift+N`).
    OpenNewThreadMenu,
    /// Opens the local workspace picker menu / folder chooser (`Ctrl+O`).
    OpenWorkspacePicker,
    /// Applies a typed single-writer draft mutation to `target_owner` (`None` = current active
    /// composer owner, `Some("")` = explicit local blank new-thread draft, `Some(key)` = named
    /// owner) and dispatches `SaveDraft` (`F2`, `R2-03`).
    MutateDraft {
        target_owner: Option<String>,
        expected_version: Option<u64>,
        mutation: DraftMutation,
    },
    /// Flushes `SaveDraft` for every currently dirty draft owner (local and remote, `F2`).
    FlushDirtyDrafts,
    /// Submits a composer draft immediately (plain, annotated, media, or remote, `F2`).
    SendDraft(SendDraftPayload),
    /// Enqueues a follow-up draft in `208` or dispatches a queued submission with queued origin (`F2`).
    QueueDraft(SendDraftPayload),
    /// Steers an actively running turn without conflating with plain `SendDraft` (`F2`).
    SteerDraft(SendDraftPayload),
    /// Compatibility alias forwarding to `SteerDraft` / `QueueDraft` (`F2`).
    SteerOrQueue(SendDraftPayload),
    /// Attaches a deduplicated [`ThreadReference`] chip to the active writable draft owner.
    AttachReference {
        target_thread_id: Option<String>,
        reference: ThreadReference,
    },
    /// Opens or focuses the right inspector panel at the given route.
    OpenRightRoute(RightPanelRoute),
    /// Closes the right inspector panel (drawer or docked).
    CloseRightPanel,
    /// Toggles the left sidebar between expanded tree and collapsed rail.
    ToggleSidebar,
    /// Opens (or focuses and switches section of) the independent Settings window.
    OpenSettings(SettingsSection),
    /// Closes the independent Settings window without affecting the main workbench window.
    CloseSettings,
    /// Opens or toggles the `Ctrl+K` command palette overlay.
    OpenPalette { initial_query: Option<String> },
    /// Closes the command palette overlay.
    ClosePalette,
    /// Opens the local external session import modal.
    OpenImportModal,
    /// Closes the local external session import modal.
    CloseImportModal,
    /// Dismisses a specific menu, popover, modal, or drawer layer from the Esc stack.
    DismissOverlay(OverlayDismissTarget),
    /// Clears any active clearable transcript text selection (bottom Esc layer).
    ClearSelection,
    /// Switches the active top session tab to `tab_key`.
    SwitchSessionTab { tab_key: String },
    /// Cycles top session tabs (`Ctrl+Tab` / `Ctrl+Shift+Tab`).
    CycleSessionTab { reverse: bool },
    /// Jumps to 1-based top session tab shortcut (`Ctrl+1..9`).
    JumpSessionTab { one_based: usize },
    /// Closes the specified top session tab and pushes it onto the undo stack.
    CloseSessionTab { tab_key: String },
    /// Restores the most recently closed top session tab (`Ctrl+Shift+T` / undo Toast).
    ReopenClosedTab,
    /// Steps keyboard focus across visible shell landmarks (`F6` / `Shift+F6`).
    StepF6Region { reverse: bool },
    /// Invokes unfocused selection quick action (`Ctrl+C`, `Q`, `A`, `B`).
    TriggerSelectionAction(UnfocusedSelectionAction),
    /// Resolves a local or remote approval interaction card.
    ResolveApproval(ApprovalDecision),
    /// Submits or cancels a local or remote structured question card.
    SubmitQuestion(QuestionSubmission),
    /// Edits a previous user message and reruns the session from that point.
    SubmitRollbackEdit(RollbackEditPayload),
    /// Forks a local or remote thread from the latest or a specific message.
    ForkFromMessage {
        source_thread_id: String,
        fork_from_item_seq: Option<i64>,
        fork_from_item_id: Option<String>,
        remote_host_id: Option<String>,
    },
    /// Scrolls to and highlights an annotation anchor inside the active transcript (`210`, `F5`).
    RevealAnnotation {
        host_id: Option<String>,
        thread_id: String,
        item_id: String,
        annotation_id: String,
    },
    /// Inserts a `/btw` side-explanation conclusion into the target/active composer draft.
    CiteBtwConclusion {
        thread_id: Option<String>,
        conclusion_markdown: String,
    },
    /// Persists and applies a field-level preference patch onto the latest authoritative snapshot (`F6`).
    UpdatePreferencePatch(UiPreferencePatch),
    /// Switches and persists global light/dark [`ThemeMode`], syncing both `tokens.rs` and `UiStore` (`F6`).
    SetThemeMode(ThemeMode),
    /// Persists and applies a full [`UiPreferences`] snapshot (prefer `UpdatePreferencePatch` in `214`).
    UpdatePreferences(Box<UiPreferences>),
    /// Toggles close-to-tray background host mode (`1002` / Settings -> Background).
    ToggleBackgroundMode,
    /// Requests an explicit, full application exit (flushes streams/drafts, waits ack, removes tray, stops core).
    ExplicitQuit,
    /// Manually retries commands preserved in `exhausted_backpressure` (`F3`).
    RetryExhaustedCommands,
    /// Cancels and removes one preserved command from `exhausted_backpressure` by index (`F3`).
    CancelBackpressuredCommand { index: usize },
    /// Dismisses the active non-blocking Toast pill.
    DismissToast,
    /// Executes the active Toast's attached [`ToastActionIntent`].
    InvokeToastAction,
    /// Opens the active workspace in the OS file manager or terminal.
    OpenWorkspaceInOs { open_terminal: bool },
    /// Directly dispatches a typed [`UiCommand`] to `CoreRuntime`.
    DispatchCore(Box<UiCommand>),
    /// Extensible Stage 2 domain intent routed to handlers registered in `FeatureCtx::install`.
    Custom {
        domain: &'static str,
        action: String,
        payload: Option<String>,
    },
}
