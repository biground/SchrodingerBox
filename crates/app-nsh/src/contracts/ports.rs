//! Frozen Stage 2 parallel slot contracts (`WO-200 §6.5`, `F2`, `F5`, `F6`, `F7`).
//!
//! Defines [`FeatureCtx`], right-panel routes, command palette registration, extensible
//! [`EventObserverRegistry`] & [`IntentHandlerRegistry`], async preflight annotation review
//! (`208 -> 210/211`), card target context (`209`), shared message host context (`207 -> 210`),
//! Settings close interceptors (`214`), F6 focus consumers, and every typed slot factory.

use std::cell::RefCell;
use std::rc::Rc;

use nsh_base::{TableScrollContext, TextViewAnnotations};
use nsh_core::element::Scroll;
use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;
use workbench_core::layout::RightPanelTab;
use workbench_core::model::{DraftAnnotation, InteractionCard, TranscriptItem};

use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{RowKey, UiStore};
use crate::window::SettingsSection;

use super::intent::UiIntent;
use super::viewport::apply_table_viewport_hook_with_context;

/// Identifies which visible top-level NSH window owns a mounted feature tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowScope {
    Workbench,
    Settings,
}

/// Sub-segment inside the right panel's `审阅` (`RightPanelTab::Review`) tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ReviewSubTab {
    #[default]
    Pending,
    Diff,
}

impl ReviewSubTab {
    pub const ALL: [Self; 2] = [Self::Pending, Self::Diff];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "待处理",
            Self::Diff => "改动",
        }
    }
}

/// Sub-segment inside the right panel's `文件` (`RightPanelTab::Files`) tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum FilesSubTab {
    #[default]
    Library,
    WorkspaceTree,
}

impl FilesSubTab {
    pub const ALL: [Self; 2] = [Self::Library, Self::WorkspaceTree];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Library => "会话资源库",
            Self::WorkspaceTree => "工作区目录",
        }
    }
}

/// Sub-segment inside the right panel's `会话` (`RightPanelTab::Session`) tab (`WO-138`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum SessionSubTab {
    #[default]
    Context,
    Btw,
    Background,
}

impl SessionSubTab {
    pub const ALL: [Self; 3] = [Self::Context, Self::Btw, Self::Background];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Context => "上下文",
            Self::Btw => "/btw 旁白",
            Self::Background => "后台",
        }
    }
}

/// Unified navigation route across all 4 permanent right-panel tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RightPanelRoute {
    Review(ReviewSubTab),
    Files(FilesSubTab),
    Session(SessionSubTab),
    Scratchpad,
}

impl Default for RightPanelRoute {
    fn default() -> Self {
        Self::Session(SessionSubTab::Context)
    }
}

impl RightPanelRoute {
    pub const fn tab(self) -> RightPanelTab {
        match self {
            Self::Review(_) => RightPanelTab::Review,
            Self::Files(_) => RightPanelTab::Files,
            Self::Session(_) => RightPanelTab::Session,
            Self::Scratchpad => RightPanelTab::Scratchpad,
        }
    }

    pub const fn from_tab(
        tab: RightPanelTab,
        review_sub: ReviewSubTab,
        files_sub: FilesSubTab,
        session_sub: SessionSubTab,
    ) -> Self {
        match tab {
            RightPanelTab::Review => Self::Review(review_sub),
            RightPanelTab::Files => Self::Files(files_sub),
            RightPanelTab::Session => Self::Session(session_sub),
            RightPanelTab::Scratchpad => Self::Scratchpad,
        }
    }
}

/// Frozen `208 -> 210/211` preflight annotation review request (`F2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightReviewRequest {
    pub request_id: u64,
    pub draft_key: String,
    pub draft_version: u64,
    pub host_id: Option<String>,
    pub thread_id: Option<String>,
    pub annotations: Vec<DraftAnnotation>,
}

