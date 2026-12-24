//! Frozen cross-domain contracts for Stage 2 parallel development (`WO-205`, `F2`, `F4`, `F5`, `F6`, `F8`).
//!
//! All 11 Stage 2 feature crates/modules (`206`..=`216`) depend only on the stable
//! types, intents, drag payloads, viewport hooks, and slot ports defined here.

pub mod drag;
pub mod intent;
pub mod ports;
pub mod viewport;

pub use drag::{
    DraggedThreadRef, THREAD_DRAG_SLOP_DIP, ThreadDragSlopHook, set_thread_drag_slop_hook,
    thread_drag_value,
};
pub use intent::{
    ApprovalDecision, DraftMutation, DraftMutationResult, DraftSubmitSource, DraftTarget,
    OverlayDismissTarget, PageConsumer, QUEUED_SUBMIT_ORIGIN_PREFIX, QuestionSubmission,
    RevealAnnotationRequest, RollbackEditPayload, SearchConsumer, SendDraftPayload,
    ToastActionIntent, UiIntent, UiPreferencePatch, UnfocusedSelectionAction,
};
pub use ports::{
    AuxSlotPort, CardRenderPort, CardTargetContext, CompositePreflightReviewPort,
    CoreEventObserver, CustomIntentHandler, DIFF_ANNOTATION_TARGET_PREFIX,
    DefaultPreflightReviewPort, EventObserverRegistry, FeatureCtx, FeaturePorts, FilesSubTab,
    FocusRegionConsumer, FocusRegionConsumerRegistry, IntentHandlerRegistry, LightboxOpenRequest,
    LightboxTargetKind, MessageExtrasPort, MessageHostContext, NarrowSidebarOverlayPort,
    PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_LEGACY_DEFAULT,
    PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PaletteCommandRegistry, PaletteCommandSpec,
    PreflightRevalidateListener, PreflightRevalidateNotice, PreflightRevalidateRegistry,
    PreflightReviewOutcome, PreflightReviewPort, PreflightReviewRequest, PromptRailHostContext,
    RailSlotPort, ReviewSubTab, RightPanelRoute, SessionSubTab, SettingsCloseInterceptor,
    SettingsCloseInterceptorRegistry, SettingsExtraPagesPort, SettingsExtraSection, WindowScope,
    is_diff_annotation, merge_preflight_outcomes, wrap_table_scroll_with_viewport_hook,
};
pub use viewport::{
    GhostPresentHook, GhostPresentKey, GhostPresentReceipt, GhostPresentReceiptHook,
    GhostPresentTracker, LatencyContentKey, LatencyFlushKind, LatencyPresentState,
    RenderLatencySample, RenderLatencySink, RenderLatencySummary, ReplayEnqueueTimeLookup,
    TableViewportContextHook, TableViewportHook, VisibleContentScope, apply_table_viewport_hook,
    apply_table_viewport_hook_with_context, ghost_presented, ghost_presented_receipt,
    lookup_replay_enqueued_at, mark_render_latency_frame_outcome_for_scope,
    mark_render_latency_presented, mark_render_latency_presented_for_scope,
    mark_render_latency_presented_for_window, record_render_latency, render_latency_summary,
    reset_render_latency_telemetry, set_ghost_present_hook, set_ghost_present_receipt_hook,
    set_render_latency_sink, set_replay_enqueue_time_lookup, set_table_viewport_context_hook,
    set_table_viewport_hook, take_render_latency_samples,
};
