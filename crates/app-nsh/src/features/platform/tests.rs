//! Unit tests for `WO-216` cross-platform hooks, wheel/slop routing, atomic input alignment,
//! Linux GTK4 material/scaling fallback, macOS Dock/shortcuts, and CI/packaging pre-adaptation.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use nsh_core::color::{Hsla, rgb};
use nsh_core::desktop::QuitMode;
use nsh_core::drag::DragValue;
use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::geometry::px;
use nsh_core::input::WheelDecision;
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{HarnessKind, ThreadReference, WorkbenchStore};
use workbench_core::process::LifecycleMode;
use workbench_core::theme::ThemeMode;

use crate::contracts::viewport::test_latency_telemetry_lock;
use crate::contracts::{
    DraggedThreadRef, FeatureCtx, THREAD_DRAG_SLOP_DIP, WindowScope, apply_table_viewport_hook,
    set_table_viewport_context_hook, set_table_viewport_hook, set_thread_drag_slop_hook,
    thread_drag_value,
};
use crate::features::build_feature_ports;
use crate::shell::shortcuts::{
    GlobalShellShortcut, GlobalShortcutDecision, ShellShortcutGuard, decide_global_shell_shortcut,
};
use crate::store::UiStore;
use crate::theme::{GlassRole, UiPreferences};
use crate::window::{Backdrop, DualWindowCloseTarget, Tiling, WindowDecorations};

use super::input_sync::{
    AtomicUndoSimulator, DesktopPlatform, InsertTextSkipReason, UndoBoundaryStrategy,
    plan_atomic_insert, platform_insert_text_semantics, utf16_len, utf16_offset_to_byte,
};
use super::linux::{
    LinuxDisplayServer, LinuxGpuMode, MIN_PROSE_CONTRAST_RATIO, composite_prose_contrast,
    detect_display_server, detect_gpu_mode, linux_glass_style, linux_glass_with_contrast_guard,
    linux_pipeline_label, linux_window_decorations, normalize_gtk_scale_factor,
    resolve_linux_surface_profile,
};
use super::macos::{
    MacOsDockReopenPlan, PrimaryModifier, format_shortcut_hint, handle_dock_reopen,
    is_primary_shortcut_modifier, plan_macos_dock_reopen, plan_macos_last_window_close,
    primary_shortcut_modifiers,
};
use super::wheel::{
    DEFAULT_FRAMEWORK_DRAG_SLOP_DIP, apply_thread_drag_slop, effective_drag_slop_dip,
    evaluate_table_wheel, should_start_drag,
};

struct HookResetGuard;