/// Frozen `208 -> 210/211` preflight annotation review result (`F2`).
///
/// Direct sends and queue dequeues must inspect this outcome before submitting. Any non-`Ready`
/// result preserves the complete draft and prevents silent bypass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightReviewOutcome {
    /// Draft is verified safe to send (no annotations or all annotations validated fresh).
    Ready,
    /// Target message page is not yet resident; caller should load history and re-verify.
    NeedPage {
        request_id: u64,
        thread_id: String,
        item_id: Option<String>,
    },
    /// Async verification (e.g. background disk Diff verification in `211`) is in flight.
    Loading { request_id: u64 },
    /// One or more annotations no longer match their source text/diff and are latched stale.
    StaleLocked {
        request_id: u64,
        stale_annotation_ids: Vec<String>,
        reason: String,
    },
    /// Draft cannot be sent (missing reviewer, corrupted anchor, wrong owner, or unreadable diff).
    Blocked { reason: String },
}

impl PreflightReviewOutcome {
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// Port implemented by `210`/`211` (or composed reviewer) and invoked by `205`/`208` before
/// sending any draft carrying annotations (`F2`).
pub trait PreflightReviewPort {
    fn review_before_submit(
        &self,
        ui: &UiStore,
        request: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome;
}

/// Target item ID prefix identifying Diff annotations owned by `211` (`Prep-B`, GPUI parity).
pub const DIFF_ANNOTATION_TARGET_PREFIX: &str = "workbench-diff-v1|";

/// Standard named slot for `210` (`features/message_extras`) message annotation preflight reviews.
pub const PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS: &str = "message_annotations";

/// Standard named slot for `211` (`features/workspace`) Diff annotation preflight reviews.
pub const PREFLIGHT_SLOT_DIFF_ANNOTATIONS: &str = "diff_annotations";

/// Legacy default slot used by [`FeatureCtx::set_preflight_reviewer`] compatibility forwarding.
pub const PREFLIGHT_SLOT_LEGACY_DEFAULT: &str = "default";

/// Returns `true` when `annotation` targets a Git/Diff anchor managed by `211`.
pub fn is_diff_annotation(annotation: &DraftAnnotation) -> bool {
    annotation
        .target_item_id
        .starts_with(DIFF_ANNOTATION_TARGET_PREFIX)
}

/// Deterministic merge of two [`PreflightReviewOutcome`] results using priority:
/// `Blocked > StaleLocked > NeedPage > Loading > Ready` (`Prep-B`).
///
/// When both outcomes are `StaleLocked`, all `stale_annotation_ids` are merged in order without
/// duplicates and both reasons are preserved.
pub fn merge_preflight_outcomes(
    lhs: PreflightReviewOutcome,
    rhs: PreflightReviewOutcome,
) -> PreflightReviewOutcome {
    use PreflightReviewOutcome as O;
    match (lhs, rhs) {
        (O::Blocked { reason: r1 }, O::Blocked { reason: r2 }) => O::Blocked {
            reason: if r1 == r2 { r1 } else { format!("{r1}；{r2}") },
        },
        (b @ O::Blocked { .. }, _) | (_, b @ O::Blocked { .. }) => b,
        (
            O::StaleLocked {
                request_id,
                mut stale_annotation_ids,
                reason: r1,
            },
            O::StaleLocked {
                stale_annotation_ids: ids2,
                reason: r2,
                ..
            },
        ) => {
            for id in ids2 {
                if !stale_annotation_ids.contains(&id) {
                    stale_annotation_ids.push(id);
                }
            }
            O::StaleLocked {
                request_id,
                stale_annotation_ids,
                reason: if r1 == r2 { r1 } else { format!("{r1}；{r2}") },
            }
        }
        (s @ O::StaleLocked { .. }, _) | (_, s @ O::StaleLocked { .. }) => s,
        (n @ O::NeedPage { .. }, _) | (_, n @ O::NeedPage { .. }) => n,
        (l @ O::Loading { .. }, _) | (_, l @ O::Loading { .. }) => l,
        (O::Ready, O::Ready) => O::Ready,
    }
}

/// Composable multi-slot [`PreflightReviewPort`] allowing `210` (message annotations) and `211`
/// (Diff annotations) to register independently without overwriting each other (`Prep-B`).
///
/// - Empty `annotations` -> [`PreflightReviewOutcome::Ready`].
/// - Non-empty `annotations` with missing required category reviewer -> fail-closed `Blocked`.
/// - Multiple registered slots merge deterministically: `Blocked > StaleLocked > NeedPage > Loading > Ready`.
#[derive(Default)]
pub struct CompositePreflightReviewPort {
    slots: RefCell<Vec<(&'static str, Rc<dyn PreflightReviewPort>)>>,
}

impl CompositePreflightReviewPort {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers (or replaces) the named reviewer `slot` without disturbing any other slot.
    pub fn register(&self, slot: &'static str, reviewer: Rc<dyn PreflightReviewPort>) {
        let mut list = self.slots.borrow_mut();
        if let Some((_, existing)) = list.iter_mut().find(|(s, _)| *s == slot) {
            *existing = reviewer;
        } else {
            list.push((slot, reviewer));
        }
    }

