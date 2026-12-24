//! Frozen in-window thread drag payload and 6 DIP slop platform hook (`WO-200 §5.3`).
//!
//! `206` (sidebar) constructs drag payloads exclusively via [`thread_drag_value`],
//! `208` (composer) downcasts [`DraggedThreadRef`], and `216` (platform) installs
//! the native 6 DIP drag-slop hook without touching `206` or `208`.

use std::sync::{OnceLock, RwLock};

use nsh_core::drag::DragValue;
use workbench_core::model::ThreadReference;

/// Business drag initiation threshold for sidebar thread rows (`WO-200 §5.3`).
pub const THREAD_DRAG_SLOP_DIP: f32 = 6.0;

/// Hook registered by `216` to attach the native 6 DIP slop threshold onto a [`DragValue`].
pub type ThreadDragSlopHook = fn(DragValue, f32) -> DragValue;

static SLOP_HOOK: OnceLock<RwLock<Option<ThreadDragSlopHook>>> = OnceLock::new();

fn slop_hook_cell() -> &'static RwLock<Option<ThreadDragSlopHook>> {
    SLOP_HOOK.get_or_init(|| RwLock::new(None))
}

/// Registers (or replaces) the platform drag-slop customization hook (owned by `216`).
pub fn set_thread_drag_slop_hook(hook: Option<ThreadDragSlopHook>) {
    if let Ok(mut guard) = slop_hook_cell().write() {
        *guard = hook;
    }
}

/// Single authoritative cross-pane drag payload carrying a [`ThreadReference`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedThreadRef(pub ThreadReference);

/// Builds the [`DragValue`] for a draggable sidebar thread row, applying `216`'s
/// registered 6 DIP slop hook when present.
pub fn thread_drag_value(reference: ThreadReference) -> DragValue {
    let base = DragValue::new(DraggedThreadRef(reference));
    let hook = slop_hook_cell().read().ok().and_then(|g| *g);
    match hook {
        Some(apply_slop) => apply_slop(base, THREAD_DRAG_SLOP_DIP),
        None => base,
    }
}

#[cfg(test)]
mod tests {
    use workbench_core::model::HarnessKind;

    use super::*;

    #[test]
    fn thread_drag_value_round_trips_and_invokes_slop_hook() {
        let reference = ThreadReference::local("thr-1", "调试会话", HarnessKind::Codex);
        let value = thread_drag_value(reference.clone());
        let extracted = value
            .downcast_ref::<DraggedThreadRef>()
            .expect("DragValue should carry DraggedThreadRef");
        assert_eq!(extracted.0, reference);

        fn identity_slop(v: DragValue, slop: f32) -> DragValue {
            assert!((slop - THREAD_DRAG_SLOP_DIP).abs() < f32::EPSILON);
            v
        }

        set_thread_drag_slop_hook(Some(identity_slop));
        let hooked = thread_drag_value(reference.clone());
        assert_eq!(
            hooked.downcast_ref::<DraggedThreadRef>().map(|d| &d.0),
            Some(&reference)
        );
        set_thread_drag_slop_hook(None);
    }
}