impl Drop for HookResetGuard {
    fn drop(&mut self) {
        set_table_viewport_hook(None);
        set_table_viewport_context_hook(None);
        set_thread_drag_slop_hook(None);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/app-nsh should sit two levels under workspace root")
        .to_path_buf()
}

#[test]
fn table_horizontal_wheel_single_swap_passes_no_overflow_and_consumes_edges() {
    // 1. No horizontal overflow (<= 0.5 DIP): always passes to outer vertical scroll,
    //    even with Shift held or horizontal dx.
    assert_eq!(
        evaluate_table_wheel(0.0, 48.0, true, 0.0, 0.0),
        WheelDecision::Pass
    );
    assert_eq!(
        evaluate_table_wheel(0.0, 48.0, true, 0.5, 0.0),
        WheelDecision::Pass
    );
    assert_eq!(
        evaluate_table_wheel(24.0, 0.0, false, 0.5, 0.0),
        WheelDecision::Pass
    );

    // 2. Non-finite input or sub-epsilon motion passes cleanly.
    assert_eq!(
        evaluate_table_wheel(f32::NAN, 16.0, true, 200.0, 20.0),
        WheelDecision::Pass
    );
    assert_eq!(
        evaluate_table_wheel(0.005, 0.005, true, 200.0, 20.0),
        WheelDecision::Pass
    );

    // 3. Overflowing table (> 0.5 DIP): Shift + pure vertical swaps once to horizontal.
    assert_eq!(
        evaluate_table_wheel(0.0, 40.0, true, 200.0, 30.0),
        WheelDecision::MoveTo(px(70.0))
    );
    assert_eq!(
        evaluate_table_wheel(0.0, -25.0, true, 200.0, 30.0),
        WheelDecision::MoveTo(px(5.0))
    );

    // 4. Pure vertical without Shift passes to outer vertical transcript scroll.
    assert_eq!(
        evaluate_table_wheel(0.0, 40.0, false, 200.0, 30.0),
        WheelDecision::Pass
    );
    // Vertically dominant diagonal also passes even with Shift held.
    assert_eq!(
        evaluate_table_wheel(10.0, 40.0, true, 200.0, 30.0),
        WheelDecision::Pass
    );

    // 5. Equal diagonal (|dx| == |dy|) moves horizontally by dx only, never adding dy
    //    and never double-swapping when Shift is held.
    assert_eq!(
        evaluate_table_wheel(18.0, 18.0, false, 200.0, 30.0),
        WheelDecision::MoveTo(px(48.0))
    );
    assert_eq!(
        evaluate_table_wheel(18.0, 18.0, true, 200.0, 30.0),
        WheelDecision::MoveTo(px(48.0))
    );

    // 6. Clamps at both edges and cleanly consumes boundary deltas (no fallthrough).
    assert_eq!(
        evaluate_table_wheel(0.0, 100.0, true, 120.0, 80.0),
        WheelDecision::MoveTo(px(120.0))
    );
    assert_eq!(
        evaluate_table_wheel(0.0, 40.0, true, 120.0, 120.0),
        WheelDecision::ConsumeEdge
    );
    assert_eq!(
        evaluate_table_wheel(40.0, 0.0, false, 120.0, 120.0),
        WheelDecision::ConsumeEdge
    );
    assert_eq!(
        evaluate_table_wheel(0.0, -40.0, true, 120.0, 0.0),
        WheelDecision::ConsumeEdge
    );
    assert_eq!(
        evaluate_table_wheel(-40.0, 0.0, false, 120.0, 0.0),
        WheelDecision::ConsumeEdge
    );
}

#[test]
fn thread_drag_slop_is_exactly_6_dip_while_other_controls_keep_4_dip_default() {
    let _lock = test_latency_telemetry_lock();
    let _reset = HookResetGuard;

    set_thread_drag_slop_hook(Some(apply_thread_drag_slop));

    let reference = ThreadReference::local("thr-216", "平台适配测试会话", HarnessKind::Codex);
    let thread_drag = thread_drag_value(reference.clone());
    assert_eq!(
        thread_drag.downcast_ref::<DraggedThreadRef>().map(|d| &d.0),
        Some(&reference)
    );
    assert_eq!(thread_drag.slop(), Some(px(THREAD_DRAG_SLOP_DIP)));
    assert!((effective_drag_slop_dip(&thread_drag) - 6.0).abs() < f32::EPSILON);

    // Threshold verification: 3.9, 4.0, 5.9 DIP do NOT start thread drag; 6.0 and 7.0 DO.
    assert!(!should_start_drag(&thread_drag, 3.9, 0.0));
    assert!(!should_start_drag(&thread_drag, 4.0, 0.0));
    assert!(!should_start_drag(&thread_drag, 5.9, 0.0));
    assert!(!should_start_drag(&thread_drag, 4.1, 4.1)); // hypot ~= 5.798 < 6.0
    assert!(should_start_drag(&thread_drag, 6.0, 0.0));
    assert!(should_start_drag(&thread_drag, 0.0, -6.0));
    assert!(should_start_drag(&thread_drag, 7.0, 0.0));
    assert!(should_start_drag(&thread_drag, 3.6, 4.8)); // 3-4-5 triangle * 1.2 == 6.0

    // Non-thread controls keep the untouched 4 DIP framework default threshold.
    let other_control_drag = DragValue::new("splitter-or-card-item");
    assert_eq!(other_control_drag.slop(), None);
    assert!(
        (effective_drag_slop_dip(&other_control_drag) - DEFAULT_FRAMEWORK_DRAG_SLOP_DIP).abs()
            < f32::EPSILON
    );
    assert!(!should_start_drag(&other_control_drag, 3.9, 0.0));
    assert!(should_start_drag(&other_control_drag, 4.0, 0.0));
    assert!(should_start_drag(&other_control_drag, 5.9, 0.0));
}

#[test]
fn cross_platform_insert_text_semantics_and_single_undo_boundary_align() {
    // Verify all three desktop backends enforce unified atomic insertion invariants.
    for platform in DesktopPlatform::ALL {
        let sem = platform_insert_text_semantics(platform);
        assert!(sem.rejects_read_only);
        assert!(sem.rejects_ime_composition);
        assert!(sem.normalizes_via_core_pasted);
        assert!(sem.single_undo_step_multiline);
        assert!(sem.guards_zero_room_noop);
    }
    assert_eq!(
        platform_insert_text_semantics(DesktopPlatform::Windows).undo_strategy,
        UndoBoundaryStrategy::PairedStopGroupTyping
    );
    assert_eq!(
        platform_insert_text_semantics(DesktopPlatform::LinuxGtk4).undo_strategy,
        UndoBoundaryStrategy::GtkUserAction
    );
    assert_eq!(
        platform_insert_text_semantics(DesktopPlatform::MacOsAppKit).undo_strategy,
        UndoBoundaryStrategy::PairedBreakUndoCoalescing
    );

    // UTF-16 boundary check with ASCII + surrogate emoji + CJK: "A😀中".
    let sample = "A😀中";
    assert_eq!(utf16_len(sample), 4);
    assert_eq!(utf16_offset_to_byte(sample, 0), Some(0));
    assert_eq!(utf16_offset_to_byte(sample, 1), Some(1));
    assert_eq!(utf16_offset_to_byte(sample, 2), None); // inside 😀 surrogate pair
    assert_eq!(utf16_offset_to_byte(sample, 3), Some(5));
    assert_eq!(utf16_offset_to_byte(sample, 4), Some(8));

    // WO-200 §1.1 regression sequence: type A -> insert "中😀\n文" -> type B -> 3x undo -> 3x redo.
    let mut sim = AtomicUndoSimulator::new(true, None);
    sim.type_text("A").unwrap();
    let inserted = sim.insert_text("中😀\n文").unwrap();
    assert_eq!(inserted.fitted_text, "中😀\n文");
    assert_eq!(sim.value(), "A中😀\n文");
    assert_eq!(sim.selection_utf16(), (6, 6)); // A(1) + 中(1) + 😀(2) + \n(1) + 文(1)
    sim.type_text("B").unwrap();
    assert_eq!(sim.value(), "A中😀\n文B");
    assert_eq!(sim.change_count(), 3);

    // 3x Undo walks back cleanly one group at a time.
    assert!(sim.undo());
    assert_eq!(sim.value(), "A中😀\n文");
    assert!(sim.undo());
    assert_eq!(sim.value(), "A");
    assert!(sim.undo());
    assert_eq!(sim.value(), "");
    assert!(!sim.undo());

    // 3x Redo walks forward in exact reverse order.
    assert!(sim.redo());
    assert_eq!(sim.value(), "A");
    assert!(sim.redo());
    assert_eq!(sim.value(), "A中😀\n文");
    assert!(sim.redo());
    assert_eq!(sim.value(), "A中😀\n文B");
    assert!(!sim.redo());

    // Read-only, active IME composition, NUL, and zero-room max_length never emit changes or
    // pollute the undo stack.
    let before_changes = sim.change_count();
    sim.set_editable(false);
    assert_eq!(sim.insert_text("X"), Err(InsertTextSkipReason::ReadOnly));
    sim.set_editable(true);
    sim.set_composing(true);
    assert_eq!(sim.insert_text("X"), Err(InsertTextSkipReason::Composing));
    sim.set_composing(false);
    assert_eq!(
        sim.insert_text("bad\0nul"),
        Err(InsertTextSkipReason::ContainsNul)
    );
    assert_eq!(sim.change_count(), before_changes);

    // Zero-room max_length guard + mid-string selection replacement + single-line flattening.
    let mut capped = AtomicUndoSimulator::new(false, Some(3));
    capped.type_text("A😀").unwrap(); // 2 chars ("A", "😀"), room = 1 char
    let plan = capped.insert_text("中\n文").unwrap();
    assert_eq!(plan.fitted_text, "中");
    assert!(plan.truncated);
    assert_eq!(capped.value(), "A😀中");
    let changes_at_cap = capped.change_count();
    assert_eq!(
        capped.insert_text("overflow"),
        Err(InsertTextSkipReason::ZeroRoomNoOp)
    );
    assert_eq!(capped.change_count(), changes_at_cap);

    // Mid-string selection replacement keeps both flanks intact.
    let mid = plan_atomic_insert("hello world", (6, 11), "NSH", true, None, true, false).unwrap();
    assert_eq!(mid.next_value, "hello NSH");
    assert_eq!(mid.next_caret_utf16, 9);
}

#[test]
fn linux_gtk4_material_fallback_contrast_decorations_and_scaling() {
    // 1. All 4 GlassRoles on Linux GTK4 have blur == None and match the approved WO-200 §4 alpha table.
    let expected = [
        (GlassRole::Dock, 0.92_f32, 0.94_f32),
        (GlassRole::Palette, 0.94_f32, 0.96_f32),
        (GlassRole::Monitor, 0.94_f32, 0.96_f32),
        (GlassRole::Drawer, 0.93_f32, 0.95_f32),
    ];
    let black = Hsla::from(rgb(0x000000));
    let white = Hsla::from(rgb(0xffffff));

    for (role, dark_a, light_a) in expected {
        let dark_glass = linux_glass_style(role, true, false);
        assert_eq!(dark_glass.blur, None);
        assert!((dark_glass.tint.a - dark_a).abs() < 0.001);

        let light_glass = linux_glass_style(role, false, false);
        assert_eq!(light_glass.blur, None);
        assert!((light_glass.tint.a - light_a).abs() < 0.001);

        let opaque_glass = linux_glass_style(role, true, true);
        assert_eq!(opaque_glass.blur, None);
        assert!((opaque_glass.tint.a - 1.0).abs() < 0.001);

        // Contrast-guarded Linux glass MUST maintain >= 4.5:1 normal-prose contrast against both
        // pure black and pure white worst-case backgrounds in dark & light themes.
        for dark in [true, false] {
            let guarded = linux_glass_with_contrast_guard(role, dark, false);
            assert_eq!(guarded.blur, None);
            assert!(
                composite_prose_contrast(&guarded, dark, black) >= MIN_PROSE_CONTRAST_RATIO,
                "role {role:?} dark={dark} failed black-bg contrast"
            );
            assert!(
                composite_prose_contrast(&guarded, dark, white) >= MIN_PROSE_CONTRAST_RATIO,
                "role {role:?} dark={dark} failed white-bg contrast"
            );
        }
    }

    // 2. Display server & GPU fallback detection.
    assert_eq!(
        detect_display_server(Some("wayland-0"), Some(":0"), Some("wayland")),
        LinuxDisplayServer::Wayland
    );
    assert_eq!(
        detect_display_server(None, Some(":0"), Some("x11")),
        LinuxDisplayServer::X11
    );
    assert_eq!(
        detect_display_server(None, None, None),
        LinuxDisplayServer::Headless
    );
    assert_eq!(
        detect_gpu_mode(Some("cairo"), None),
        LinuxGpuMode::SoftwareFallback
    );
    assert_eq!(
        detect_gpu_mode(None, Some("1")),
        LinuxGpuMode::SoftwareFallback
    );
    assert_eq!(
        detect_gpu_mode(Some("ngl"), None),
        LinuxGpuMode::Accelerated
    );

    // 3. Fractional scaling (Wayland keeps fractional 1.25/1.5/1.75; X11 rounds integer).
    assert!((normalize_gtk_scale_factor(1.25, LinuxDisplayServer::Wayland) - 1.25).abs() < 0.001);
    assert!((normalize_gtk_scale_factor(1.5, LinuxDisplayServer::Wayland) - 1.5).abs() < 0.001);
    assert!((normalize_gtk_scale_factor(1.75, LinuxDisplayServer::Wayland) - 1.75).abs() < 0.001);
    assert!((normalize_gtk_scale_factor(1.5, LinuxDisplayServer::X11) - 2.0).abs() < 0.001);
    assert!(
        (normalize_gtk_scale_factor(f32::NAN, LinuxDisplayServer::Wayland) - 1.0).abs() < 0.001
    );

    // 4. Wayland forces CSD custom chrome & secondary titlebar; X11 keeps SSD; diagnostics NEVER
    //    claim "Dual Kawase".
    let wayland_profile = resolve_linux_surface_profile(
        LinuxDisplayServer::Wayland,
        LinuxGpuMode::Accelerated,
        1.5,
        WindowChromeMode::Native,
        false,
        Tiling::default(),
    );
    assert_eq!(
        wayland_profile.decorations,
        linux_window_decorations(LinuxDisplayServer::Wayland, Tiling::default())
    );
    assert_eq!(wayland_profile.chrome_mode, WindowChromeMode::Custom);
    assert!(wayland_profile.secondary_custom_titlebar);
    assert_eq!(wayland_profile.backdrop, Backdrop::Acrylic);
    assert!(!wayland_profile.pipeline_label.contains("Kawase"));

    let x11_sw_profile = resolve_linux_surface_profile(
        LinuxDisplayServer::X11,
        LinuxGpuMode::SoftwareFallback,
        1.25,
        WindowChromeMode::Native,
        false,
        Tiling::default(),
    );
    assert_eq!(x11_sw_profile.decorations, WindowDecorations::Server);
    assert_eq!(x11_sw_profile.chrome_mode, WindowChromeMode::Native);
    assert!(!x11_sw_profile.secondary_custom_titlebar);
    assert!(x11_sw_profile.opaque_forced);
    assert_eq!(x11_sw_profile.backdrop, Backdrop::Opaque);
    assert_eq!(
        x11_sw_profile.pipeline_label,
        linux_pipeline_label(
            LinuxDisplayServer::X11,
            LinuxGpuMode::SoftwareFallback,
            true
        )
    );
    assert!(!x11_sw_profile.pipeline_label.contains("Kawase"));
}

#[test]
fn macos_cmd_vs_ctrl_shortcuts_dock_reopen_and_last_window_close_policies() {
    // 1. Primary modifier polarity & keycap formatting.
    assert_eq!(PrimaryModifier::for_target(true), PrimaryModifier::Cmd);
    assert_eq!(PrimaryModifier::for_target(false), PrimaryModifier::Ctrl);

    let mac_cmd = primary_shortcut_modifiers(true, false, false);
    let win_ctrl = primary_shortcut_modifiers(false, false, false);
    assert!(is_primary_shortcut_modifier(&mac_cmd, true));
    assert!(!is_primary_shortcut_modifier(&win_ctrl, true));
    assert!(is_primary_shortcut_modifier(&win_ctrl, false));
    assert!(!is_primary_shortcut_modifier(&mac_cmd, false));

    // Both Cmd+K and Ctrl+K resolve through shell's unified global shortcut guard.
    let clear = ShellShortcutGuard::default();
    assert_eq!(
        decide_global_shell_shortcut("k", &mac_cmd, clear),
        GlobalShortcutDecision::Trigger(GlobalShellShortcut::ToggleCommandPalette)
    );
    assert_eq!(
        decide_global_shell_shortcut(",", &mac_cmd, clear),
        GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenSettings)
    );
    assert_eq!(format_shortcut_hint(true, false, false, "k"), "⌘K");
    assert_eq!(format_shortcut_hint(true, true, false, "n"), "⇧⌘N");
    assert_eq!(format_shortcut_hint(false, false, false, "k"), "Ctrl+K");
    assert_eq!(
        format_shortcut_hint(false, true, false, "n"),
        "Ctrl+Shift+N"
    );