    /// Removes a previously registered reviewer `slot`.
    pub fn unregister(&self, slot: &str) -> bool {
        let mut list = self.slots.borrow_mut();
        let before = list.len();
        list.retain(|(s, _)| *s != slot);
        list.len() != before
    }

    pub fn has_slot(&self, slot: &str) -> bool {
        self.slots.borrow().iter().any(|(s, _)| *s == slot)
    }

    pub fn slot_names(&self) -> Vec<&'static str> {
        self.slots.borrow().iter().map(|(s, _)| *s).collect()
    }

    pub fn len(&self) -> usize {
        self.slots.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.borrow().is_empty()
    }
}

impl PreflightReviewPort for CompositePreflightReviewPort {
    fn review_before_submit(
        &self,
        ui: &UiStore,
        request: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        if request.annotations.is_empty() {
            return PreflightReviewOutcome::Ready;
        }
        let snapshot: Vec<(&'static str, Rc<dyn PreflightReviewPort>)> = self
            .slots
            .borrow()
            .iter()
            .map(|(s, r)| (*s, Rc::clone(r)))
            .collect();
        if snapshot.is_empty() {
            return DefaultPreflightReviewPort.review_before_submit(ui, request);
        }

        let has_legacy = snapshot
            .iter()
            .any(|(s, _)| *s == PREFLIGHT_SLOT_LEGACY_DEFAULT);
        let has_diff_ann = request.annotations.iter().any(is_diff_annotation);
        let has_msg_ann = request.annotations.iter().any(|a| !is_diff_annotation(a));
        let has_diff_slot = has_legacy
            || snapshot
                .iter()
                .any(|(s, _)| *s == PREFLIGHT_SLOT_DIFF_ANNOTATIONS);
        let has_msg_slot = has_legacy
            || snapshot
                .iter()
                .any(|(s, _)| *s == PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS);

        if has_diff_ann && !has_diff_slot {
            return PreflightReviewOutcome::Blocked {
                reason: "当前草稿包含 Diff 批注，Diff 发前复查器尚未就绪，已阻止发送并保留完整草稿"
                    .to_owned(),
            };
        }
        if has_msg_ann && !has_msg_slot {
            return PreflightReviewOutcome::Blocked {
                reason: "当前草稿包含消息批注，消息发前复查器尚未就绪，已阻止发送并保留完整草稿"
                    .to_owned(),
            };
        }

        let mut merged = PreflightReviewOutcome::Ready;
        for (slot, reviewer) in snapshot {
            let outcome = match slot {
                PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS => {
                    let msg_anns: Vec<DraftAnnotation> = request
                        .annotations
                        .iter()
                        .filter(|a| !is_diff_annotation(a))
                        .cloned()
                        .collect();
                    if msg_anns.is_empty() {
                        continue;
                    }
                    let scoped = PreflightReviewRequest {
                        annotations: msg_anns,
                        ..request.clone()
                    };
                    reviewer.review_before_submit(ui, &scoped)
                }
                PREFLIGHT_SLOT_DIFF_ANNOTATIONS => {
                    let diff_anns: Vec<DraftAnnotation> = request
                        .annotations
                        .iter()
                        .filter(|a| is_diff_annotation(a))
                        .cloned()
                        .collect();
                    if diff_anns.is_empty() {
                        continue;
                    }
                    let scoped = PreflightReviewRequest {
                        annotations: diff_anns,
                        ..request.clone()
                    };
                    reviewer.review_before_submit(ui, &scoped)
                }
                _ => reviewer.review_before_submit(ui, request),
            };
            merged = merge_preflight_outcomes(merged, outcome);
        }
        merged
    }
}

/// Async revalidation notice emitted by `210` (after page load) or `211` (after background disk
/// diff verification) so `208` can revalidate a pending send snapshot once without treating
/// `Loading` as success (`Prep-B`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightRevalidateNotice {
    pub request_id: u64,
    pub draft_key: String,
    pub draft_version: u64,
    pub source_slot: &'static str,
}

/// Listener registered by `208` to receive [`PreflightRevalidateNotice`] callbacks (`Prep-B`).
pub type PreflightRevalidateListener = Rc<dyn Fn(&UiStore, &PreflightRevalidateNotice)>;

/// Shared registry decoupling `210`/`211` async review completion from `208`'s pending-send queue
/// without requiring any Stage 2 edits to parent files (`Prep-B`).
#[derive(Default)]
pub struct PreflightRevalidateRegistry {
    listeners: RefCell<Vec<(&'static str, PreflightRevalidateListener)>>,
}

impl PreflightRevalidateRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        name: &'static str,
        listener: impl Fn(&UiStore, &PreflightRevalidateNotice) + 'static,
    ) {
        let mut list = self.listeners.borrow_mut();
        if let Some((_, existing)) = list.iter_mut().find(|(n, _)| *n == name) {
            *existing = Rc::new(listener);
        } else {
            list.push((name, Rc::new(listener)));
        }
    }

