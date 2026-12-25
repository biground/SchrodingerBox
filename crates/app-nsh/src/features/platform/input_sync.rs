//! Cross-platform `Input::insert_text` atomic insertion & single-undo boundary contract alignment
//! across Windows (`WO-202` `ITextServices2`), Linux GTK4 (`GtkTextBuffer`), and macOS AppKit
//! (`NSTextView`) (`WO-200 §1.1`, `WO-216`).

use nsh_core::text_edit::pasted;

/// Desktop platform backend hosting native `Input::insert_text`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopPlatform {
    Windows,
    LinuxGtk4,
    MacOsAppKit,
}

impl DesktopPlatform {
    pub const ALL: [Self; 3] = [Self::Windows, Self::LinuxGtk4, Self::MacOsAppKit];

    /// Current compile-time target platform.
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOsAppKit
        }
        #[cfg(target_os = "linux")]
        {
            Self::LinuxGtk4
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Self::Windows
        }
    }
}

/// Native single-undo-step isolation mechanism verified on each desktop backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UndoBoundaryStrategy {
    /// Windows `ITextServices2` / RichEdit (`TM_MULTILEVELUNDO`): paired `EM_STOPGROUPTYPING`
    /// before and after `EM_REPLACESEL(wParam = 1)` (`WO-202`).
    PairedStopGroupTyping,
    /// Linux GTK4 multiline `GtkTextBuffer`: `begin_user_action()` / `end_user_action()`
    /// wrapping selection delete + `insert_interactive_at_cursor`.
    GtkUserAction,
    /// macOS AppKit `NSTextView`: paired `breakUndoCoalescing()` before and after
    /// `shouldChangeTextInRange` + `replaceCharactersInRange` + `didChangeText`.
    PairedBreakUndoCoalescing,
}

/// Verified cross-platform invariants for `Command::InsertText` across all three desktop backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InsertTextPlatformSemantics {
    pub platform: DesktopPlatform,
    pub undo_strategy: UndoBoundaryStrategy,
    pub rejects_read_only: bool,
    pub rejects_ime_composition: bool,
    pub normalizes_via_core_pasted: bool,
    pub single_undo_step_multiline: bool,
    pub guards_zero_room_noop: bool,
}

/// Returns the verified native `Command::InsertText` contract for `platform`.
pub const fn platform_insert_text_semantics(
    platform: DesktopPlatform,
) -> InsertTextPlatformSemantics {
    match platform {
        DesktopPlatform::Windows => InsertTextPlatformSemantics {
            platform,
            undo_strategy: UndoBoundaryStrategy::PairedStopGroupTyping,
            rejects_read_only: true,
            rejects_ime_composition: true,
            normalizes_via_core_pasted: true,
            single_undo_step_multiline: true,
            guards_zero_room_noop: true,
        },
        DesktopPlatform::LinuxGtk4 => InsertTextPlatformSemantics {
            platform,
            undo_strategy: UndoBoundaryStrategy::GtkUserAction,
            rejects_read_only: true,
            rejects_ime_composition: true,
            normalizes_via_core_pasted: true,
            single_undo_step_multiline: true,
            guards_zero_room_noop: true,
        },
        DesktopPlatform::MacOsAppKit => InsertTextPlatformSemantics {
            platform,
            undo_strategy: UndoBoundaryStrategy::PairedBreakUndoCoalescing,
            rejects_read_only: true,
            rejects_ime_composition: true,
            normalizes_via_core_pasted: true,
            single_undo_step_multiline: true,
            guards_zero_room_noop: true,
        },
    }
}

/// Reason an atomic `Input::insert_text` request must be skipped without emitting `ChangeText`
/// or mutating the native undo/redo history (`WO-200 §1.1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertTextSkipReason {
    ReadOnly,
    Composing,
    ContainsNul,
    InvalidSelection,
    ZeroRoomNoOp,
}