    // 2. macOS Dock reopen state machine.
    assert_eq!(
        plan_macos_dock_reopen(false, true, false),
        MacOsDockReopenPlan::ReopenClosedMain {
            reopen_settings: false,
        }
    );
    assert_eq!(
        plan_macos_dock_reopen(true, true, false),
        MacOsDockReopenPlan::RestoreHiddenMain {
            reopen_settings: false,
        }
    );
    assert_eq!(
        plan_macos_dock_reopen(true, false, false),
        MacOsDockReopenPlan::FocusExistingMain
    );
    assert_eq!(
        plan_macos_dock_reopen(false, true, true),
        MacOsDockReopenPlan::IgnoreShuttingDown
    );

    // Live UiStore Dock reopen behavior (restores hidden/closed main window, honors shutdown seal).
    let rt = Runtime::default();
    let _entered = rt.enter();
    let (_owner, ()) = create_root(|| {});
    let store = UiStore::new(
        WorkbenchStore::empty_state(),
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1440.0,
        900.0,
        false,
        None,
        false,
        false,
    );
    let restore_hits = Rc::new(std::cell::Cell::new(0usize));
    {
        let hits = Rc::clone(&restore_hits);
        *store.restore_workbench_hook.borrow_mut() = Some(Rc::new(move || {
            hits.set(hits.get() + 1);
        }));
    }
    store.signals.workbench_open.set(false);
    store.signals.main_window_hidden.set(true);
    assert!(handle_dock_reopen(&store));
    assert!(store.signals.workbench_open.get_untracked());
    assert!(!store.signals.main_window_hidden.get_untracked());
    assert_eq!(restore_hits.get(), 1);