    pub fn unregister(&self, name: &str) -> bool {
        let mut list = self.listeners.borrow_mut();
        let before = list.len();
        list.retain(|(n, _)| *n != name);
        list.len() != before
    }

    /// Notifies all registered listeners without holding any `RefCell` borrow across calls.
    pub fn notify(&self, ui: &UiStore, notice: &PreflightRevalidateNotice) {
        let snapshot: Vec<PreflightRevalidateListener> = self
            .listeners
            .borrow()
            .iter()
            .map(|(_, cb)| Rc::clone(cb))
            .collect();
        for cb in snapshot {
            cb(ui, notice);
        }
    }

    pub fn len(&self) -> usize {
        self.listeners.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.listeners.borrow().is_empty()
    }
}

/// Safe fail-closed default [`PreflightReviewPort`] active until `210`/`211` register live reviewers:
/// - Empty `annotations` -> [`PreflightReviewOutcome::Ready`] (ordinary sends never depend on `210`/`211`).
/// - Non-empty `annotations` -> [`PreflightReviewOutcome::Blocked`] (never silently bypasses).
pub struct DefaultPreflightReviewPort;

impl PreflightReviewPort for DefaultPreflightReviewPort {
    fn review_before_submit(
        &self,
        _ui: &UiStore,
        request: &PreflightReviewRequest,
    ) -> PreflightReviewOutcome {
        if request.annotations.is_empty() {
            return PreflightReviewOutcome::Ready;
        }
        PreflightReviewOutcome::Blocked {
            reason: format!(
                "当前草稿包含 {} 条批注，发前复查器尚未就绪，已阻止发送并保留完整草稿",
                request.annotations.len()
            ),
        }
    }
}

/// Shared registration entry for `Ctrl+K` command palette (`213` consumes, all domains may register).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCommandSpec {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub category: &'static str,
    pub shortcut_hint: Option<&'static str>,
    pub keywords: &'static [&'static str],
}

/// Shared registry of [`PaletteCommandSpec`] entries kept inside [`FeaturePorts`].
#[derive(Debug, Default)]
pub struct PaletteCommandRegistry {
    commands: RefCell<Vec<PaletteCommandSpec>>,
}

impl PaletteCommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a command if its `id` is not already present.
    pub fn register(&self, spec: PaletteCommandSpec) {
        let mut cmds = self.commands.borrow_mut();
        if !cmds.iter().any(|existing| existing.id == spec.id) {
            cmds.push(spec);
        }
    }

    /// Returns a cloned snapshot of all registered palette commands.
    pub fn list(&self) -> Vec<PaletteCommandSpec> {
        self.commands.borrow().clone()
    }
}

/// Observer callback registered by Stage 2 features during `install(cx)` to react to specific
/// `CoreEvent`s after `205`'s reducer has committed model & signal updates (`P1-8`).
pub type CoreEventObserver = Rc<dyn Fn(&UiStore, &CoreEvent)>;

