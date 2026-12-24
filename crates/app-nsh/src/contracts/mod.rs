//! Frozen cross-domain contracts for Stage 2 parallel development (`WO-205`).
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
    ApprovalDecision, OverlayDismissTarget, QuestionSubmission, RevealAnnotationRequest,
    RollbackEditPayload, SendDraftPayload, ToastActionIntent, UiIntent, UnfocusedSelectionAction,
};
pub use ports::{
    AuxSlotPort, CardRenderPort, CoreEventObserver, CustomIntentHandler, EventObserverRegistry,
    FeatureCtx, FeaturePorts, FilesSubTab, IntentHandlerRegistry, MessageExtrasPort,
    PaletteCommandRegistry, PaletteCommandSpec, RailSlotPort, ReviewSubTab, RightPanelRoute,
    SessionSubTab, SettingsExtraPagesPort, SettingsExtraSection, WindowScope,
};
pub use viewport::{
    GhostPresentHook, GhostPresentKey, RenderLatencySample, TableViewportHook,
    apply_table_viewport_hook, ghost_presented, mark_render_latency_presented,
    record_render_latency, set_ghost_present_hook, set_table_viewport_hook,
    take_render_latency_samples,
};