    store.signals.shutdown_closing.set(true);
    store.signals.workbench_open.set(false);
    assert!(!handle_dock_reopen(&store));
    assert!(!store.signals.workbench_open.get_untracked());
    assert_eq!(restore_hits.get(), 1);

    // 3. macOS last-window-closed policy keeps QuitMode::Explicit in all modes (`R2-01`).
    let bg_close = plan_macos_last_window_close(LifecycleMode::BackgroundHost, true, false);
    assert_eq!(bg_close.quit_mode, QuitMode::Explicit);
    assert!(bg_close.stay_resident_in_dock);
    assert_eq!(
        bg_close.close_plan.target,
        DualWindowCloseTarget::MainWindow
    );
    assert!(bg_close.close_plan.flush_main_draft);
    assert!(bg_close.close_plan.close_settings_window);
    assert!(bg_close.close_plan.update_tray_hidden);
    assert!(!bg_close.close_plan.quit_app);
    assert!(!bg_close.close_plan.auto_reopen_settings_on_restore);

    let coupled_close = plan_macos_last_window_close(LifecycleMode::DesktopCoupled, false, false);
    assert_eq!(coupled_close.quit_mode, QuitMode::Explicit);
    assert!(!coupled_close.stay_resident_in_dock);
    assert!(coupled_close.close_plan.flush_main_draft);
    assert!(coupled_close.close_plan.quit_app);