/// Registry of Stage 2 read-only `CoreEvent` observers (avoids any Stage 2 edit to `reducer.rs`).
#[derive(Default)]
pub struct EventObserverRegistry {
    observers: RefCell<Vec<(&'static str, CoreEventObserver)>>,
}

impl EventObserverRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a named observer (idempotent by `name` to avoid duplicate registration).
    pub fn register(&self, name: &'static str, observer: impl Fn(&UiStore, &CoreEvent) + 'static) {
        let mut list = self.observers.borrow_mut();
        if let Some((_, slot)) = list.iter_mut().find(|(n, _)| *n == name) {
            *slot = Rc::new(observer);
        } else {
            list.push((name, Rc::new(observer)));
        }
    }

    /// Notifies all registered observers in registration order without holding a borrow across calls.
    pub fn notify(&self, ui: &UiStore, event: &CoreEvent) {
        let snapshot: Vec<CoreEventObserver> = self
            .observers
            .borrow()
            .iter()
            .map(|(_, cb)| Rc::clone(cb))
            .collect();
        for cb in snapshot {
            cb(ui, event);
        }
    }

    pub fn len(&self) -> usize {
        self.observers.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.observers.borrow().is_empty()
    }
}

/// Optional intent handler registered by Stage 2 features during `install(cx)`.
/// Returns `true` when the handler fully handled the intent.
pub type CustomIntentHandler = Rc<dyn Fn(&UiStore, &UiIntent) -> bool>;

/// Registry of Stage 2 intent handlers invoked by `bridge::dispatch::handle_intent` (`P1-8`).
#[derive(Default)]
pub struct IntentHandlerRegistry {
    handlers: RefCell<Vec<(&'static str, CustomIntentHandler)>>,
}

impl IntentHandlerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a named intent handler (idempotent by `name`).
    pub fn register(
        &self,
        name: &'static str,
        handler: impl Fn(&UiStore, &UiIntent) -> bool + 'static,
    ) {
        let mut list = self.handlers.borrow_mut();
        if let Some((_, slot)) = list.iter_mut().find(|(n, _)| *n == name) {
            *slot = Rc::new(handler);
        } else {
            list.push((name, Rc::new(handler)));
        }
    }

    /// Dispatches `intent` to registered Stage 2 handlers in registration order.
    pub fn dispatch(&self, ui: &UiStore, intent: &UiIntent) -> bool {
        let snapshot: Vec<CustomIntentHandler> = self
            .handlers
            .borrow()
            .iter()
            .map(|(_, cb)| Rc::clone(cb))
            .collect();
        let mut handled = false;
        for cb in snapshot {
            if cb(ui, intent) {
                handled = true;
            }
        }
        handled
    }

    pub fn len(&self) -> usize {
        self.handlers.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.handlers.borrow().is_empty()
    }
}

/// Optional Settings window `Esc` / `mod+w` interceptor registered by `214` so sub-popovers,
/// dirty forms, or Settings-scoped Toasts are handled before closing the Settings window (`F6`).
pub type SettingsCloseInterceptor = Rc<dyn Fn(&UiStore, bool) -> bool>;

/// Registry of Settings window close interceptors (`F6`: `is_escape == true` for `Esc`, `false` for `mod+w`).
#[derive(Default)]
pub struct SettingsCloseInterceptorRegistry {
    interceptors: RefCell<Vec<(&'static str, SettingsCloseInterceptor)>>,
}

impl SettingsCloseInterceptorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        name: &'static str,
        interceptor: impl Fn(&UiStore, bool) -> bool + 'static,
    ) {
        let mut list = self.interceptors.borrow_mut();
        if let Some((_, slot)) = list.iter_mut().find(|(n, _)| *n == name) {
            *slot = Rc::new(interceptor);
        } else {
            list.push((name, Rc::new(interceptor)));
        }
    }

    /// Returns `true` when any interceptor consumed the key and prevented immediate window close.
    pub fn intercept(&self, ui: &UiStore, is_escape: bool) -> bool {
        let snapshot: Vec<SettingsCloseInterceptor> = self
            .interceptors
            .borrow()
            .iter()
            .map(|(_, cb)| Rc::clone(cb))
            .collect();
        for cb in snapshot {
            if cb(ui, is_escape) {
                return true;
            }
        }
        false
    }
}

/// Real keyboard focus consumer callback registered per [`ShellFocusRegion`] for `F6` cycling (`F7`).
pub type FocusRegionConsumer = Rc<dyn Fn() -> bool>;