/// Pre-flight validated plan for a single atomic `ElementRef::insert_text` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertTextPlan {
    /// Normalized replacement string fitted to `max_length` (safe to pass to `insert_text`).
    pub fitted_text: String,
    /// Full post-insertion buffer text.
    pub next_value: String,
    /// Post-insertion caret offset in UTF-16 code units.
    pub next_caret_utf16: u32,
    /// Whether the candidate had to be truncated by `max_length`.
    pub truncated: bool,
}

/// Maps a UTF-16 code-unit offset to an exact UTF-8 byte boundary in `text`, returning `None`
/// if `utf16_offset` is out of bounds or splits a UTF-16 surrogate pair.
pub fn utf16_offset_to_byte(text: &str, utf16_offset: u32) -> Option<usize> {
    let target = utf16_offset as usize;
    let mut acc = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if acc == target {
            return Some(byte_idx);
        }
        acc += ch.len_utf16();
        if acc > target {
            return None;
        }
    }
    (acc == target).then_some(text.len())
}

/// Computes the UTF-16 code-unit length of `text`.
pub fn utf16_len(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

/// Validates and plans a single atomic `Input::insert_text` operation matching the unified
/// Windows / Linux GTK4 / macOS AppKit contract (`WO-200 §1.1`).
///
/// Guarantees:
/// - Read-only inputs and active IME compositions are rejected without side effects.
/// - Candidates containing NUL (`'\0'`) are rejected before hitting native Win32/GTK/AppKit APIs.
/// - Line endings follow [`nsh_core::text_edit::pasted`] (`multiline = false` flattens newlines).
/// - `selection_utf16` is validated against exact UTF-16 character boundaries (no split surrogates).
/// - `max_length_chars` clips by Unicode scalar value count without splitting multi-byte chars or
///   surrogate pairs; zero remaining room with an empty selection returns `ZeroRoomNoOp` so the
///   caller never emits a spurious `ChangeText` or pollutes the undo stack.
#[allow(clippy::too_many_arguments)]
pub fn plan_atomic_insert(
    current: &str,
    selection_utf16: (u32, u32),
    candidate: &str,
    multiline: bool,
    max_length_chars: Option<usize>,
    editable: bool,
    is_composing: bool,
) -> Result<InsertTextPlan, InsertTextSkipReason> {
    if !editable {
        return Err(InsertTextSkipReason::ReadOnly);
    }
    if is_composing {
        return Err(InsertTextSkipReason::Composing);
    }
    if candidate.contains('\0') {
        return Err(InsertTextSkipReason::ContainsNul);
    }

    let (sel_start, sel_end) = if selection_utf16.0 <= selection_utf16.1 {
        selection_utf16
    } else {
        (selection_utf16.1, selection_utf16.0)
    };
    let start_byte =
        utf16_offset_to_byte(current, sel_start).ok_or(InsertTextSkipReason::InvalidSelection)?;
    let end_byte =
        utf16_offset_to_byte(current, sel_end).ok_or(InsertTextSkipReason::InvalidSelection)?;

    let before = &current[..start_byte];
    let after = &current[end_byte..];
    let normalized = pasted(candidate, multiline);

    let (fitted_text, truncated) = match max_length_chars {
        Some(max) => {
            let kept_chars = before.chars().count() + after.chars().count();
            let room = max.saturating_sub(kept_chars);
            let mut fitted = String::new();
            let mut count = 0usize;
            let mut clipped = false;
            for ch in normalized.chars() {
                if count >= room {
                    clipped = true;
                    break;
                }
                fitted.push(ch);
                count += 1;
            }
            (fitted, clipped)
        }
        None => (normalized, false),
    };

    if fitted_text.is_empty() && start_byte == end_byte {
        return Err(InsertTextSkipReason::ZeroRoomNoOp);
    }

    let next_caret_utf16 = sel_start + utf16_len(&fitted_text);
    let mut next_value = String::with_capacity(before.len() + fitted_text.len() + after.len());
    next_value.push_str(before);
    next_value.push_str(&fitted_text);
    next_value.push_str(after);

    Ok(InsertTextPlan {
        fitted_text,
        next_value,
        next_caret_utf16,
        truncated,
    })
}

/// Deterministic reference simulator verifying the cross-platform single-undo-boundary invariant
/// (`WO-200 §1.1`: typing A -> atomic insert candidate -> typing B yields 3 distinct undo steps,
/// and invalid/zero-room inserts never emit a change or alter history).
#[derive(Debug, Clone)]
pub struct AtomicUndoSimulator {
    value: String,
    selection_utf16: (u32, u32),
    editable: bool,
    composing: bool,
    multiline: bool,
    max_length_chars: Option<usize>,
    undo_stack: Vec<(String, (u32, u32))>,
    redo_stack: Vec<(String, (u32, u32))>,
    typing_group_open: bool,
    change_count: usize,
}

impl AtomicUndoSimulator {
    pub fn new(multiline: bool, max_length_chars: Option<usize>) -> Self {
        Self {
            value: String::new(),
            selection_utf16: (0, 0),
            editable: true,
            composing: false,
            multiline,
            max_length_chars,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            typing_group_open: false,
            change_count: 0,
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn selection_utf16(&self) -> (u32, u32) {
        self.selection_utf16
    }

    pub fn change_count(&self) -> usize {
        self.change_count
    }

    pub fn set_editable(&mut self, editable: bool) {
        self.editable = editable;
    }

    pub fn set_composing(&mut self, composing: bool) {
        self.composing = composing;
    }

    pub fn set_selection(&mut self, start: u32, end: u32) {
        self.selection_utf16 = (start, end);
        self.typing_group_open = false;
    }

    /// Simulates ordinary keyboard typing (coalesced into one typing group until broken).
    pub fn type_text(&mut self, text: &str) -> Result<(), InsertTextSkipReason> {
        let plan = plan_atomic_insert(
            &self.value,
            self.selection_utf16,
            text,
            self.multiline,
            self.max_length_chars,
            self.editable,
            self.composing,
        )?;
        if !self.typing_group_open {
            self.undo_stack
                .push((self.value.clone(), self.selection_utf16));
            self.typing_group_open = true;
        }
        self.redo_stack.clear();
        self.value = plan.next_value;
        self.selection_utf16 = (plan.next_caret_utf16, plan.next_caret_utf16);
        self.change_count += 1;
        Ok(())
    }

    /// Simulates `Command::InsertText` with paired undo-coalescing boundaries before and after.
    pub fn insert_text(&mut self, text: &str) -> Result<InsertTextPlan, InsertTextSkipReason> {
        let plan = plan_atomic_insert(
            &self.value,
            self.selection_utf16,
            text,
            self.multiline,
            self.max_length_chars,
            self.editable,
            self.composing,
        )?;
        // Break any preceding typing group before inserting, push one atomic undo record, and
        // immediately break coalescing again so subsequent typing starts a fresh undo group.
        self.typing_group_open = false;
        self.undo_stack
            .push((self.value.clone(), self.selection_utf16));
        self.redo_stack.clear();
        self.value = plan.next_value.clone();
        self.selection_utf16 = (plan.next_caret_utf16, plan.next_caret_utf16);
        self.change_count += 1;
        Ok(plan)
    }

    pub fn undo(&mut self) -> bool {
        self.typing_group_open = false;
        let Some((prev_value, prev_sel)) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack
            .push((self.value.clone(), self.selection_utf16));
        self.value = prev_value;
        self.selection_utf16 = prev_sel;
        self.change_count += 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        self.typing_group_open = false;
        let Some((next_value, next_sel)) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack
            .push((self.value.clone(), self.selection_utf16));
        self.value = next_value;
        self.selection_utf16 = next_sel;
        self.change_count += 1;
        true
    }
}