    let cmd_q_close = plan_macos_last_window_close(LifecycleMode::BackgroundHost, true, true);
    assert_eq!(cmd_q_close.quit_mode, QuitMode::Explicit);
    assert!(!cmd_q_close.stay_resident_in_dock);
    assert!(cmd_q_close.close_plan.quit_app);
}

#[test]
fn ci_and_packaging_scripts_preadapt_nsh_without_breaking_sb_release_pipeline() {
    let root = repo_root();

    let ci_yml = std::fs::read_to_string(root.join(".github/workflows/ci.yml"))
        .expect("ci.yml should be readable");
    assert!(
        ci_yml.contains("libgtk-4-dev"),
        "ci.yml must install GTK4 dev headers for Linux NSH builds"
    );
    assert!(
        ci_yml.contains("libpango1.0-dev") && ci_yml.contains("libcairo2-dev"),
        "ci.yml must install Pango/Cairo dev headers for Linux NSH builds"
    );
    assert!(
        ci_yml.contains("workbench-app-nsh"),
        "ci.yml must check/test workbench-app-nsh"
    );

    let release_yml = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("release.yml should be readable");
    assert!(
        release_yml.contains("libgtk-4-dev"),
        "release.yml must install GTK4 dev headers for Linux workspace --bins build"
    );
    assert!(
        release_yml.contains("sb-nsh"),
        "release.yml must pre-verify sb-nsh binary output"
    );
    assert!(
        release_yml.contains("for bin in sb sb-cli sb-relay; do")
            && release_yml.contains("Exec=sb %U"),
        "release.yml must retain sb as primary release binary until WO-218"
    );

    let ubuntu_sh = std::fs::read_to_string(root.join("scripts/build-ubuntu.sh"))
        .expect("build-ubuntu.sh should be readable");
    assert!(ubuntu_sh.contains("libgtk-4-dev"));
    assert!(ubuntu_sh.contains("sb-nsh"));
    assert!(ubuntu_sh.contains("Exec=sb %U"));

    let macos_sh = std::fs::read_to_string(root.join("scripts/package-macos.sh"))
        .expect("package-macos.sh should be readable");
    assert!(macos_sh.contains("sb-nsh"));
    assert!(macos_sh.contains("<string>sb</string>"));

    let windows_ps1 = std::fs::read_to_string(root.join("scripts/package-windows.ps1"))
        .expect("package-windows.ps1 should be readable");
    assert!(windows_ps1.contains("sb-nsh.exe"));
    assert!(windows_ps1.contains("\"sb.exe\""));

    let windows_iss = std::fs::read_to_string(root.join("scripts/installer-windows.iss"))
        .expect("installer-windows.iss should be readable");
    assert!(windows_iss.contains("sb-nsh.exe"));
    assert!(windows_iss.contains("skipifsourcedoesntexist"));
    assert!(windows_iss.contains("Filename: \"{app}\\sb.exe\""));
}