/// Registry connecting `StepF6Region` to real mounted landmark focus consumers (`F7`).
#[derive(Default)]
pub struct FocusRegionConsumerRegistry {
    consumers: RefCell<Vec<(ShellFocusRegion, FocusRegionConsumer)>>,
}

impl FocusRegionConsumerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, region: ShellFocusRegion, focus_fn: impl Fn() -> bool + 'static) {
        let mut list = self.consumers.borrow_mut();
        if let Some((_, slot)) = list.iter_mut().find(|(r, _)| *r == region) {
            *slot = Rc::new(focus_fn);
        } else {
            list.push((region, Rc::new(focus_fn)));
        }
    }

    /// Attempts to focus the registered consumer for `region`. Returns `true` if handled.
    pub fn focus_region(&self, region: ShellFocusRegion) -> bool {
        let cb = self
            .consumers
            .borrow()
            .iter()
            .find(|(r, _)| *r == region)
            .map(|(_, f)| Rc::clone(f));
        cb.is_some_and(|f| f())
    }
}

/// Settings sections owned by `215` (`features/settings_extra`) and mounted into `214`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsExtraSection {
    Peers,
    Usage,
    Monitor,
}

impl SettingsExtraSection {
    pub const fn from_section(section: SettingsSection) -> Option<Self> {
        match section {
            SettingsSection::Peers => Some(Self::Peers),
            SettingsSection::Usage => Some(Self::Usage),
            SettingsSection::Monitor => Some(Self::Monitor),
            _ => None,
        }
    }

    pub const fn to_section(self) -> SettingsSection {
        match self {
            Self::Peers => SettingsSection::Peers,
            Self::Usage => SettingsSection::Usage,
            Self::Monitor => SettingsSection::Monitor,
        }
    }
}

/// Explicit target thread/host identity passed into `209` card renderers (`F5`).
///
/// Guarantees that approving card A while viewing thread B, or resolving identically named
/// thread IDs across two remote hosts, always dispatches to the card's own target.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CardTargetContext {
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub thread_id: String,
}

impl CardTargetContext {
    pub fn local(thread_id: impl Into<String>) -> Self {
        Self {
            host_id: None,
            shared_workspace_id: None,
            thread_id: thread_id.into(),
        }
    }

    pub fn remote(
        host_id: impl Into<String>,
        shared_workspace_id: Option<String>,
        thread_id: impl Into<String>,
    ) -> Self {
        Self {
            host_id: Some(host_id.into()),
            shared_workspace_id,
            thread_id: thread_id.into(),
        }
    }
}

/// Payload passed from `207`/`210` message rows into the shared lightbox host (`F5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LightboxOpenRequest {
    pub row_key: RowKey,
    pub kind: LightboxTargetKind,
    pub source_id: String,
    pub title: Option<String>,
}

/// Kind of content opened inside `210`'s full-window lightbox overlay (`F5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LightboxTargetKind {
    Image,
    Table,
}

/// Adapter composing `nsh-base`'s `TableScrollHook` signature with `216`'s
/// [`apply_table_viewport_hook_with_context`] while preserving full [`TableScrollContext`]
/// (table `block_key`, `content_width`, `viewport_width`, and `scroll_ref`; `F5`, `Prep-C`).
pub fn wrap_table_scroll_with_viewport_hook(scroll: Scroll, ctx: TableScrollContext) -> AnyElement {
    apply_table_viewport_hook_with_context(scroll, ctx).into_element()
}

/// Full-window unclipped narrow-screen (`640–759 DIP`) sidebar overlay slot registered by `206`
/// during `install(cx)` so sessions, search, and Peer panels remain reachable past the 56 DIP
/// clipped rail without modifying `shell/**` (`Prep-C`).
pub trait NarrowSidebarOverlayPort {
    fn render_narrow_sidebar_overlay(&self, cx: &FeatureCtx) -> Option<AnyElement>;
}

/// Shared `207 -> 210` message host context frozen before Wave 2A (`F5`).
///
/// `207` creates one [`TextViewAnnotations`] instance per mounted message row and passes it
/// inside [`MessageHostContext`] so `210` configures `on_table_scroll`, highlights, reveal
/// hooks, and lightbox/focus handoff on the **exact same** `TextViewAnnotations` instance
/// without `210` ever modifying `features/transcript/**`.
#[derive(Clone)]
pub struct MessageHostContext {
    pub row_key: RowKey,
    pub content_rev: u64,
    pub annotations: TextViewAnnotations,
    pub table_viewport_wrap: fn(Scroll, TableScrollContext) -> AnyElement,
    pub open_lightbox: Rc<dyn Fn(LightboxOpenRequest)>,
    pub restore_focus: Rc<dyn Fn()>,
    pub reveal_request_id: Option<u64>,
    pub reveal_cancelled: Signal<bool>,
}

