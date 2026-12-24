//! NSH theme v7.2 tokens, persisted `UiPreferences`, non-blocking `ToastController`,
//! keyboard `FocusRingRegistry`, and finite precision `motion` primitives.

pub mod focus;
pub mod motion;
pub mod preferences;
pub mod toast;
pub mod tokens;

pub use focus::{FocusRingRegistry, FocusTarget, with_neutral_focus};
pub use motion::{
    APPROVAL_PRIMARY_BTN_WIDTH, BottomEdgeSweepState, COLD_START_IGNITION_DURATION,
    CORE_BUTTON_SWEEP_DURATION, CRITICALLY_DAMPED_SPRING_RESPONSE, ColdStartIgnitionClaimed,
    ColdStartIgnitionState, ForegroundSignalState, IgnitionSample, PEER_LOCK_FEEDBACK_DURATION,
    POPOVER_PULSE_DURATION, PeerLockFeedbackState, RUNNING_B4, RUNNING_BAR_2X10_SVG,
    RunningBarPose, RunningBarSpec, RunningBars, ShellMotionSnapshot, TURN_START_SWEEP_DURATION,
    TurnStartSweepState, critically_damped_spring, ease_out_cubic, popover_pulse_easing,
    popover_pulse_timing, render_doing_glint, render_running_bars, sample_cubic_bezier,
    sample_popover_pulse_at, sample_running_bars,
};
pub use preferences::{
    CODE_FONT_SIZE_MAX_PX, CODE_FONT_SIZE_MIN_PX, CodeFontSize, ContextualError,
    ContextualRetryKind, DefaultApprovalMode, MAX_SESSION_TABS, MotionPreference,
    NewSessionModelPolicy, PROSE_FONT_SIZE_MAX_PX, PROSE_FONT_SIZE_MIN_PX, ProseFontSize,
    SessionNavMode, THEME_PREFERENCE_FILE, ThemePreferenceState, TurnOutcome, UI_PREFERENCES_FILE,
    UiDensity, UiPreferences, UiPreferencesState, clear_thread_unread_preference,
    clear_threads_unread_preference, clear_unread_prefix_preference, close_session_tab_preference,
    close_session_tabs_preference, combined_preferences_persist_status, current_ui_preferences,
    format_font_size_px, hydrate_harness_defaults_if_unset, init_theme_preference,
    load_persisted_theme_mode, load_persisted_ui_preferences, local_thread_pref_key,
    open_session_tab_preference, parse_font_size_input, persist_theme_mode_to_path,
    persist_ui_preferences_to_path, prompt_prediction_enabled, reconcile_session_tabs_preference,
    record_last_new_session_mode_preference, record_last_used_model_preference,
    remote_thread_pref_key, replace_session_tab_preference, retain_session_tabs_preference,
    retry_all_preferences_persistence, retry_persist_theme_preference,
    retry_persist_ui_preferences, seed_session_tabs_preference, set_auto_check_updates,
    set_code_font_size, set_code_font_size_px, set_custom_public_addr_preference,
    set_default_approval_mode_preference, set_default_harness_preference,
    set_default_thinking_level_preference, set_detached_thread_preference,
    set_harness_binary_override, set_hidden_workspace_preference, set_humorous_process_copy,
    set_main_content_width_preference, set_manual_default_model_preference, set_motion_preference,
    set_new_session_model_policy, set_peer_share_channel_preference, set_pinned_thread_preference,
    set_prompt_prediction_enabled, set_prose_font_size, set_prose_font_size_px,
    set_remote_access_enabled_preference, set_session_nav_mode_preference,
    set_session_tab_active_preference, set_sidebar_width_preference, set_thread_unread_preference,
    set_ui_density, set_watchdog_prefs, theme_preference_path_for_db, thread_reference_pref_key,
    toggle_detached_thread_preference, toggle_pinned_thread_preference,
    ui_preferences_path_for_theme_path, ui_preferences_persist_status,
};
pub use toast::{
    INLINE_CHECK_DURATION, InlineCheckState, MIN_DANGEROUS_HIT_SIZE, TOAST_ACTION_DURATION,
    TOAST_DEFAULT_DURATION, TOAST_TOP_OFFSET_BELOW_TABS_PX, TOAST_TOP_OFFSET_DEFAULT_PX,
    ToastAction, ToastController, ToastItem, ToastTone, render_toast_overlay,
    render_toast_overlay_with_action, render_toast_overlay_with_action_at_top,
};
pub use tokens::{
    BackdropSurfaceTints, FontConfig, GlassRole, GlassStyle, MIN_FONT_SIZE_PX, NshTheme,
    SignalColors, ThemeTokens, WISH_SLIP_DARK_BG_RGB, WISH_SLIP_LIGHT_BG_RGB, WishSlipColors,
    apply_theme_mode, apply_theme_mode_ephemeral, clamp_min_font_size, current_theme,
    current_theme_mode, current_theme_untracked, effective_reduce_motion, glass,
    glass_for_platform, set_theme_mode, sync_nsh_runtime_theme, sync_system_reduce_motion,
    theme_mode_to_nsh_appearance, toggle_reduce_motion_preference, toggle_theme_mode,
};
