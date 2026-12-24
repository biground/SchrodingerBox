//! Strongly typed cross-domain UI intents (`WO-200 §6.5`).
//!
//! Feature views never mutate [`crate::store::UiStore`]'s underlying `WorkbenchStore`
//! directly; they emit a [`UiIntent`] routed exclusively through `205`'s single
//! reducer/dispatcher pipeline (with optional Stage 2 custom handlers registered via
//! [`super::ports::IntentHandlerRegistry`]).

use workbench_core::command::UiCommand;
use workbench_core::model::{
    DraftAnnotation, HarnessKind, ImageAttachment, QuestionPromptAnswer, ThinkingLevel,
    ThreadReference,
};

use crate::theme::UiPreferences;
use crate::window::SettingsSection;

use super::ports::RightPanelRoute;

/// Structured payload for submitting or queueing a composer draft.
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
    pub request_next_prompts: bool,
    pub draft_key: String,
    pub draft_version: u64,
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

/// Complete reveal-annotation request retained in `UiStore` for `210` to consume (`P1-8`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevealAnnotationRequest {
    pub request_id: u64,
    pub thread_id: String,
    pub item_id: String,
    pub annotation_id: String,
}

/// Explicit overlay/menu target closed by the 18-layer `Esc` stack or outside click (`P1-8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverlayDismissTarget {
    CommandPalette,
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
    /// Enters or creates a new thread draft in `workspace_id` with optional harness override.
    NewThread {
        workspace_id: Option<String>,
        harness: Option<HarnessKind>,
    },
    /// Opens the new-thread harness picker menu (`Ctrl+Shift+N`).
    OpenNewThreadMenu,
    /// Opens the local workspace picker menu / folder chooser (`Ctrl+O`).
    OpenWorkspacePicker,
    /// Submits a composer draft (plain, annotated, media, or remote).
    SendDraft(SendDraftPayload),
    /// Steers an active turn or queues a follow-up prompt when busy.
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
    /// Dismisses a specific menu, popover, modal, or drawer layer from the 18-layer Esc stack.
    DismissOverlay(OverlayDismissTarget),
    /// Clears any active clearable transcript text selection (Esc layer 18).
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
    /// Scrolls to and highlights an annotation anchor inside the active transcript (`210`).
    RevealAnnotation {
        thread_id: String,
        item_id: String,
        annotation_id: String,
    },
    /// Inserts a `/btw` side-explanation conclusion into the main composer draft.
    CiteBtwConclusion {
        thread_id: Option<String>,
        conclusion_markdown: String,
    },
    /// Persists and applies an updated [`UiPreferences`] snapshot atomically to disk & store.
    UpdatePreferences(Box<UiPreferences>),
    /// Toggles close-to-tray background host mode (`1002` / Settings -> Background).
    ToggleBackgroundMode,
    /// Requests an explicit, full application exit (flushes streams/drafts, removes tray, stops core).
    ExplicitQuit,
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