/// Shared host context passed from `shell/layout.rs` / `207` into `210`'s Prompt Anchor Rail (`F5`, `Prep-C`).
#[derive(Clone)]
pub struct PromptRailHostContext {
    pub viewport_width: f32,
    pub main_width: f32,
    /// Target-preserving jump callback carrying `(CardTargetContext, target_seq)` so remote
    /// prompt anchors route strictly to their real `(host_id, shared_workspace_id, thread_id)`.
    pub scroll_to_anchor: Rc<dyn Fn(CardTargetContext, Option<i64>)>,
}

/// Port provided by `209` (`features/cards`) and consumed by `207` (`features/transcript`)
/// and `211` (`features/workspace`).
pub trait CardRenderPort {
    fn render_interaction_card(
        &self,
        cx: &FeatureCtx,
        target: &CardTargetContext,
        card: &InteractionCard,
    ) -> AnyElement;
    fn render_transcript_card(
        &self,
        cx: &FeatureCtx,
        target: &CardTargetContext,
        item: &TranscriptItem,
    ) -> Option<AnyElement>;
}

/// Port provided by `210` (`features/message_extras`) and consumed by `207` (`features/transcript`)
/// and `shell/overlays.rs`.
pub trait MessageExtrasPort {
    fn render_message_extras(
        &self,
        cx: &FeatureCtx,
        host: &MessageHostContext,
        item: &TranscriptItem,
    ) -> Option<AnyElement>;
    fn render_lightbox_overlay(&self, cx: &FeatureCtx) -> Option<AnyElement>;
}

/// Port provided by `210` (`features/message_extras`) for the Prompt Anchor Rail slot.
pub trait RailSlotPort {
    fn render_prompt_rail(
        &self,
        cx: &FeatureCtx,
        host: &PromptRailHostContext,
    ) -> Option<AnyElement>;
}

/// Port provided by `212` (`features/auxiliary`) and consumed by `211` (`features/workspace`)
/// for `/btw` side-explain and Scratchpad views.
pub trait AuxSlotPort {
    fn render_btw_panel(&self, cx: &FeatureCtx) -> AnyElement;
    fn render_scratchpad_panel(&self, cx: &FeatureCtx) -> AnyElement;
}

/// Port provided by `215` (`features/settings_extra`) and consumed by `214` (`features/settings_shell`).
pub trait SettingsExtraPagesPort {
    fn render_extra_section(&self, cx: &FeatureCtx, section: SettingsExtraSection) -> AnyElement;
}

/// Aggregated Stage 2 cross-domain slot registry carried inside [`FeatureCtx`].
pub struct FeaturePorts {
    pub cards: Rc<dyn CardRenderPort>,
    pub message_extras: Rc<dyn MessageExtrasPort>,
    pub rail: Rc<dyn RailSlotPort>,
    pub aux: Rc<dyn AuxSlotPort>,
    pub settings_extra: Rc<dyn SettingsExtraPagesPort>,
    pub preflight_review: RefCell<Rc<dyn PreflightReviewPort>>,
    pub palette_commands: Rc<PaletteCommandRegistry>,
    pub event_observers: Rc<EventObserverRegistry>,
    pub intent_handlers: Rc<IntentHandlerRegistry>,
    pub settings_close_interceptors: Rc<SettingsCloseInterceptorRegistry>,
    pub focus_consumers: Rc<FocusRegionConsumerRegistry>,
}

/// Execution context passed into every Stage 2 feature's `mount(cx)` / `install(cx)` entry point.
#[derive(Clone)]
pub struct FeatureCtx {
    pub store: Rc<UiStore>,
    pub emit: Rc<dyn Fn(UiIntent)>,
    pub ports: Rc<FeaturePorts>,
    pub window_scope: WindowScope,
}

impl FeatureCtx {
    /// Emits a typed [`UiIntent`] to `205`'s centralized dispatcher/reducer.
    pub fn dispatch(&self, intent: UiIntent) {
        (self.emit)(intent);
    }

