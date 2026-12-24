//! Frozen Stage 2 parallel slot contracts (`WO-200 §6.5`).
//!
//! Defines [`FeatureCtx`], right-panel routes, command palette registration, extensible
//! [`EventObserverRegistry`] & [`IntentHandlerRegistry`] (so Stage 2 domains subscribe to
//! domain events and register intent/Esc callbacks during `install(cx)` without ever editing
//! `205` parent files), and every typed slot factory.

use std::cell::RefCell;
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;
use workbench_core::layout::RightPanelTab;
use workbench_core::model::{InteractionCard, TranscriptItem};

use crate::store::UiStore;
use crate::window::SettingsSection;

use super::intent::UiIntent;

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

/// Port provided by `209` (`features/cards`) and consumed by `207` (`features/transcript`)
/// and `211` (`features/workspace`).
pub trait CardRenderPort {
    fn render_interaction_card(&self, cx: &FeatureCtx, card: &InteractionCard) -> AnyElement;
    fn render_transcript_card(&self, cx: &FeatureCtx, item: &TranscriptItem) -> Option<AnyElement>;
}

/// Port provided by `210` (`features/message_extras`) and consumed by `207` (`features/transcript`)
/// and `shell/overlays.rs`.
pub trait MessageExtrasPort {
    fn render_message_extras(
        &self,
        cx: &FeatureCtx,
        thread_id: &str,
        item: &TranscriptItem,
    ) -> Option<AnyElement>;
    fn render_lightbox_overlay(&self, cx: &FeatureCtx) -> Option<AnyElement>;
}

/// Port provided by `210` (`features/message_extras`) for the Prompt Anchor Rail slot.
pub trait RailSlotPort {
    fn render_prompt_rail(&self, cx: &FeatureCtx) -> Option<AnyElement>;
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
    pub palette_commands: Rc<PaletteCommandRegistry>,
    pub event_observers: Rc<EventObserverRegistry>,
    pub intent_handlers: Rc<IntentHandlerRegistry>,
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