#[test]
fn platform_install_registers_table_viewport_and_thread_drag_slop_hooks() {
    let _lock = test_latency_telemetry_lock();
    let _reset = HookResetGuard;

    let rt = Runtime::default();
    let _entered = rt.enter();
    let (_owner, ()) = create_root(|| {});

    let store = Rc::new(UiStore::new(
        WorkbenchStore::empty_state(),
        None,
        UiPreferences::default(),
        ThemeMode::Dark,
        WindowChromeMode::Native,
        1440.0,
        900.0,
        false,
        None,
        false,
        false,
    ));
    let ports = Rc::new(build_feature_ports(
        Rc::clone(&store.event_observers),
        Rc::clone(&store.intent_handlers),
        Rc::clone(&*store.preflight_review.borrow()),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let cx = FeatureCtx {
        store: Rc::clone(&store),
        emit: Rc::new(|_| {}),
        ports,
        window_scope: WindowScope::Workbench,
    };

    super::install(&cx);

    // 1. Thread drag slop hook is active and yields exact 6 DIP slop.
    let reference = ThreadReference::local("thr-install", "安装校验", HarnessKind::Codex);
    let dragged = thread_drag_value(reference);
    assert_eq!(dragged.slop(), Some(px(THREAD_DRAG_SLOP_DIP)));

    // 2. Table viewport hook wraps a horizontal scroll cleanly without panicking.
    let wrapped = apply_table_viewport_hook(nsh_core::element::scroll().horizontal());
    let _ = wrapped;

    store.clear_runtime_hooks();
}