    /// Registers a Stage 2 read-only `CoreEvent` observer (call inside `install(cx)`).
    pub fn register_event_observer(
        &self,
        name: &'static str,
        observer: impl Fn(&UiStore, &CoreEvent) + 'static,
    ) {
        self.ports.event_observers.register(name, observer);
    }

    /// Registers a Stage 2 custom/overlay intent handler (call inside `install(cx)`).
    pub fn register_intent_handler(
        &self,
        name: &'static str,
        handler: impl Fn(&UiStore, &UiIntent) -> bool + 'static,
    ) {
        self.ports.intent_handlers.register(name, handler);
    }

    /// Registers a named composable [`PreflightReviewPort`] slot (`210` ->
    /// [`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`], `211` -> [`PREFLIGHT_SLOT_DIFF_ANNOTATIONS`])
    /// without overwriting sibling slots (`Prep-B`).
    pub fn register_preflight_reviewer(
        &self,
        slot: &'static str,
        reviewer: Rc<dyn PreflightReviewPort>,
    ) {
        self.store
            .composite_preflight_review
            .register(slot, reviewer);
        let composite: Rc<dyn PreflightReviewPort> =
            Rc::clone(&self.store.composite_preflight_review) as Rc<dyn PreflightReviewPort>;
        *self.ports.preflight_review.borrow_mut() = Rc::clone(&composite);
        *self.store.preflight_review.borrow_mut() = composite;
    }

    /// Removes a previously registered named preflight reviewer slot (`Prep-B`).
    pub fn unregister_preflight_reviewer(&self, slot: &str) -> bool {
        self.store.composite_preflight_review.unregister(slot)
    }

    /// Compatibility wrapper forwarding to [`Self::register_preflight_reviewer`] under
    /// [`PREFLIGHT_SLOT_LEGACY_DEFAULT`]. Prefer [`Self::register_preflight_reviewer`] in `210`/`211`.
    pub fn set_preflight_reviewer(&self, reviewer: Rc<dyn PreflightReviewPort>) {
        self.register_preflight_reviewer(PREFLIGHT_SLOT_LEGACY_DEFAULT, reviewer);
    }

    /// Registers a listener (`208`) notified when `210`/`211` finish async review prerequisites (`Prep-B`).
    pub fn register_preflight_revalidate_listener(
        &self,
        name: &'static str,
        listener: impl Fn(&UiStore, &PreflightRevalidateNotice) + 'static,
    ) {
        self.store.preflight_revalidate.register(name, listener);
    }

    /// Notifies registered listeners (`208`) to revalidate a pending submission snapshot once (`Prep-B`).
    pub fn notify_preflight_revalidate(&self, notice: PreflightRevalidateNotice) {
        self.store.preflight_revalidate.notify(&self.store, &notice);
    }

    /// Registers (or clears) the unclipped full-window narrow-screen sidebar overlay port (`206`, `Prep-C`).
    pub fn set_narrow_sidebar_overlay(&self, port: Option<Rc<dyn NarrowSidebarOverlayPort>>) {
        *self.store.narrow_sidebar_overlay.borrow_mut() = port;
    }

    /// Registers a Settings window `Esc`/`mod+w` close interceptor (`214`, call inside `install(cx)`).
    pub fn register_settings_close_interceptor(
        &self,
        name: &'static str,
        interceptor: impl Fn(&UiStore, bool) -> bool + 'static,
    ) {
        self.ports
            .settings_close_interceptors
            .register(name, interceptor);
    }

    /// Registers a real keyboard focus consumer for `F6` region cycling (`F7`).
    pub fn register_focus_region_consumer(
        &self,
        region: ShellFocusRegion,
        focus_fn: impl Fn() -> bool + 'static,
    ) {
        self.ports.focus_consumers.register(region, focus_fn);
    }

    /// Creates a child [`FeatureCtx`] scoped to a different visible window while sharing
    /// the exact same [`UiStore`], intent bus, and [`FeaturePorts`].
    pub fn with_window_scope(&self, window_scope: WindowScope) -> Self {
        Self {
            store: Rc::clone(&self.store),
            emit: Rc::clone(&self.emit),
            ports: Rc::clone(&self.ports),
            window_scope,
        }
    }
}
