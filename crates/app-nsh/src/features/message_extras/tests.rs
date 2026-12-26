//! Comprehensive unit tests for WO-210 (`features/message_extras/**`).
//!
//! Covers:
//! - Multi-color `RangeHighlight` projection & `SourceMap` bidirectional UTF-8 <-> UTF-16 mapping
//!   (including `UserMessageMarkdown` and `AnchorLinkifiedMarkdown`) sharing `207`'s exact
//!   `TextViewAnnotations` handle;
//! - Independent `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS` slot (`Ready`, `NeedPage` + async
//!   `PreflightRevalidateNotice` continuation, `StaleLocked`, `Blocked`) coexisting cleanly with
//!   `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` (`211`);
//! - Image & Table lightbox open/close, `store.overlays.lightbox_open` & `signals.overlay_rev`
//!   synchronization, `restore_focus`, `image_wheel` zoom & `clamp_image_pan`, and `Shift+Wheel`;
//! - Inline Markdown table extraction, width estimation, `decide_table_horizontal_wheel`, and
//!   `TableScrollContext`-preserving `host.table_viewport_wrap` delegation;
//! - Prompt Anchor Rail local & remote (`host_id` + `shared_workspace_id`) target fidelity,
//!   loading-target reconciliation, Dock fisheye wave curve, overflow slicing, and `reduce_motion`;
//! - Static source audit enforcing `>= 15px` UI font floor, zero `unwrap/expect/panic/todo` in
//!   production files, and zero `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` overwrites.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use nsh_base::{BlockMap, MapKind, Piece, SourceMap, TextViewAnnotations, TextViewRange};
use nsh_core::element::reactive::Runtime;
use nsh_core::keymap::Modifiers;
use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    ActiveRemoteThreadState, AnnotationSourceSpan, DraftAnnotation, HarnessKind,
    SearchHighlightSpan, SearchJumpTarget, SequencedTranscriptItem, ThreadPromptAnchor,
    ThreadRunState, ThreadSummary, TranscriptItem, TranscriptPage, TurnMetrics, WorkbenchStore,
    linkify_annotation_anchors_markdown,
};
use workbench_core::peer::remote_view::RemoteResyncReason;
use workbench_core::peer::rpc::RemoteThreadSummary;
use workbench_core::theme::ThemeMode;

use crate::contracts::ports::{
    ACTION_DOMAIN_AUXILIARY, ACTION_ENQUEUE_BTW_SELECTION, BtwSelectionPayload,
    SYNTHETIC_QUOTE_BTW_CONCLUSION, SYNTHETIC_QUOTE_BTW_CONCLUSION_LEGACY,
    SYNTHETIC_QUOTE_SCRATCHPAD_NOTE,
};
use crate::contracts::{
    CardTargetContext, FeatureCtx, LightboxOpenRequest, LightboxTargetKind, MessageHostContext,
    OverlayDismissTarget, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
    PageConsumer, PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort,
    PreflightReviewRequest, PromptRailHostContext, RevealAnnotationRequest, RightPanelRoute,
    UiIntent, WindowScope, wrap_table_scroll_with_viewport_hook,
};
use crate::features::build_feature_ports;
use crate::features::transcript::coords::{
    SelectionPlainSpan, StructuredAnnotationSelectionPayload, format_user_message_markdown,
};
use crate::store::{ActivePageRequest, DirtyFlags, PageDirection, RowKey, UiStore};
use crate::theme::{FontConfig, NshTheme, ToastTone, UiPreferences};
use crate::window::Backdrop;

struct LocalPrefsTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: crate::theme::UiPreferences,
}

impl LocalPrefsTestGuard {
    fn acquire() -> Self {
        let lock = crate::theme::preferences::test_preferences_lock();
        let saved = crate::theme::current_ui_preferences();
        crate::theme::preferences::reset_test_ui_preferences(crate::theme::UiPreferences::default());
        Self { _lock: lock, saved }
    }
}

impl Drop for LocalPrefsTestGuard {
    fn drop(&mut self) {
        crate::theme::preferences::reset_test_ui_preferences(self.saved.clone());
    }
}

use super::annotations::{
    AnnotationPopoverState, DisplayProjection, MAX_SOURCEMAP_RESYNC_ATTEMPTS, PRIORITY_DRAFT,
    PRIORITY_FOCUSED, PRIORITY_SEARCH, PRIORITY_SUBMITTED, build_item_range_highlights,
    build_item_range_highlights_detailed, dispatch_popover_send_to_btw, matches_reveal_request,
    plain_range_to_raw_ranges, raw_range_to_plain_ranges, render_message_annotation_extras,
    resolve_reveal_plain_range, sync_message_annotations_host,
};
use super::lightbox::{
    LightboxContent, clamp_image_pan, close_lightbox, image_wheel, is_allowed_inline_image_uri,
    open_lightbox, resolve_image_lightbox_state, table_lightbox_shift_wheel_target,
};
use super::preflight::{
    MAX_PREFLIGHT_PAGE_STEPS, PreflightPageEventKind, notify_preflight_page_loaded,
    source_slice_matches_quote,
};
use super::prompt_rail::{
    MAX_VISIBLE_TICKS, PROMPT_RAIL_PREVIEW_MARGIN, PromptAnchorTickState, RAIL_RIGHT_EDGE,
    RAIL_RIGHT_MIN, TICK_PITCH_DEFAULT, TICK_WIDTH_ACTIVE_REST, TICK_WIDTH_REST, TICK_WIDTH_WAVE_0,
    clamp_preview_card_top, compute_active_prompt_anchor_id, compute_compact_rail_layout,
    compute_wave_tick_metrics, dispatch_prompt_anchor_jump, first_loaded_anchor_index,
    is_active_prompt_rail_target, is_prompt_anchor_loaded, mix_hsla, rail_right,
    resolve_active_prompt_anchor_for_viewport, resolve_prompt_anchor_tick_state,
    resolve_prompt_rail_data, should_show_prompt_anchor_rail,
};
use super::table_scroll::{
    HorizontalWheelDecision, TableBlockKeyCache, decide_table_horizontal_wheel,
    estimate_table_preferred_width_px, extract_markdown_tables, markdown_content_hash,
    resolve_table_for_block_key, text_may_contain_table,
};
use super::{
    ensure_controller, extras_code_font_px, extras_prose_font_px, extras_ui_font_px, install,
    mount_lightbox, mount_rail,
};

fn make_theme(mode: ThemeMode) -> NshTheme {
    NshTheme::with_preferences_and_backdrop(
        mode,
        FontConfig::platform_default(),
        &UiPreferences::default(),
        false,
        Backdrop::Opaque,
    )
}

fn make_thread(
    id: &str,
    transcript: Vec<TranscriptItem>,
    earliest_loaded_seq: Option<i64>,
    has_older_history: bool,
) -> ThreadSummary {
    let total = transcript.len();
    ThreadSummary {
        id: id.to_owned(),
        workspace_id: "ws-1".to_owned(),
        title: format!("会话 {id}"),
        harness: HarnessKind::Codex,
        native_session_id: None,
        model_id: Some("gpt-5".to_owned()),
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        transcript,
        archived_history_pages: Vec::new(),
        total_transcript_items: total,
        earliest_loaded_seq,
        latest_loaded_seq: earliest_loaded_seq.map(|s| s + total.saturating_sub(1) as i64),
        has_older_history,
        has_newer_history: false,
        transcript_loaded: true,
        turn_changes: Vec::new(),
        has_unread_changes: false,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        permission_mode: None,
    }
}

fn make_ctx(model: WorkbenchStore) -> (FeatureCtx, Rc<RefCell<Vec<UiIntent>>>) {
    let store = Rc::new(UiStore::new(
        model,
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
    let intents = Rc::new(RefCell::new(Vec::new()));
    let intents_emit = Rc::clone(&intents);
    let ports = Rc::new(build_feature_ports(
        Rc::clone(&store.event_observers),
        Rc::clone(&store.intent_handlers),
        store.preflight_review.borrow().clone(),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let cx = FeatureCtx {
        store,
        emit: Rc::new(move |intent| intents_emit.borrow_mut().push(intent)),
        ports,
        window_scope: WindowScope::Workbench,
    };
    install(&cx);
    (cx, intents)
}

fn make_anchor(seq: i64, id: &str, turn_index: usize) -> ThreadPromptAnchor {
    ThreadPromptAnchor {
        item_seq: seq,
        item_id: id.to_owned(),
        turn_index,
        prompt_preview: format!("第 {turn_index} 轮提问"),
        reply_preview: Some(format!("第 {turn_index} 轮回复摘要")),
        timestamp: "10:00".to_owned(),
    }
}

fn make_remote_summary(host_id: &str, sws_id: &str, thread_id: &str) -> RemoteThreadSummary {
    RemoteThreadSummary {
        host_id: host_id.to_owned(),
        shared_workspace_id: sws_id.to_owned(),
        thread_id: thread_id.to_owned(),
        title: format!("远端会话 {thread_id}"),
        harness: HarnessKind::Codex,
        model_id: Some("gpt-5".to_owned()),
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 4,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    }
}

#[test]
fn wo210_sourcemap_bidirectional_mapping_and_multicolor_highlights() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    // 1. SourceMap for `**word**` (`D`: bytes 0..2 hidden `**`, 2..6 literal `word`, 6..8 hidden `**`).
    let md_bold = "**word**";
    let block = BlockMap::new(
        0,
        0,
        Rc::from([
            Piece {
                src: 0..2,
                plain: 0..0,
                kind: MapKind::Hidden,
            },
            Piece {
                src: 2..6,
                plain: 0..4,
                kind: MapKind::Literal,
            },
            Piece {
                src: 6..8,
                plain: 4..4,
                kind: MapKind::Hidden,
            },
        ]),
    );
    let sm = SourceMap::from_blocks(1, md_bold.len(), 4, vec![block]);

    let plain = raw_range_to_plain_ranges(2..6, &DisplayProjection::Raw, Some(&sm), md_bold);
    assert_eq!(plain, vec![TextViewRange::new(0, 4)]);
    let back = plain_range_to_raw_ranges(
        TextViewRange::new(0, 4),
        &DisplayProjection::Raw,
        Some(&sm),
        md_bold,
        md_bold.len(),
    );
    assert_eq!(back, vec![2..6]);

    // 2. UserMessageMarkdown line-break preservation R <-> D <-> P round-trip (`P1-A`).
    //    `format_user_message_markdown` turns `\n` into `  \n`; without `SourceMap`, NEVER
    //    fabricate +2 shifted offsets! With NSH's `SourceMap` hiding the 2 spaces, round-trips exact.
    let raw_user = "第一行\n第二行关键内容";
    let umd = format_user_message_markdown(raw_user);
    let target_word = "关键内容";
    let raw_start = raw_user.find(target_word).unwrap();
    let raw_end = raw_start + target_word.len();
    let proj = DisplayProjection::UserMessage(umd.clone());
    assert!(
        raw_range_to_plain_ranges(raw_start..raw_end, &proj, None, &umd.display).is_empty(),
        "must not project UserMessage hard-break display text without SourceMap"
    );
    let l1_bytes = "第一行".len();
    let l2_prefix_bytes = "第二行".len();
    let word_bytes = target_word.len();
    let umd_sm = SourceMap::from_blocks(
        1,
        umd.display.len(),
        11,
        vec![BlockMap::new(
            0,
            0,
            Rc::from([
                Piece {
                    src: 0..l1_bytes,
                    plain: 0..3,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: l1_bytes..(l1_bytes + 2),
                    plain: 3..3,
                    kind: MapKind::Hidden,
                },
                Piece {
                    src: (l1_bytes + 2)..(l1_bytes + 3),
                    plain: 3..4,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: (l1_bytes + 3)..(l1_bytes + 3 + l2_prefix_bytes),
                    plain: 4..7,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: (l1_bytes + 3 + l2_prefix_bytes)
                        ..(l1_bytes + 3 + l2_prefix_bytes + word_bytes),
                    plain: 7..11,
                    kind: MapKind::Literal,
                },
            ]),
        )],
    );
    let plain_u = raw_range_to_plain_ranges(raw_start..raw_end, &proj, Some(&umd_sm), &umd.display);
    assert_eq!(plain_u, vec![TextViewRange::new(7, 11)]);
    let back_u = plain_range_to_raw_ranges(
        plain_u[0],
        &proj,
        Some(&umd_sm),
        &umd.display,
        raw_user.len(),
    );
    assert_eq!(back_u, vec![raw_start..raw_end]);

    // 3. AnchorLinkifiedMarkdown `[#1]` display projection R <-> D <-> P round-trip.
    //    `P1-1`: linkified Markdown refuses fake raw-byte projection when `source_map` is `None`,
    //    and round-trips accurately once `SourceMap` is provided.
    let raw_assistant = "根据 [#1] 的反馈，我们更新核心逻辑。";
    let linked = linkify_annotation_anchors_markdown(raw_assistant, "a-1", 1);
    let phrase = "核心逻辑";
    let p_start = raw_assistant.find(phrase).unwrap();
    let p_end = p_start + phrase.len();
    let link_proj = DisplayProjection::Linkified(linked.clone());
    assert!(
        raw_range_to_plain_ranges(p_start..p_end, &link_proj, None, &linked.display).is_empty(),
        "linkified Markdown must wait for SourceMap rather than projecting raw bytes"
    );
    let disp_range = link_proj.raw_to_display_range(p_start..p_end);
    let prefix_u16 = linked.display[..disp_range.start].encode_utf16().count() as u32;
    let phrase_u16 = phrase.encode_utf16().count() as u32;
    let link_sm = SourceMap::from_blocks(
        1,
        linked.display.len(),
        prefix_u16 + phrase_u16,
        vec![BlockMap::new(
            0,
            0,
            Rc::from([
                Piece {
                    src: 0..disp_range.start,
                    plain: 0..prefix_u16,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: disp_range,
                    plain: prefix_u16..(prefix_u16 + phrase_u16),
                    kind: MapKind::Literal,
                },
            ]),
        )],
    );
    let plain_l =
        raw_range_to_plain_ranges(p_start..p_end, &link_proj, Some(&link_sm), &linked.display);
    assert_eq!(
        plain_l,
        vec![TextViewRange::new(prefix_u16, prefix_u16 + phrase_u16)]
    );
    let back_l = plain_range_to_raw_ranges(
        plain_l[0],
        &link_proj,
        Some(&link_sm),
        &linked.display,
        raw_assistant.len(),
    );
    assert_eq!(back_l, vec![p_start..p_end]);

    // 4. Multi-color RangeHighlight priority tiers + streaming skip + shared TextViewAnnotations.
    let assistant_body = "Alpha Beta Gamma Delta";
    let submitted_ann = DraftAnnotation::new("ann-sub", "a-1", 0..5, "Alpha", "已发送批注");
    let draft_ann = DraftAnnotation::new("ann-draft", "a-1", 6..10, "Beta", "草稿批注");
    let focused_ann = DraftAnnotation::new("ann-focus", "a-1", 11..16, "Gamma", "聚焦批注");

    let mut user_msg = TranscriptItem::user("u-2", "继续修改", "10:02");
    if let TranscriptItem::UserMessage {
        ref mut annotations,
        ..
    } = user_msg
    {
        annotations.push(submitted_ann);
    }
    let assistant_msg = TranscriptItem::assistant("a-1", assistant_body, "10:01", false);
    let streaming_msg = TranscriptItem::assistant("a-stream", "streaming...", "10:03", true);

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-ann",
        vec![assistant_msg.clone(), user_msg, streaming_msg.clone()],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-ann".to_owned());
    let _ = model.upsert_draft_annotation(Some("thr-ann"), draft_ann);
    let _ = model.upsert_draft_annotation(Some("thr-ann"), focused_ann);
    model.active_search_jump = Some(SearchJumpTarget {
        thread_id: "thr-ann".to_owned(),
        item_seq: 1,
        item_id: "a-1".to_owned(),
        query: "Delta".to_owned(),
        source_highlight: Some(SearchHighlightSpan::new(17, 22)),
    });

    let theme = make_theme(ThemeMode::Dark);
    let rk = RowKey::local("thr-ann", "a-1");
    let ascii_sm = SourceMap::from_blocks(
        1,
        assistant_body.len(),
        assistant_body.len() as u32,
        vec![BlockMap::new(
            0,
            0,
            Rc::from([Piece {
                src: 0..assistant_body.len(),
                plain: 0..(assistant_body.len() as u32),
                kind: MapKind::Literal,
            }]),
        )],
    );
    let deferred = build_item_range_highlights_detailed(
        &model,
        &rk,
        &assistant_msg,
        None,
        Some("ann-focus"),
        &theme,
    );
    assert!(deferred.deferred_for_sourcemap);
    assert!(deferred.highlights.is_empty());

    let highlights = build_item_range_highlights(
        &model,
        &rk,
        &assistant_msg,
        Some(&ascii_sm),
        Some("ann-focus"),
        &theme,
    );
    assert_eq!(highlights.len(), 4);
    assert_eq!(
        highlights
            .iter()
            .find(|h| h.id.as_ref() == "ann-sub")
            .unwrap()
            .priority,
        PRIORITY_SUBMITTED
    );
    assert_eq!(
        highlights
            .iter()
            .find(|h| h.id.as_ref() == "ann-draft")
            .unwrap()
            .priority,
        PRIORITY_DRAFT
    );
    assert_eq!(
        highlights
            .iter()
            .find(|h| h.id.as_ref() == "search:a-1")
            .unwrap()
            .priority,
        PRIORITY_SEARCH
    );
    assert_eq!(
        highlights
            .iter()
            .find(|h| h.id.as_ref() == "ann-focus")
            .unwrap()
            .priority,
        PRIORITY_FOCUSED
    );

    // Streaming assistant messages MUST emit zero highlights.
    let stream_rk = RowKey::local("thr-ann", "a-stream");
    assert!(
        build_item_range_highlights(&model, &stream_rk, &streaming_msg, None, None, &theme)
            .is_empty()
    );

    // Invoke `MessageExtrasPort::render_message_extras` using `207`'s shared `TextViewAnnotations`.
    let (cx, _) = make_ctx(model);
    let shared_tv_ann = TextViewAnnotations::new();
    let reveal_cancelled = signal(false);
    let host = MessageHostContext {
        row_key: rk,
        content_rev: 3,
        annotations: shared_tv_ann.clone(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(|| {}),
        reveal_request_id: None,
        reveal_cancelled,
    };
    let extras = cx
        .ports
        .message_extras
        .render_message_extras(&cx, &host, &assistant_msg);
    assert!(
        extras.is_some(),
        "annotated message should render compact annotation chips"
    );
}

#[test]
fn wo210_preflight_slot_covers_ready_needpage_stalelocked_blocked_and_coexists_with_211() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    let msg_body = "这里有一段 **核心算法** 说明，以及第二句。";
    let target_slice = "**核心算法**";
    let start = msg_body.find(target_slice).unwrap();
    let end = start + target_slice.len();
    model.threads.push(make_thread(
        "thr-pf",
        vec![TranscriptItem::assistant("a-10", msg_body, "10:10", false)],
        Some(10),
        true,
    ));
    model.active_thread_id = Some("thr-pf".to_owned());

    let (cx, _) = make_ctx(model);

    // Register a mock `211` Diff reviewer alongside `210`'s message reviewer and verify coexistence!
    struct MockDiffReviewer;
    impl PreflightReviewPort for MockDiffReviewer {
        fn review_before_submit(
            &self,
            _ui: &UiStore,
            _request: &PreflightReviewRequest,
        ) -> PreflightReviewOutcome {
            PreflightReviewOutcome::Ready
        }
    }
    cx.register_preflight_reviewer(PREFLIGHT_SLOT_DIFF_ANNOTATIONS, Rc::new(MockDiffReviewer));
    assert!(
        cx.store
            .composite_preflight_review
            .has_slot(PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS)
    );
    assert!(
        cx.store
            .composite_preflight_review
            .has_slot(PREFLIGHT_SLOT_DIFF_ANNOTATIONS)
    );

    let reviewer = cx.store.preflight_review.borrow().clone();

    // 1. Ready: formatted Markdown quote (`"核心算法"` matching `**核心算法**`).
    assert!(source_slice_matches_quote("**核心算法**", "核心算法"));
    let ready_req = PreflightReviewRequest {
        request_id: 1,
        draft_key: "thr-pf".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-pf".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-ok",
            "a-10",
            start..end,
            "核心算法",
            "请展开解释",
        )],
    };
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &ready_req),
        PreflightReviewOutcome::Ready
    );

    // 2. StaleLocked: mutated quote does not match source slice.
    let stale_req = PreflightReviewRequest {
        request_id: 2,
        draft_key: "thr-pf".to_owned(),
        draft_version: 2,
        host_id: None,
        thread_id: Some("thr-pf".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-stale-1",
            "a-10",
            start..end,
            "已被改写的完全不同正文",
            "核对",
        )],
    };
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &stale_req),
        PreflightReviewOutcome::StaleLocked {
            request_id: 2,
            stale_annotation_ids: vec!["ann-stale-1".to_owned()],
            reason: "有 1 条消息批注与原文不再匹配（ann-stale-1），已锁定发送，请重新绑定或删除"
                .to_owned(),
        }
    );

    // 3. Blocked: corrupted range (`start >= end`) & wrong thread owner.
    let broken_req = PreflightReviewRequest {
        request_id: 3,
        draft_key: "thr-pf".to_owned(),
        draft_version: 3,
        host_id: None,
        thread_id: Some("thr-pf".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-bad", "a-10", 5..5, "bad", "note")],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &broken_req),
        PreflightReviewOutcome::Blocked { .. }
    ));

    let wrong_owner_req = PreflightReviewRequest {
        request_id: 4,
        draft_key: "thr-unknown".to_owned(),
        draft_version: 1,
        host_id: Some("host-missing".to_owned()),
        thread_id: Some("thr-pf".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-x",
            "a-10",
            0.."这里".len(),
            "这里",
            "note",
        )],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &wrong_owner_req),
        PreflightReviewOutcome::Blocked { .. }
    ));

    // 4. NeedPage + async PreflightRevalidateNotice continuation after older page loads.
    let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> = Rc::new(RefCell::new(Vec::new()));
    let notices_cb = Rc::clone(&notices);
    cx.register_preflight_revalidate_listener("test_208", move |_, notice| {
        notices_cb.borrow_mut().push(notice.clone());
    });

    let need_page_req = PreflightReviewRequest {
        request_id: 5,
        draft_key: "thr-pf".to_owned(),
        draft_version: 5,
        host_id: None,
        thread_id: Some("thr-pf".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-old",
            "a-1",
            0.."历史旧消息".len(),
            "历史旧消息",
            "回溯问题",
        )],
    };
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &need_page_req),
        PreflightReviewOutcome::NeedPage {
            request_id: 5,
            thread_id: "thr-pf".to_owned(),
            item_id: Some("a-1".to_owned()),
        }
    );

    // Simulate older page arriving in store + CoreEvent::OlderTranscriptPageLoaded.
    {
        let mut model = cx.store.model.borrow_mut();
        let thr = model.threads.iter_mut().find(|t| t.id == "thr-pf").unwrap();
        thr.transcript.insert(
            0,
            TranscriptItem::assistant("a-1", "历史旧消息完整内容", "09:00", false),
        );
        thr.earliest_loaded_seq = Some(1);
        thr.has_older_history = false;
    }
    let page = TranscriptPage {
        thread_id: "thr-pf".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 1,
            item: TranscriptItem::assistant("a-1", "历史旧消息完整内容", "09:00", false),
        }],
        earliest_seq: Some(1),
        latest_seq: Some(1),
        total_items: 2,
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    cx.store
        .event_observers
        .notify(&cx.store, &CoreEvent::OlderTranscriptPageLoaded(page));

    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(
        notices.borrow()[0],
        PreflightRevalidateNotice {
            request_id: 5,
            draft_key: "thr-pf".to_owned(),
            draft_version: 5,
            source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        }
    );

    // Re-running review now returns Ready!
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &need_page_req),
        PreflightReviewOutcome::Ready
    );

    // Direct helper smoke check returns 0 when queue is empty.
    let ctrl = ensure_controller(&cx.store);
    assert_eq!(
        notify_preflight_page_loaded(
            &cx.store,
            &ctrl,
            None,
            "thr-pf",
            PreflightPageEventKind::OlderPageReply
        ),
        0
    );
}

#[test]
fn wo210_lightbox_overlay_rev_focus_restore_zoom_pan_and_table_wheel() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let (cx, _) = make_ctx(WorkbenchStore::empty_state());
    let ctrl = ensure_controller(&cx.store);

    let rev0 = cx.store.signals.overlay_rev.get_untracked();
    assert!(!cx.store.overlays.borrow().lightbox_open);
    assert!(mount_lightbox(cx.clone()).is_none());

    let focus_restored = Rc::new(Cell::new(0usize));
    let focus_cb = Rc::clone(&focus_restored);

    open_lightbox(
        &cx.store,
        &ctrl,
        LightboxOpenRequest {
            row_key: RowKey::local("thr-1", "u-1"),
            kind: LightboxTargetKind::Image,
            source_id: "https://example.com/demo.png".to_owned(),
            title: Some("示例截图".to_owned()),
        },
        Some(Rc::new(move || {
            focus_cb.set(focus_cb.get() + 1);
        })),
    );

    assert!(cx.store.overlays.borrow().lightbox_open);
    let rev1 = cx.store.signals.overlay_rev.get_untracked();
    assert!(
        rev1 > rev0,
        "opening lightbox must bump signals.overlay_rev"
    );
    assert!(mount_lightbox(cx.clone()).is_some());

    // Image wheel zoom progression (negative dy zooms in, positive dy zooms out, pure dx ignored).
    let wheel_in = WheelEvent::new(
        Point::default(),
        Point::default(),
        WheelDelta::Points(point(px(0.0), px(-30.0))),
        Modifiers::default(),
    );
    let wheel_out = WheelEvent::new(
        Point::default(),
        Point::default(),
        WheelDelta::Points(point(px(0.0), px(30.0))),
        Modifiers::default(),
    );
    let wheel_shift_in = WheelEvent::new(
        Point::default(),
        Point::default(),
        WheelDelta::Points(point(px(0.0), px(-20.0))),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    let wheel_pure_dx = WheelEvent::new(
        Point::default(),
        Point::default(),
        WheelDelta::Points(point(px(45.0), px(0.0))),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(image_wheel(0, &wheel_in), 1);
    assert_eq!(image_wheel(1, &wheel_shift_in), 2);
    assert_eq!(image_wheel(2, &wheel_in), 3);
    assert_eq!(image_wheel(3, &wheel_in), 3);
    assert_eq!(image_wheel(2, &wheel_out), 1);
    assert_eq!(image_wheel(0, &wheel_out), 0);
    assert_eq!(image_wheel(2, &wheel_pure_dx), 2);

    // Zoom level change clears pan; clamp_image_pan restricts pan to overflow margin.
    assert_eq!(
        clamp_image_pan(500.0, -500.0, 1200.0, 900.0, 800.0, 600.0),
        (200.0, -150.0)
    );
    assert_eq!(
        clamp_image_pan(50.0, 50.0, 400.0, 300.0, 800.0, 600.0),
        (0.0, 0.0)
    );

    if let Some(LightboxContent::Image(ref mut img)) = *ctrl.lightbox.borrow_mut() {
        img.pan_x = 120.0;
        img.pan_y = -60.0;
        assert!(img.set_zoom_level(2));
        assert_eq!((img.pan_x, img.pan_y), (0.0, 0.0));
    }

    // Closing via `UiIntent::DismissOverlay(Lightbox)` clears state, bumps overlay_rev, restores focus once.
    let handled = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::DismissOverlay(OverlayDismissTarget::Lightbox),
    );
    assert!(handled);
    assert!(!cx.store.overlays.borrow().lightbox_open);
    assert!(cx.store.signals.overlay_rev.get_untracked() > rev1);
    assert_eq!(focus_restored.get(), 1);
    assert!(!close_lightbox(&cx.store, &ctrl));

    // Inline table parsing & horizontal wheel routing (NSH positive-right / positive-down).
    let md = "前文\n```md\n| 忽略 | 代码块 |\n| --- | --- |\n| 1 | 2 |\n```\n| 列A | 列B | 列C |\n| :--- | :---: | ---: |\n| 值1 | 值2 | 值3 |\n| 值4 | 值5 | 值6 |";
    assert!(text_may_contain_table(md));
    let tables = extract_markdown_tables(md);
    assert_eq!(tables.len(), 1);
    assert_eq!(tables[0].col_count, 3);
    assert_eq!(tables[0].body_row_count, 2);
    assert_eq!(tables[0].dimensions_label(), "3 列 · 2 行");
    assert!(
        estimate_table_preferred_width_px(
            &tables[0].headers,
            &tables[0].rows,
            15.0,
            1.85,
            148.0,
            380.0
        ) > 200.0
    );

    // Non-overflowing -> always Pass; plain vertical wheel -> Pass; Shift+vertical -> MoveTo / ConsumeEdge.
    assert_eq!(
        decide_table_horizontal_wheel(40.0, 0.0, false, 0.0, 0.0),
        HorizontalWheelDecision::Pass
    );
    assert_eq!(
        decide_table_horizontal_wheel(0.0, 60.0, false, 400.0, 0.0),
        HorizontalWheelDecision::Pass
    );
    assert_eq!(
        decide_table_horizontal_wheel(0.0, 60.0, true, 400.0, 0.0),
        HorizontalWheelDecision::MoveTo(60.0)
    );
    assert_eq!(
        decide_table_horizontal_wheel(0.0, -60.0, true, 400.0, 0.0),
        HorizontalWheelDecision::ConsumeEdge
    );
    assert_eq!(
        decide_table_horizontal_wheel(0.0, 60.0, true, 400.0, 400.0),
        HorizontalWheelDecision::ConsumeEdge
    );
    assert_eq!(
        decide_table_horizontal_wheel(45.0, 10.0, false, 400.0, 100.0),
        HorizontalWheelDecision::MoveTo(145.0)
    );

    // Table lightbox Shift+Wheel mapping.
    let shift_down = WheelEvent::new(
        Point::default(),
        Point::default(),
        WheelDelta::Points(point(px(0.0), px(50.0))),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(
        table_lightbox_shift_wheel_target(&shift_down, 10.0, 300.0),
        Some(60.0)
    );
    assert_eq!(
        table_lightbox_shift_wheel_target(&wheel_in, 10.0, 300.0),
        None
    );
}

#[test]
fn wo210_prompt_anchor_rail_local_remote_fidelity_and_dock_wave_curve() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    // 1. Visibility, right-edge geometry, compact clustering, overflow window, and wave curve.
    assert!(!should_show_prompt_anchor_rail(0, 1440.0, 960.0));
    assert!(!should_show_prompt_anchor_rail(5, 780.0, 740.0));
    assert!(!should_show_prompt_anchor_rail(5, 1280.0, 420.0));
    assert!(should_show_prompt_anchor_rail(5, 1280.0, 540.0));
    assert_eq!(rail_right(1600.0, 720.0), RAIL_RIGHT_EDGE);
    assert_eq!(rail_right(784.0, 720.0), RAIL_RIGHT_MIN);

    let layout = compute_compact_rail_layout(10, 600.0, Some(4));
    assert_eq!(layout.visible_range, 0..10);
    assert_eq!(layout.slots[0].row_height, TICK_PITCH_DEFAULT);
    assert!((layout.cluster_top - (600.0 - 110.0) * 0.5).abs() < 1e-4);

    let overflow = compute_compact_rail_layout(100, 600.0, Some(50));
    assert_eq!(overflow.visible_range.len(), MAX_VISIBLE_TICKS);
    assert!(overflow.has_more_above && overflow.has_more_below);

    let d0 = compute_wave_tick_metrics(5, Some(5), PromptAnchorTickState::Loaded);
    let d1_up = compute_wave_tick_metrics(4, Some(5), PromptAnchorTickState::Loaded);
    let d1_dn = compute_wave_tick_metrics(6, Some(5), PromptAnchorTickState::Loaded);
    let d2 = compute_wave_tick_metrics(3, Some(5), PromptAnchorTickState::Loaded);
    let d3 = compute_wave_tick_metrics(8, Some(5), PromptAnchorTickState::Loaded);
    let active_far = compute_wave_tick_metrics(0, Some(5), PromptAnchorTickState::Active);
    assert_eq!(d1_up, d1_dn);
    assert_eq!(d0.width, TICK_WIDTH_WAVE_0);
    assert!(d0.width > d1_up.width && d1_up.width > d2.width && d2.width > d3.width);
    assert_eq!(d3.width, TICK_WIDTH_REST);
    assert_eq!(active_far.width, TICK_WIDTH_ACTIVE_REST);
    assert!((d0.scale_x() - 1.0).abs() < 1e-4);
    assert!(d3.scale_x() < active_far.scale_x() && active_far.scale_x() < d2.scale_x());

    let mixed = Rgba::from(mix_hsla(
        Hsla::from(rgb(0x808080)),
        Hsla::from(rgb(0xf2bb7c)),
        0.5,
        0.82,
    ));
    assert!((mixed.a - 0.82).abs() < 1e-4);
    assert_eq!(
        clamp_preview_card_top(20.0, 96.0, 560.0, PROMPT_RAIL_PREVIEW_MARGIN),
        PROMPT_RAIL_PREVIEW_MARGIN
    );

    // 2. Loaded boundary & active anchor tracking.
    let anchors = vec![
        make_anchor(1, "u-1", 1),
        make_anchor(3, "u-2", 2),
        make_anchor(5, "u-3", 3),
    ];
    let local_thr = make_thread(
        "thr-shared-name",
        vec![
            TranscriptItem::user("u-2", "第 2 轮提问", "10:01"),
            TranscriptItem::user("u-3", "第 3 轮提问", "10:02"),
        ],
        Some(3),
        true,
    );
    assert!(!is_prompt_anchor_loaded(&anchors[0], &local_thr));
    assert!(is_prompt_anchor_loaded(&anchors[1], &local_thr));
    assert_eq!(first_loaded_anchor_index(&anchors, &local_thr), Some(1));
    assert_eq!(
        compute_active_prompt_anchor_id(&anchors, &local_thr.transcript, Some(0), false).as_deref(),
        Some("u-2")
    );
    assert_eq!(
        resolve_prompt_anchor_tick_state(&anchors[0], false, Some("u-3"), Some("u-1")),
        PromptAnchorTickState::LoadingTarget
    );

    // 3. Remote Prompt Anchor Rail MUST preserve exact `host_id` + `shared_workspace_id`
    //    even when a local thread shares the exact same `thread_id` (`R2 §四`).
    let mut model = WorkbenchStore::empty_state();
    model.threads.push(local_thr);
    model.active_thread_id = Some("thr-shared-name".to_owned());

    let remote_summary = make_remote_summary("peer-tokyo", "sws-9", "thr-shared-name");
    let remote_snapshot = TranscriptPage {
        thread_id: "thr-shared-name".to_owned(),
        items: vec![
            SequencedTranscriptItem {
                item_seq: 10,
                item: TranscriptItem::user("ru-1", "远端第 1 轮", "11:00"),
            },
            SequencedTranscriptItem {
                item_seq: 11,
                item: TranscriptItem::assistant("ra-1", "远端第 1 轮回复", "11:00", false),
            },
            SequencedTranscriptItem {
                item_seq: 12,
                item: TranscriptItem::user("ru-2", "远端第 2 轮", "11:01"),
            },
        ],
        earliest_seq: Some(10),
        latest_seq: Some(12),
        total_items: 5,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-tokyo".to_owned(),
        "Tokyo".to_owned(),
        remote_summary,
        remote_snapshot,
        42,
    ));

    let resolved = resolve_prompt_rail_data(&model).expect("remote rail data");
    assert_eq!(
        resolved.target,
        CardTargetContext::remote("peer-tokyo", Some("sws-9".to_owned()), "thr-shared-name"),
        "remote prompt rail MUST NEVER degrade to local host_id: None"
    );
    assert_eq!(resolved.anchors.len(), 2);

    let (cx, intents) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let jumps: Rc<RefCell<Vec<(CardTargetContext, Option<i64>)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let jumps_cb = Rc::clone(&jumps);
    let host = PromptRailHostContext {
        viewport_width: 1440.0,
        main_width: 960.0,
        scroll_to_anchor: Rc::new(move |target, seq| {
            jumps_cb.borrow_mut().push((target, seq));
        }),
    };

    assert!(mount_rail(cx.clone(), &host).is_some());

    // Simulate clicking an unloaded remote anchor -> preserves remote target, sets LoadingTarget,
    // emits typed RevealAnnotation, and clears LoadingTarget upon RemoteThreadResynced.
    let unloaded_remote_anchor = make_anchor(2, "ru-old", 1);
    dispatch_prompt_anchor_jump(
        &cx,
        &ctrl,
        &host,
        resolved.target.clone(),
        &unloaded_remote_anchor,
        false,
    );
    assert_eq!(jumps.borrow().len(), 1);
    assert_eq!(
        jumps.borrow()[0],
        (
            CardTargetContext::remote("peer-tokyo", Some("sws-9".to_owned()), "thr-shared-name"),
            Some(2)
        )
    );
    assert_eq!(
        ctrl.prompt_rail.borrow().pending_jump_item_id.as_deref(),
        Some("ru-old")
    );
    assert!(intents.borrow().iter().any(|i| matches!(
        i,
        UiIntent::RevealAnnotation {
            host_id: Some(h),
            thread_id,
            item_id,
            ..
        } if h == "peer-tokyo" && thread_id == "thr-shared-name" && item_id == "ru-old"
    )));

    // Resync brings `ru-old` into resident transcript -> pending_jump_item_id clears cleanly.
    if let Some(ref mut remote) = cx.store.model.borrow_mut().active_remote_thread {
        remote
            .thread
            .transcript
            .insert(0, TranscriptItem::user("ru-old", "旧远端提问", "10:50"));
    }
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::RemoteThreadResynced {
            host_id: "peer-tokyo".to_owned(),
            thread_id: "thr-shared-name".to_owned(),
            items: Vec::new(),
            latest_seq: Some(12),
            thread: None,
            pending_interactions: Vec::new(),
            reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
        },
    );
    assert_eq!(ctrl.prompt_rail.borrow().pending_jump_item_id, None);
    assert_eq!(
        ctrl.prompt_rail.borrow().active_anchor_id.as_deref(),
        Some("ru-old")
    );
}

#[test]
fn wo210_static_source_audit_enforces_15px_font_floor_and_zero_panics() {
    let theme = make_theme(ThemeMode::Light);
    assert!(extras_ui_font_px(&theme) >= 15.0);
    assert!(extras_prose_font_px(&theme) >= 15.0);
    assert!(extras_code_font_px(&theme) >= 13.0);

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/features/message_extras");
    let prod_files = [
        "mod.rs",
        "table_scroll.rs",
        "lightbox.rs",
        "annotations.rs",
        "preflight.rs",
        "prompt_rail.rs",
    ];

    for file in prod_files {
        let path = dir.join(file);
        let content = std::fs::read_to_string(&path).expect("read message_extras production file");

        // 1. Zero unwrap/expect/panic/todo/unimplemented in production code.
        for forbidden in [
            ".unwrap()",
            ".expect(",
            "panic!(",
            "todo!(",
            "unimplemented!(",
        ] {
            assert!(
                !content.contains(forbidden),
                "{file} must not contain `{forbidden}` in production code"
            );
        }

        // 2. Never overwrite `211`'s Diff preflight slot.
        assert!(
            !content.contains("PREFLIGHT_SLOT_DIFF_ANNOTATIONS"),
            "{file} must never touch PREFLIGHT_SLOT_DIFF_ANNOTATIONS"
        );

        // 3. Static scan for any sub-15px `.text_size(px(N))` literal.
        let mut cursor = content.as_str();
        while let Some(pos) = cursor.find(".text_size(px(") {
            let after = &cursor[pos + ".text_size(px(".len()..];
            if let Some(end) = after.find(')') {
                let raw_num = after[..end].trim().trim_end_matches('.');
                if let Ok(val) = raw_num.parse::<f32>() {
                    assert!(
                        val >= 15.0,
                        "{file} contains sub-15px UI font literal `.text_size(px({raw_num}))`"
                    );
                }
            }
            cursor = &cursor[pos + ".text_size(px(".len()..];
        }
    }
}

#[test]
fn wo210_r1_p0_reactive_annotations_rev_and_composer_rev_toggle_popover_and_chips() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let assistant_msg = TranscriptItem::assistant("a-react", "关键结论与实现细节", "10:00", false);
    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-react",
        vec![assistant_msg.clone()],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-react".to_owned());

    let (cx, _) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let focus_restored = Rc::new(Cell::new(0usize));
    let focus_cb = Rc::clone(&focus_restored);
    let rk = RowKey::local("thr-react", "a-react");
    let host = MessageHostContext {
        row_key: rk.clone(),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(move || {
            focus_cb.set(focus_cb.get() + 1);
        }),
        reveal_request_id: None,
        reveal_cancelled: signal(false),
    };

    // Mounting `render_message_extras` registers `host.restore_focus` and returns reactive `dynamic`.
    assert!(
        cx.ports
            .message_extras
            .render_message_extras(&cx, &host, &assistant_msg)
            .is_some()
    );

    // Observe the exact reactive dependencies (`annotations_rev` + `composer_rev`) via NSH `computed`.
    let render_runs = Rc::new(Cell::new(0usize));
    let runs_eff = Rc::clone(&render_runs);
    let cx_eff = cx.clone();
    let ctrl_eff = Rc::clone(&ctrl);
    let host_eff = host.clone();
    let item_eff = assistant_msg.clone();

    let reactive_has_extras = computed(move || {
        let ann_rev = ctrl_eff.annotations_rev.get();
        let comp_rev = cx_eff.store.signals.composer_rev.get();
        runs_eff.set(runs_eff.get() + 1);
        let _ = sync_message_annotations_host(
            &cx_eff, &ctrl_eff, &host_eff, &item_eff, ann_rev, comp_rev,
        );
        render_message_annotation_extras(&cx_eff, &ctrl_eff, &host_eff, &item_eff).is_some()
    });

    assert!(
        !reactive_has_extras.get(),
        "no chips or popover before interaction"
    );
    let runs_0 = render_runs.get();
    assert_eq!(runs_0, 1);

    // 1. Selection `Annotate` action opens popover via structured JSON + SourceMap ->
    //    `annotations_rev` invalidates reactive memo.
    ctrl.register_test_source_map(
        rk.clone(),
        build_test_sourcemap_with_links("关键结论与实现细节"),
    );
    let structured_sel = StructuredAnnotationSelectionPayload {
        row_key: rk.clone(),
        content_version: 0,
        start_utf16: 0,
        end_utf16: 4,
        selected_text: "关键结论".to_owned(),
        spans: vec![SelectionPlainSpan {
            row_key: rk.clone(),
            content_version: 0,
            start_utf16: 0,
            end_utf16: 4,
        }],
    };
    let encoded_sel = structured_sel.encode().expect("encode selection");
    let opened = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_annotation_popover".to_owned(),
            payload: Some(encoded_sel.clone()),
        },
    );
    assert!(opened);
    assert!(cx.store.overlays.borrow().annotation_popover_open);
    assert!(
        reactive_has_extras.get(),
        "opening popover must reactively render annotation popover UI"
    );
    let runs_1 = render_runs.get();
    assert!(runs_1 > runs_0);

    // 2. Dismissing popover closes overlay, invokes `restore_focus` once, and clears rendered UI.
    let dismissed = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::DismissOverlay(OverlayDismissTarget::AnnotationPopover),
    );
    assert!(dismissed);
    assert!(!cx.store.overlays.borrow().annotation_popover_open);
    assert_eq!(focus_restored.get(), 1);
    assert!(!reactive_has_extras.get());
    let runs_2 = render_runs.get();
    assert!(runs_2 > runs_1);

    // 3. Adding a draft annotation and bumping `composer_rev` reactively mounts annotation chips.
    let _ = cx.store.model.borrow_mut().upsert_draft_annotation(
        Some("thr-react"),
        DraftAnnotation::new(
            "ann-draft-r1",
            "a-react",
            0.."关键结论".len(),
            "关键结论",
            "请补充边界条件",
        ),
    );
    let next_comp_rev = cx.store.signals.composer_rev.get_untracked() + 1;
    cx.store.signals.composer_rev.set(next_comp_rev);
    assert!(
        reactive_has_extras.get(),
        "composer_rev bump must reactively display newly added draft annotation chip"
    );
    assert!(render_runs.get() > runs_2);

    // 4. `P2-8`: switching to another thread cleans up open annotation popover & focus state.
    let _ = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_annotation_popover".to_owned(),
            payload: Some(encoded_sel),
        },
    );
    *ctrl.focused_annotation_id.borrow_mut() = Some("ann-draft-r1".to_owned());
    assert!(cx.store.overlays.borrow().annotation_popover_open);

    let other_thr = make_thread("thr-other", Vec::new(), Some(1), false);
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::ThreadSelected {
            thread: other_thr,
            tail_page: TranscriptPage {
                thread_id: "thr-other".to_owned(),
                items: Vec::new(),
                earliest_seq: Some(1),
                latest_seq: Some(1),
                total_items: 0,
                has_more: false,
                has_newer: false,
                payload_blobs: Vec::new(),
            },
            draft: None,
            usage: None,
        },
    );
    assert!(ctrl.annotation_popover.borrow().is_none());
    assert!(!cx.store.overlays.borrow().annotation_popover_open);
    assert!(ctrl.focused_annotation_id.borrow().is_none());
    assert!(ctrl.last_restore_focus.borrow().is_none());
    assert_eq!(
        focus_restored.get(),
        1,
        "thread switch cleanup must NOT invoke stale row restore_focus and steal focus"
    );
}

#[test]
fn wo210_r1_p1_1_markdown_sourcemap_deferred_resync_and_p2_7_p2_9_exact_reveal() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let md_body = "**bold** text";
    let assistant_msg = TranscriptItem::assistant("a-md", md_body, "10:05", false);
    let user_msg = TranscriptItem::user("u-files", "请核对主体段落\n\n/tmp/demo.rs", "10:06");
    let user_hb_msg = TranscriptItem::user("u-hb", "第一行\n第二行", "10:07");
    let assistant_hr_msg =
        TranscriptItem::assistant("a-hr", "第一段\n---\n\n第二段", "10:08", false);
    let assistant_code_msg =
        TranscriptItem::assistant("a-indent", "    code\n\n第二段", "10:09", false);

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-sm",
        vec![
            assistant_msg.clone(),
            user_msg.clone(),
            user_hb_msg.clone(),
            assistant_hr_msg.clone(),
            assistant_code_msg.clone(),
        ],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-sm".to_owned());
    let _ = model.upsert_draft_annotation(
        Some("thr-sm"),
        DraftAnnotation::new("ann-bold", "a-md", 2..6, "bold", "加粗重点"),
    );
    let u_start = "请核对".len();
    let u_end = u_start + "主体段落".len();
    let _ = model.upsert_draft_annotation(
        Some("thr-sm"),
        DraftAnnotation::new(
            "ann-user",
            "u-files",
            u_start..u_end,
            "主体段落",
            "核对正文",
        ),
    );
    let hb_start = "第一行\n".len();
    let hb_end = hb_start + "第二行".len();
    let _ = model.upsert_draft_annotation(
        Some("thr-sm"),
        DraftAnnotation::new("ann-hb", "u-hb", hb_start..hb_end, "第二行", "硬换行测试"),
    );
    let hr_start = "第一段\n---\n\n".len();
    let hr_end = hr_start + "第二段".len();
    let _ = model.upsert_draft_annotation(
        Some("thr-sm"),
        DraftAnnotation::new("ann-hr", "a-hr", hr_start..hr_end, "第二段", "分隔线测试"),
    );
    let indent_start = "    code\n\n".len();
    let indent_end = indent_start + "第二段".len();
    let _ = model.upsert_draft_annotation(
        Some("thr-sm"),
        DraftAnnotation::new(
            "ann-indent",
            "a-indent",
            indent_start..indent_end,
            "第二段",
            "缩进代码测试",
        ),
    );

    let theme = make_theme(ThemeMode::Dark);
    let rk = RowKey::local("thr-sm", "a-md");

    // 1. Frame 0 (`source_map == None`): MUST defer instead of emitting wrong raw byte offsets (2..6).
    let frame0 =
        build_item_range_highlights_detailed(&model, &rk, &assistant_msg, None, None, &theme);
    assert!(
        frame0.deferred_for_sourcemap,
        "formatted Markdown with SourceMap=None must defer"
    );
    assert!(
        frame0.highlights.is_empty(),
        "must not emit fabricated raw offsets on **bold** before SourceMap arrives"
    );

    // 2. Bounded resync attempts in `sync_message_annotations_host` never exceed cap.
    let (cx, _) = make_ctx(model.clone());
    let ctrl = ensure_controller(&cx.store);
    let host = MessageHostContext {
        row_key: rk.clone(),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(|| {}),
        reveal_request_id: None,
        reveal_cancelled: signal(false),
    };
    for _ in 0..(MAX_SOURCEMAP_RESYNC_ATTEMPTS + 3) {
        assert!(sync_message_annotations_host(
            &cx,
            &ctrl,
            &host,
            &assistant_msg,
            1,
            0
        ));
    }
    assert_eq!(
        ctrl.sourcemap_resync_attempts.borrow().get(&rk).copied(),
        Some(MAX_SOURCEMAP_RESYNC_ATTEMPTS)
    );

    // 3. Once `SourceMap` arrives, projection resolves exact UTF-16 range `0..4` for `bold`.
    let sm = SourceMap::from_blocks(
        1,
        md_body.len(),
        9,
        vec![BlockMap::new(
            0,
            0,
            Rc::from([
                Piece {
                    src: 0..2,
                    plain: 0..0,
                    kind: MapKind::Hidden,
                },
                Piece {
                    src: 2..6,
                    plain: 0..4,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: 6..8,
                    plain: 4..4,
                    kind: MapKind::Hidden,
                },
                Piece {
                    src: 8..13,
                    plain: 4..9,
                    kind: MapKind::Literal,
                },
            ]),
        )],
    );
    let frame1 =
        build_item_range_highlights_detailed(&model, &rk, &assistant_msg, Some(&sm), None, &theme);
    assert!(!frame1.deferred_for_sourcemap);
    assert_eq!(frame1.highlights.len(), 1);
    assert_eq!(frame1.highlights[0].id.as_ref(), "ann-bold");
    assert_eq!(frame1.highlights[0].range, TextViewRange::new(0, 4));

    // 4. `P2-7`: `resolve_reveal_plain_range` matches exact annotation ID and NEVER falls back
    //    to `highlights.first()` on `prompt-anchor:<item>` or unmatched IDs.
    cx.store
        .signals
        .pending_reveal_annotation
        .set(Some(RevealAnnotationRequest {
            request_id: 7,
            host_id: None,
            thread_id: "thr-sm".to_owned(),
            item_id: "a-md".to_owned(),
            annotation_id: "prompt-anchor:a-md".to_owned(),
        }));
    assert_eq!(
        resolve_reveal_plain_range(&cx.store, &rk, &frame1.highlights, None),
        None
    );

    cx.store
        .signals
        .pending_reveal_annotation
        .set(Some(RevealAnnotationRequest {
            request_id: 8,
            host_id: None,
            thread_id: "thr-sm".to_owned(),
            item_id: "a-md".to_owned(),
            annotation_id: "ann-bold".to_owned(),
        }));
    assert_eq!(
        resolve_reveal_plain_range(&cx.store, &rk, &frame1.highlights, None),
        Some(TextViewRange::new(0, 4))
    );

    // 5. `P2-9`: `UserMessage` body projection aligns with `split_trailing_file_paths`,
    //    and defers cleanly when `SourceMap` is `None`.
    let u_rk = RowKey::local("thr-sm", "u-files");
    let u_deferred =
        build_item_range_highlights_detailed(&model, &u_rk, &user_msg, None, None, &theme);
    assert!(u_deferred.deferred_for_sourcemap);
    assert!(u_deferred.highlights.is_empty());

    let u_sm = SourceMap::from_blocks(
        1,
        "请核对主体段落".len(),
        7,
        vec![BlockMap::new(
            0,
            0,
            Rc::from([
                Piece {
                    src: 0..u_start,
                    plain: 0..3,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: u_start..u_end,
                    plain: 3..7,
                    kind: MapKind::Literal,
                },
            ]),
        )],
    );
    let u_built =
        build_item_range_highlights_detailed(&model, &u_rk, &user_msg, Some(&u_sm), None, &theme);
    assert!(!u_built.deferred_for_sourcemap);
    assert_eq!(u_built.highlights.len(), 1);
    assert_eq!(u_built.highlights[0].range, TextViewRange::new(3, 7));

    // 6. `P1-A` R2 counterexamples: `"第一行\n第二行"` (UserMessage `"  \n"` hard-break),
    //    `"第一段\n---\n\n第二段"` (Setext / thematic break), and `"    code\n\n第二段"` (indented
    //    code) MUST all defer on frame 0 (`SourceMap == None`) and project accurately on frame 1.
    let hb_rk = RowKey::local("thr-sm", "u-hb");
    let hb_frame0 =
        build_item_range_highlights_detailed(&model, &hb_rk, &user_hb_msg, None, None, &theme);
    assert!(hb_frame0.deferred_for_sourcemap);
    assert!(hb_frame0.highlights.is_empty());

    let hb_disp = format_user_message_markdown("第一行\n第二行").display;
    let l1_len = "第一行".len();
    let l2_len = "第二行".len();
    let hb_sm = SourceMap::from_blocks(
        1,
        hb_disp.len(),
        7,
        vec![BlockMap::new(
            0,
            0,
            Rc::from([
                Piece {
                    src: 0..l1_len,
                    plain: 0..3,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: l1_len..(l1_len + 2),
                    plain: 3..3,
                    kind: MapKind::Hidden,
                },
                Piece {
                    src: (l1_len + 2)..(l1_len + 3),
                    plain: 3..4,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: (l1_len + 3)..(l1_len + 3 + l2_len),
                    plain: 4..7,
                    kind: MapKind::Literal,
                },
            ]),
        )],
    );
    let hb_frame1 = build_item_range_highlights_detailed(
        &model,
        &hb_rk,
        &user_hb_msg,
        Some(&hb_sm),
        None,
        &theme,
    );
    assert!(!hb_frame1.deferred_for_sourcemap);
    assert_eq!(hb_frame1.highlights.len(), 1);
    assert_eq!(hb_frame1.highlights[0].range, TextViewRange::new(4, 7));

    let hr_rk = RowKey::local("thr-sm", "a-hr");
    let hr_frame0 =
        build_item_range_highlights_detailed(&model, &hr_rk, &assistant_hr_msg, None, None, &theme);
    assert!(hr_frame0.deferred_for_sourcemap);
    assert!(hr_frame0.highlights.is_empty());

    let hr_p1 = "第一段".len();
    let hr_sm = SourceMap::from_blocks(
        1,
        "第一段\n---\n\n第二段".len(),
        7,
        vec![BlockMap::new(
            0,
            0,
            Rc::from([
                Piece {
                    src: 0..hr_p1,
                    plain: 0..3,
                    kind: MapKind::Literal,
                },
                Piece {
                    src: hr_p1..hr_start,
                    plain: 3..4,
                    kind: MapKind::Decoded,
                },
                Piece {
                    src: hr_start..hr_end,
                    plain: 4..7,
                    kind: MapKind::Literal,
                },
            ]),
        )],
    );
    let hr_frame1 = build_item_range_highlights_detailed(
        &model,
        &hr_rk,
        &assistant_hr_msg,
        Some(&hr_sm),
        None,
        &theme,
    );
    assert!(!hr_frame1.deferred_for_sourcemap);
    assert_eq!(hr_frame1.highlights.len(), 1);
    assert_eq!(hr_frame1.highlights[0].range, TextViewRange::new(4, 7));

    let indent_rk = RowKey::local("thr-sm", "a-indent");
    let indent_frame0 = build_item_range_highlights_detailed(
        &model,
        &indent_rk,
        &assistant_code_msg,
        None,
        None,
        &theme,
    );
    assert!(indent_frame0.deferred_for_sourcemap);
    assert!(indent_frame0.highlights.is_empty());
}

#[test]
fn wo210_r1_p1_2_multipage_needpage_auto_continuation_via_dispatch_core() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-multi",
        vec![TranscriptItem::assistant(
            "a-20",
            "最新一页消息",
            "10:20",
            false,
        )],
        Some(20),
        true,
    ));
    model.active_thread_id = Some("thr-multi".to_owned());

    let (cx, intents) = make_ctx(model);
    let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> = Rc::new(RefCell::new(Vec::new()));
    let notices_cb = Rc::clone(&notices);
    cx.register_preflight_revalidate_listener("test_multi", move |_, notice| {
        notices_cb.borrow_mut().push(notice.clone());
    });

    let reviewer = cx.store.preflight_review.borrow().clone();
    let req = PreflightReviewRequest {
        request_id: 42,
        draft_key: "thr-multi".to_owned(),
        draft_version: 3,
        host_id: None,
        thread_id: Some("thr-multi".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-deep",
            "a-2",
            0.."深层历史原文".len(),
            "深层历史原文",
            "跨两页回溯",
        )],
    };

    // Initial preflight: returns NeedPage and dispatches Page 1 via `UiIntent::DispatchCore`.
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &req),
        PreflightReviewOutcome::NeedPage {
            request_id: 42,
            thread_id: "thr-multi".to_owned(),
            item_id: Some("a-2".to_owned()),
        }
    );
    assert!(notices.borrow().is_empty());
    assert!(intents.borrow().iter().any(|i| matches!(
        i,
        UiIntent::DispatchCore(cmd) if matches!(
            cmd.as_ref(),
            UiCommand::LoadOlderTranscriptPage { thread_id, before_seq: 20, .. }
            if thread_id == "thr-multi"
        )
    )));

    // Page 1 arrives (`a-10`, earliest_seq=10, has_older_history=true) — target `a-2` still missing!
    {
        let mut m = cx.store.model.borrow_mut();
        let thr = m.threads.iter_mut().find(|t| t.id == "thr-multi").unwrap();
        thr.transcript.insert(
            0,
            TranscriptItem::assistant("a-10", "中间历史页", "10:10", false),
        );
        thr.earliest_loaded_seq = Some(10);
        thr.has_older_history = true;
    }
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
            thread_id: "thr-multi".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 10,
                item: TranscriptItem::assistant("a-10", "中间历史页", "10:10", false),
            }],
            earliest_seq: Some(10),
            latest_seq: Some(10),
            total_items: 3,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        }),
    );

    // Must NOT emit premature revalidate notice yet, and MUST automatically request Page 2 (`before_seq: 10`).
    assert!(
        notices.borrow().is_empty(),
        "must keep loading until target item is resident or history exhausted"
    );
    assert!(intents.borrow().iter().any(|i| matches!(
        i,
        UiIntent::DispatchCore(cmd) if matches!(
            cmd.as_ref(),
            UiCommand::LoadOlderTranscriptPage { thread_id, before_seq: 10, .. }
            if thread_id == "thr-multi"
        )
    )));

    // Page 2 arrives containing `a-2` -> emits `PreflightRevalidateNotice` and re-review returns `Ready`.
    {
        let mut m = cx.store.model.borrow_mut();
        let thr = m.threads.iter_mut().find(|t| t.id == "thr-multi").unwrap();
        thr.transcript.insert(
            0,
            TranscriptItem::assistant("a-2", "深层历史原文详情", "10:02", false),
        );
        thr.earliest_loaded_seq = Some(2);
        thr.has_older_history = false;
    }
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
            thread_id: "thr-multi".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 2,
                item: TranscriptItem::assistant("a-2", "深层历史原文详情", "10:02", false),
            }],
            earliest_seq: Some(2),
            latest_seq: Some(2),
            total_items: 3,
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        }),
    );

    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(
        notices.borrow()[0],
        PreflightRevalidateNotice {
            request_id: 42,
            draft_key: "thr-multi".to_owned(),
            draft_version: 3,
            source_slot: PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        }
    );
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &req),
        PreflightReviewOutcome::Ready
    );
}

#[test]
fn wo210_r1_p1_3_cross_message_extra_ranges_detects_stale_source_text() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let s1 = "第一段原文Alpha";
    let s2 = "第二段原文Beta";
    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-cross",
        vec![
            TranscriptItem::assistant("a-1", s1, "10:01", false),
            TranscriptItem::assistant("a-2", s2, "10:02", false),
        ],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-cross".to_owned());

    let (cx, _) = make_ctx(model);
    let reviewer = cx.store.preflight_review.borrow().clone();

    let cross_ann = DraftAnnotation::new(
        "ann-cross",
        "a-1",
        0..s1.len(),
        format!("{s1}\n{s2}"),
        "跨消息联合批注",
    )
    .with_extra_ranges(vec![AnnotationSourceSpan {
        target_item_id: "a-2".to_owned(),
        source_start: 0,
        source_end: s2.len(),
    }]);

    let req_ok = PreflightReviewRequest {
        request_id: 101,
        draft_key: "thr-cross".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-cross".to_owned()),
        annotations: vec![cross_ann.clone()],
    };
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &req_ok),
        PreflightReviewOutcome::Ready
    );

    // Mutate `a-2`'s text while keeping byte range in bounds -> MUST return `StaleLocked`!
    {
        let mut m = cx.store.model.borrow_mut();
        let thr = m.threads.iter_mut().find(|t| t.id == "thr-cross").unwrap();
        thr.transcript[1] = TranscriptItem::assistant("a-2", "第二段被改写Gamma!!", "10:02", false);
    }

    let req_stale = PreflightReviewRequest {
        request_id: 102,
        draft_key: "thr-cross".to_owned(),
        draft_version: 2,
        host_id: None,
        thread_id: Some("thr-cross".to_owned()),
        annotations: vec![cross_ann],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &req_stale),
        PreflightReviewOutcome::StaleLocked {
            request_id: 102,
            ref stale_annotation_ids,
            ..
        } if stale_annotation_ids == &vec!["ann-cross".to_owned()]
    ));
}

#[test]
fn wo210_r1_p1_4_paragraph_plus_two_tables_binds_exact_block_keys_without_drift() {
    let md = "第一段说明\n\n| A1 | A2 |\n| --- | --- |\n| 1 | 2 |\n\n中间段落\n\n| B1 | B2 | B3 |\n| --- | --- | --- |\n| 3 | 4 | 5 |\n| 6 | 7 | 8 |";
    let tables = extract_markdown_tables(md);
    assert_eq!(tables.len(), 2);
    assert_eq!(tables[0].headers, vec!["A1", "A2"]);
    assert_eq!(tables[1].headers, vec!["B1", "B2", "B3"]);

    let mut cache: HashMap<String, usize> = HashMap::new();
    // Top-level `block_key = "1"` MUST map to Table A (not `tables[1]` = Table B!).
    let t_a = resolve_table_for_block_key(&tables, "1", &mut cache).expect("table A");
    assert_eq!(t_a.headers, vec!["A1", "A2"]);
    let t_b = resolve_table_for_block_key(&tables, "3", &mut cache).expect("table B");
    assert_eq!(t_b.headers, vec!["B1", "B2", "B3"]);

    // Repeated re-renders preserve exact binding with zero drift.
    for _ in 0..5 {
        assert_eq!(
            resolve_table_for_block_key(&tables, "1", &mut cache)
                .unwrap()
                .headers,
            vec!["A1", "A2"]
        );
        assert_eq!(
            resolve_table_for_block_key(&tables, "3", &mut cache)
                .unwrap()
                .headers,
            vec!["B1", "B2", "B3"]
        );
    }
}

#[test]
fn wo210_r2_p1_b_loose_list_and_multitable_exclusive_binding_never_swaps() {
    // 1. Exact R2 counterexample: loose list `- a\n\n- b` (TextView single block 0) followed by
    //    Table A (`block_key="1"`) and Table B (`block_key="2"`).
    let loose_md = "- a\n\n- b\n\n| A |\n|---|\n| 1 |\n\n| B |\n|---|\n| 2 |";
    let tables = extract_markdown_tables(loose_md);
    assert_eq!(tables.len(), 2);

    let mut cache = TableBlockKeyCache::new(markdown_content_hash(loose_md));
    let ta = cache.resolve(&tables, "1").expect("table A");
    assert_eq!(ta.headers, vec!["A"]);
    assert_eq!(ta.rows, vec![vec!["1"]]);
    let tb = cache.resolve(&tables, "2").expect("table B");
    assert_eq!(tb.headers, vec!["B"]);
    assert_eq!(tb.rows, vec![vec!["2"]]);

    // Strictly exclusive 1-to-1 bindings: no two distinct keys ever share one table_idx.
    assert_eq!(cache.bindings().get("1"), Some(&0));
    assert_eq!(cache.bindings().get("2"), Some(&1));
    assert!(
        cache.resolve(&tables, "9").is_none(),
        "must not alias an already-bound table_idx to an extra key"
    );

    // Re-renders with unchanged markdown hash hit exact cached bindings.
    cache.reset_if_hash_changed(markdown_content_hash(loose_md));
    assert_eq!(cache.resolve(&tables, "1").unwrap().headers, vec!["A"]);
    assert_eq!(cache.resolve(&tables, "2").unwrap().headers, vec!["B"]);

    // 2. List type switch (`- a\n1. b`) + two tables (`block_key="2"` & `"3"`).
    let switch_md = "- a\n1. b\n\n| A |\n|---|\n| 1 |\n\n| B |\n|---|\n| 2 |";
    let switch_tables = extract_markdown_tables(switch_md);
    cache.reset_if_hash_changed(markdown_content_hash(switch_md));
    assert_eq!(
        cache.resolve(&switch_tables, "2").unwrap().headers,
        vec!["A"]
    );
    assert_eq!(
        cache.resolve(&switch_tables, "3").unwrap().headers,
        vec!["B"]
    );
    assert_eq!(cache.bindings().len(), 2);

    // 3. Setext heading (`Title\n---`) + two tables (`block_key="1"` & `"2"`).
    let setext_md = "Title\n---\n\n| A |\n|---|\n| 1 |\n\n| B |\n|---|\n| 2 |";
    let setext_tables = extract_markdown_tables(setext_md);
    cache.reset_if_hash_changed(markdown_content_hash(setext_md));
    assert_eq!(
        cache.resolve(&setext_tables, "1").unwrap().headers,
        vec!["A"]
    );
    assert_eq!(
        cache.resolve(&setext_tables, "2").unwrap().headers,
        vec!["B"]
    );
}

#[test]
fn wo210_r1_p1_5_image_lightbox_intent_restores_focus_and_p2_5_uri_allowlist() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let user_msg = TranscriptItem::user("u-img", "查看附图", "10:00");
    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-img",
        vec![user_msg.clone()],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-img".to_owned());

    let (cx, _) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let focus_restored = Rc::new(Cell::new(0usize));
    let focus_cb = Rc::clone(&focus_restored);
    let host = MessageHostContext {
        row_key: RowKey::local("thr-img", "u-img"),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(move || {
            focus_cb.set(focus_cb.get() + 1);
        }),
        reveal_request_id: None,
        reveal_cancelled: signal(false),
    };

    // Mounting `render_message_extras` registers `host.restore_focus` for this row.
    let _ = cx
        .ports
        .message_extras
        .render_message_extras(&cx, &host, &user_msg);

    // Real `207` `on_image_press` path dispatches `Custom("message_extras", "open_lightbox")`.
    let opened = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_lightbox".to_owned(),
            payload: Some("u-img|https://example.com/pic.png".to_owned()),
        },
    );
    assert!(opened);
    assert!(cx.store.overlays.borrow().lightbox_open);
    assert!(matches!(
        ctrl.lightbox.borrow().as_ref(),
        Some(LightboxContent::Image(img))
            if img.resolved_uri.as_deref() == Some("https://example.com/pic.png")
                && img.error.is_none()
    ));

    // Closing lightbox MUST invoke `host.restore_focus` exactly once.
    let closed = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::DismissOverlay(OverlayDismissTarget::Lightbox),
    );
    assert!(closed);
    assert!(!cx.store.overlays.borrow().lightbox_open);
    assert_eq!(focus_restored.get(), 1);

    // `P2-5`: inline URI scheme allowlist accepts safe schemes and rejects `file://` / local paths.
    assert!(is_allowed_inline_image_uri("https://example.com/a.png"));
    assert!(is_allowed_inline_image_uri("http://127.0.0.1:8080/a.png"));
    assert!(is_allowed_inline_image_uri("data:image/png;base64,AAAA"));
    assert!(is_allowed_inline_image_uri("workbench-attachment://att-1"));
    assert!(!is_allowed_inline_image_uri("file:///etc/passwd"));
    assert!(!is_allowed_inline_image_uri(r"C:\Users\secret.png"));
    assert!(!is_allowed_inline_image_uri("javascript:alert(1)"));

    let blocked = resolve_image_lightbox_state(
        &cx.store,
        &LightboxOpenRequest {
            row_key: RowKey::local("thr-img", "u-img"),
            kind: LightboxTargetKind::Image,
            source_id: "file:///etc/passwd".to_owned(),
            title: None,
        },
    );
    assert!(blocked.resolved_uri.is_none());
    assert!(blocked.error.is_some());
}

fn build_test_sourcemap_with_links(raw: &str) -> Rc<SourceMap> {
    let bytes = raw.as_bytes();
    let mut pieces = Vec::new();
    let mut i = 0usize;
    let mut u16_cursor = 0u32;

    let push_visible =
        |slice: &str, base_byte: usize, pieces: &mut Vec<Piece>, u16_cur: &mut u32| {
            for (rel, ch) in slice.char_indices() {
                let b_start = base_byte + rel;
                let b_end = b_start + ch.len_utf8();
                let u_end = *u16_cur + ch.len_utf16() as u32;
                let kind = if ch.is_ascii() {
                    MapKind::Literal
                } else {
                    MapKind::Decoded
                };
                pieces.push(Piece {
                    src: b_start..b_end,
                    plain: *u16_cur..u_end,
                    kind,
                });
                *u16_cur = u_end;
            }
        };

    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(rb_rel) = raw[i + 1..].find("](")
        {
            let rb = i + 1 + rb_rel;
            if let Some(rp_rel) = raw[rb + 2..].find(')') {
                let rp = rb + 2 + rp_rel;
                pieces.push(Piece {
                    src: i..(i + 1),
                    plain: u16_cursor..u16_cursor,
                    kind: MapKind::Hidden,
                });
                push_visible(&raw[(i + 1)..rb], i + 1, &mut pieces, &mut u16_cursor);
                pieces.push(Piece {
                    src: rb..(rp + 1),
                    plain: u16_cursor..u16_cursor,
                    kind: MapKind::Hidden,
                });
                i = rp + 1;
                continue;
            }
        }
        let ch = raw[i..].chars().next().expect("valid char");
        let b_end = i + ch.len_utf8();
        let u_end = u16_cursor + ch.len_utf16() as u32;
        pieces.push(Piece {
            src: i..b_end,
            plain: u16_cursor..u_end,
            kind: if ch.is_ascii() {
                MapKind::Literal
            } else {
                MapKind::Decoded
            },
        });
        u16_cursor = u_end;
        i = b_end;
    }

    Rc::new(SourceMap::from_blocks(
        1,
        raw.len(),
        u16_cursor,
        vec![BlockMap::new(0, 0, Rc::from(pieces))],
    ))
}

#[test]
fn wo213d_p1_02_synthetic_quotes_pass_new_and_existing_sessions_while_corrupt_blocked() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-exist",
        vec![TranscriptItem::assistant("a-1", "正文消息", "10:00", false)],
        Some(1),
        false,
    ));
    let (cx, _) = make_ctx(model);
    let reviewer = cx.store.preflight_review.borrow().clone();

    // 1. Known 212 synthetic quotes pass in BOTH brand-new session (`thread_id: None`) AND existing session.
    for target_id in [
        SYNTHETIC_QUOTE_BTW_CONCLUSION,
        SYNTHETIC_QUOTE_BTW_CONCLUSION_LEGACY,
        SYNTHETIC_QUOTE_SCRATCHPAD_NOTE,
        "file-preview:src/main.rs",
    ] {
        let ann = DraftAnnotation::new("syn-1", target_id, 0..10, "有效摘录", "");
        for tid in [None, Some("thr-exist".to_owned())] {
            let req = PreflightReviewRequest {
                request_id: 10,
                draft_key: tid.clone().unwrap_or_default(),
                draft_version: 1,
                host_id: None,
                thread_id: tid,
                annotations: vec![ann.clone()],
            };
            assert_eq!(
                reviewer.review_before_submit(&cx.store, &req),
                PreflightReviewOutcome::Ready,
                "synthetic target `{target_id}` must pass preflight"
            );
        }
    }

    // 2. Unknown target_item_id, empty quote, broken range, and corrupted extra_ranges MUST be Blocked.
    let bad_cases = [
        DraftAnnotation::new("bad-unknown", "unknown-item-99", 0..6, "摘录", "批注"),
        DraftAnnotation::new(
            "bad-range",
            SYNTHETIC_QUOTE_BTW_CONCLUSION,
            4..4,
            "摘录",
            "",
        ),
        DraftAnnotation::new(
            "bad-quote",
            SYNTHETIC_QUOTE_SCRATCHPAD_NOTE,
            0..4,
            "   ",
            "",
        ),
        DraftAnnotation::new(
            "bad-extra",
            SYNTHETIC_QUOTE_BTW_CONCLUSION,
            0..4,
            "摘录",
            "",
        )
        .with_extra_ranges(vec![AnnotationSourceSpan {
            target_item_id: "unknown-extra".to_owned(),
            source_start: 0,
            source_end: 3,
        }]),
    ];
    for ann in bad_cases {
        let req = PreflightReviewRequest {
            request_id: 11,
            draft_key: "thr-exist".to_owned(),
            draft_version: 2,
            host_id: None,
            thread_id: Some("thr-exist".to_owned()),
            annotations: vec![ann],
        };
        assert!(
            matches!(
                reviewer.review_before_submit(&cx.store, &req),
                PreflightReviewOutcome::Blocked { .. }
            ),
            "corrupted or unknown annotation must remain fail-closed Blocked"
        );
    }
}

#[test]
fn wo213d_p1_03_structured_selection_reverse_map_duplicates_cjk_emoji_links_and_unready_cleanup() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let raw_dup = "foo xx foo";
    let raw_emoji = "你好🚀测试";
    let raw_link = "请看 [设计文档](https://example.com/spec) 细节";

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-p103",
        vec![
            TranscriptItem::assistant("a-dup", raw_dup, "10:00", false),
            TranscriptItem::assistant("a-emoji", raw_emoji, "10:01", false),
            TranscriptItem::assistant("a-link", raw_link, "10:02", false),
        ],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-p103".to_owned());

    let (cx, _) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let reviewer = cx.store.preflight_review.borrow().clone();
    let theme = make_theme(ThemeMode::Dark);

    // 1. SourceMap unready -> open_annotation_popover fails closed & recycles `annotation_popover_open`.
    cx.store.overlays.borrow_mut().annotation_popover_open = true;
    let rk_dup = RowKey::local("thr-p103", "a-dup");
    let unready_payload = StructuredAnnotationSelectionPayload {
        row_key: rk_dup.clone(),
        content_version: 0,
        start_utf16: 7,
        end_utf16: 10,
        selected_text: "foo".to_owned(),
        spans: vec![SelectionPlainSpan {
            row_key: rk_dup.clone(),
            content_version: 0,
            start_utf16: 7,
            end_utf16: 10,
        }],
    }
    .encode()
    .expect("encode");
    let opened_unready = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_annotation_popover".to_owned(),
            payload: Some(unready_payload.clone()),
        },
    );
    assert!(!opened_unready);
    assert!(
        !cx.store.overlays.borrow().annotation_popover_open,
        "unready SourceMap must recycle overlays.annotation_popover_open"
    );

    // 2. Duplicate word `"foo xx foo"` selecting SECOND `"foo"` (`7..10`) -> exact raw `7..10`,
    //    highlight matches `7..10`, preflight returns `Ready`.
    let sm_dup = build_test_sourcemap_with_links(raw_dup);
    ctrl.register_test_source_map(rk_dup.clone(), Rc::clone(&sm_dup));
    assert!(cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_annotation_popover".to_owned(),
            payload: Some(unready_payload),
        },
    ));
    let pop_dup = ctrl.annotation_popover.borrow().clone().expect("popover");
    assert_eq!(pop_dup.source_range, 7..10);
    let ann_dup = DraftAnnotation::new(
        "ann-dup-2",
        "a-dup",
        pop_dup.source_range,
        pop_dup.quote,
        "第二个 foo",
    );
    let _ = cx
        .store
        .model
        .borrow_mut()
        .upsert_draft_annotation(Some("thr-p103"), ann_dup.clone());
    let hl_dup = build_item_range_highlights(
        &cx.store.model.borrow(),
        &rk_dup,
        &TranscriptItem::assistant("a-dup", raw_dup, "10:00", false),
        Some(sm_dup.as_ref()),
        None,
        &theme,
    );
    assert_eq!(hl_dup.len(), 1);
    assert_eq!(hl_dup[0].range, TextViewRange::new(7, 10));
    assert_eq!(
        reviewer.review_before_submit(
            &cx.store,
            &PreflightReviewRequest {
                request_id: 21,
                draft_key: "thr-p103".to_owned(),
                draft_version: 1,
                host_id: None,
                thread_id: Some("thr-p103".to_owned()),
                annotations: vec![ann_dup],
            },
        ),
        PreflightReviewOutcome::Ready
    );

    // 3. CJK + Emoji UTF-16 surrogate pair (`"你好🚀测试"`): `"🚀测试"` is UTF-16 `2..6`.
    let rk_emoji = RowKey::local("thr-p103", "a-emoji");
    let sm_emoji = build_test_sourcemap_with_links(raw_emoji);
    ctrl.register_test_source_map(rk_emoji.clone(), Rc::clone(&sm_emoji));
    let emoji_payload = StructuredAnnotationSelectionPayload {
        row_key: rk_emoji.clone(),
        content_version: 0,
        start_utf16: 2,
        end_utf16: 6,
        selected_text: "🚀测试".to_owned(),
        spans: vec![SelectionPlainSpan {
            row_key: rk_emoji.clone(),
            content_version: 0,
            start_utf16: 2,
            end_utf16: 6,
        }],
    }
    .encode()
    .expect("encode emoji");
    assert!(cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_annotation_popover".to_owned(),
            payload: Some(emoji_payload),
        },
    ));
    let pop_emoji = ctrl
        .annotation_popover
        .borrow()
        .clone()
        .expect("emoji popover");
    assert_eq!(&raw_emoji[pop_emoji.source_range.clone()], "🚀测试");
    let ann_emoji = DraftAnnotation::new(
        "ann-emoji",
        "a-emoji",
        pop_emoji.source_range,
        pop_emoji.quote,
        "代理对",
    );
    let _ = cx
        .store
        .model
        .borrow_mut()
        .upsert_draft_annotation(Some("thr-p103"), ann_emoji.clone());
    let hl_emoji = build_item_range_highlights(
        &cx.store.model.borrow(),
        &rk_emoji,
        &TranscriptItem::assistant("a-emoji", raw_emoji, "10:01", false),
        Some(sm_emoji.as_ref()),
        None,
        &theme,
    );
    assert_eq!(hl_emoji[0].range, TextViewRange::new(2, 6));
    assert_eq!(
        reviewer.review_before_submit(
            &cx.store,
            &PreflightReviewRequest {
                request_id: 22,
                draft_key: "thr-p103".to_owned(),
                draft_version: 2,
                host_id: None,
                thread_id: Some("thr-p103".to_owned()),
                annotations: vec![ann_emoji],
            },
        ),
        PreflightReviewOutcome::Ready
    );

    // 4. Markdown link (`"请看 [设计文档](https://example.com/spec) 细节"`):
    //    Plain text is `"请看 设计文档 细节"` (length 10 UTF-16); selecting `"看 设计文档 细"` (`1..9`).
    let rk_link = RowKey::local("thr-p103", "a-link");
    let sm_link = build_test_sourcemap_with_links(raw_link);
    ctrl.register_test_source_map(rk_link.clone(), Rc::clone(&sm_link));
    let link_payload = StructuredAnnotationSelectionPayload {
        row_key: rk_link.clone(),
        content_version: 0,
        start_utf16: 1,
        end_utf16: 9,
        selected_text: "看 设计文档 细".to_owned(),
        spans: vec![SelectionPlainSpan {
            row_key: rk_link.clone(),
            content_version: 0,
            start_utf16: 1,
            end_utf16: 9,
        }],
    }
    .encode()
    .expect("encode link");
    assert!(cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_annotation_popover".to_owned(),
            payload: Some(link_payload),
        },
    ));
    let pop_link = ctrl
        .annotation_popover
        .borrow()
        .clone()
        .expect("link popover");
    let ann_link = DraftAnnotation::new(
        "ann-link",
        "a-link",
        pop_link.source_range,
        pop_link.quote,
        "链接跨段",
    );
    let _ = cx
        .store
        .model
        .borrow_mut()
        .upsert_draft_annotation(Some("thr-p103"), ann_link.clone());
    let hl_link = build_item_range_highlights(
        &cx.store.model.borrow(),
        &rk_link,
        &TranscriptItem::assistant("a-link", raw_link, "10:02", false),
        Some(sm_link.as_ref()),
        None,
        &theme,
    );
    assert_eq!(hl_link[0].range, TextViewRange::new(1, 9));
    assert_eq!(
        reviewer.review_before_submit(
            &cx.store,
            &PreflightReviewRequest {
                request_id: 23,
                draft_key: "thr-p103".to_owned(),
                draft_version: 3,
                host_id: None,
                thread_id: Some("thr-p103".to_owned()),
                annotations: vec![ann_link],
            },
        ),
        PreflightReviewOutcome::Ready
    );
}

#[test]
fn wo213d_p1_04_popover_send_to_btw_emits_structured_payload_without_redundant_route() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    let remote_summary = make_remote_summary("peer-seoul", "sws-btw", "thr-btw");
    let remote_snapshot = TranscriptPage {
        thread_id: "thr-btw".to_owned(),
        items: vec![
            SequencedTranscriptItem {
                item_seq: 100,
                item: TranscriptItem::assistant("a-old", "older excerpt here", "10:00", false),
            },
            SequencedTranscriptItem {
                item_seq: 101,
                item: TranscriptItem::assistant("a-new", "newest tail message", "10:01", false),
            },
        ],
        earliest_seq: Some(100),
        latest_seq: Some(101),
        total_items: 2,
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-seoul".to_owned(),
        "Seoul".to_owned(),
        remote_summary,
        remote_snapshot,
        7,
    ));

    let (cx, intents) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let rk_old = RowKey::remote("peer-seoul", "thr-btw", "a-old");
    let host = MessageHostContext {
        row_key: rk_old.clone(),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(|| {}),
        reveal_request_id: None,
        reveal_cancelled: signal(false),
    };
    let pop = AnnotationPopoverState {
        row_key: rk_old.clone(),
        primary_row_key: rk_old,
        annotation_id: None,
        source_range: 6..13,
        extra_ranges: Vec::new(),
        plain_range: Some((6, 13)),
        quote: "excerpt".to_owned(),
        draft_note: String::new(),
        is_submitted_readonly: false,
    };
    let old_item = TranscriptItem::assistant("a-old", "older excerpt here", "10:00", false);

    assert!(dispatch_popover_send_to_btw(
        &cx, &ctrl, &host, &old_item, &pop
    ));
    assert_eq!(intents.borrow().len(), 1);
    assert!(
        !intents
            .borrow()
            .iter()
            .any(|i| matches!(i, UiIntent::OpenRightRoute(RightPanelRoute::Session(_))))
    );
    let decoded = match &intents.borrow()[0] {
        UiIntent::Custom {
            domain,
            action,
            payload: Some(raw),
        } if *domain == ACTION_DOMAIN_AUXILIARY && action == ACTION_ENQUEUE_BTW_SELECTION => {
            BtwSelectionPayload::decode(raw).expect("decode BtwSelectionPayload")
        }
        other => panic!("unexpected intent: {other:?}"),
    };
    assert_eq!(decoded.host_id.as_deref(), Some("peer-seoul"));
    assert_eq!(decoded.shared_workspace_id.as_deref(), Some("sws-btw"));
    assert_eq!(decoded.thread_id.as_deref(), Some("thr-btw"));
    assert_eq!(decoded.item_id, "a-old");
    assert_eq!(decoded.item_seq, Some(100));
    assert_eq!(decoded.start_utf16, 6);
    assert_eq!(decoded.end_utf16, 13);
    assert_eq!(decoded.selected_text, "excerpt");
}

#[test]
fn wo213d_p1_05_prompt_rail_tracks_active_target_and_rejects_stale_clicks() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-same",
        vec![TranscriptItem::user("lu-1", "本地提问", "10:00")],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-same".to_owned());

    let (cx, intents) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let jumps: Rc<RefCell<Vec<(CardTargetContext, Option<i64>)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let jumps_cb = Rc::clone(&jumps);
    let host = PromptRailHostContext {
        viewport_width: 1440.0,
        main_width: 960.0,
        scroll_to_anchor: Rc::new(move |target, seq| {
            jumps_cb.borrow_mut().push((target, seq));
        }),
    };

    // 1. Local target active -> local jump succeeds.
    let local_target = CardTargetContext::local("thr-same");
    let local_anchor = make_anchor(1, "lu-1", 1);
    assert!(is_active_prompt_rail_target(
        &cx.store.model.borrow(),
        &local_target
    ));
    assert!(dispatch_prompt_anchor_jump(
        &cx,
        &ctrl,
        &host,
        local_target.clone(),
        &local_anchor,
        true,
    ));
    assert_eq!(jumps.borrow().len(), 1);

    // 2. Switch to Remote B with identical `thread_id = "thr-same"` via `active_target_rev` bump.
    let remote_b_snap = TranscriptPage {
        thread_id: "thr-same".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 10,
            item: TranscriptItem::user("rbu-1", "远端 B 提问", "11:00"),
        }],
        earliest_seq: Some(10),
        latest_seq: Some(10),
        total_items: 1,
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    cx.store.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-b".to_owned(),
        "Peer B".to_owned(),
        make_remote_summary("peer-b", "sws-b", "thr-same"),
        remote_b_snap,
        1,
    ));
    let mut dirty = DirtyFlags::default();
    dirty.active_thread_changed = true;
    cx.store.commit_dirty(&dirty);

    // Stale click for Local A MUST be rejected with ZERO dispatches!
    jumps.borrow_mut().clear();
    intents.borrow_mut().clear();
    assert!(!is_active_prompt_rail_target(
        &cx.store.model.borrow(),
        &local_target
    ));
    assert!(!dispatch_prompt_anchor_jump(
        &cx,
        &ctrl,
        &host,
        local_target,
        &local_anchor,
        true,
    ));
    assert!(jumps.borrow().is_empty());
    assert!(intents.borrow().is_empty());

    // 3. Switch from Remote B (`peer-b`) to Remote C (`peer-c`) with SAME `thread_id = "thr-same"`.
    let remote_b_target = CardTargetContext::remote("peer-b", Some("sws-b".to_owned()), "thr-same");
    let remote_c_snap = TranscriptPage {
        thread_id: "thr-same".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 20,
            item: TranscriptItem::user("rcu-1", "远端 C 提问", "12:00"),
        }],
        earliest_seq: Some(20),
        latest_seq: Some(20),
        total_items: 1,
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    cx.store.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-c".to_owned(),
        "Peer C".to_owned(),
        make_remote_summary("peer-c", "sws-c", "thr-same"),
        remote_c_snap,
        2,
    ));
    cx.store.commit_dirty(&dirty);

    assert!(!dispatch_prompt_anchor_jump(
        &cx,
        &ctrl,
        &host,
        remote_b_target,
        &make_anchor(10, "rbu-1", 1),
        true,
    ));
    assert!(jumps.borrow().is_empty());
    assert!(intents.borrow().is_empty());

    // 4. Close Remote C -> Remote C target becomes inactive and rail_rev bumps cleanly.
    let remote_c_target = CardTargetContext::remote("peer-c", Some("sws-c".to_owned()), "thr-same");
    let rail_before_close = ctrl.rail_rev.get_untracked();
    cx.store.model.borrow_mut().active_remote_thread = None;
    cx.store.model.borrow_mut().active_thread_id = None;
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::RemoteThreadClosed {
            host_id: "peer-c".to_owned(),
            thread_id: "thr-same".to_owned(),
        },
    );
    assert!(ctrl.rail_rev.get_untracked() > rail_before_close);
    assert!(!dispatch_prompt_anchor_jump(
        &cx,
        &ctrl,
        &host,
        remote_c_target,
        &make_anchor(20, "rcu-1", 1),
        true,
    ));
    assert!(jumps.borrow().is_empty());
}

#[test]
fn wo213d_p2_01_preflight_dedup_stalled_cursor_32_page_cap_and_no_history_reach_blocked() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-budget",
        vec![TranscriptItem::assistant("a-100", "最新页", "10:00", false)],
        Some(100),
        true,
    ));
    model.active_thread_id = Some("thr-budget".to_owned());

    let (cx, intents) = make_ctx(model);
    let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> = Rc::new(RefCell::new(Vec::new()));
    let notices_cb = Rc::clone(&notices);
    cx.register_preflight_revalidate_listener("test_208_budget", move |_, n| {
        notices_cb.borrow_mut().push(n.clone());
    });
    let reviewer = cx.store.preflight_review.borrow().clone();

    // 1. Duplicate calls for the same `(thread_id, cursor)` dispatch ONLY ONE page request.
    let stalled_req = PreflightReviewRequest {
        request_id: 301,
        draft_key: "thr-budget".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-budget".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-miss",
            "a-never",
            0..6,
            "旧文",
            "查",
        )],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &stalled_req),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &stalled_req),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert_eq!(
        intents.borrow().len(),
        1,
        "duplicate (thread_id, cursor) must be strictly deduplicated"
    );

    // LibraryInspector page for same thread must NOT trigger stalled-cursor termination!
    let insp_page = TranscriptPage {
        thread_id: "thr-budget".to_owned(),
        items: Vec::new(),
        earliest_seq: Some(100),
        latest_seq: Some(100),
        total_items: 1,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    cx.store.transient.borrow_mut().library_inspector_page = Some(insp_page.clone());
    cx.store
        .event_observers
        .notify(&cx.store, &CoreEvent::OlderTranscriptPageLoaded(insp_page));
    assert!(notices.borrow().is_empty());

    // 2. Real Transcript page arrives with STALLED cursor (`earliest_loaded_seq` still 100) ->
    //    notifies `208` and revalidation deterministically returns `Blocked`!
    cx.store.transient.borrow_mut().library_inspector_page = None;
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
            thread_id: "thr-budget".to_owned(),
            items: Vec::new(),
            earliest_seq: Some(100),
            latest_seq: Some(100),
            total_items: 1,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        }),
    );
    assert_eq!(notices.borrow().len(), 1);
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &stalled_req),
        PreflightReviewOutcome::Blocked { .. }
    ));

    // 3. 32-page cumulative cap: advancing cursor 32 times terminates in `Blocked` (never resets!).
    notices.borrow_mut().clear();
    intents.borrow_mut().clear();
    {
        let mut m = cx.store.model.borrow_mut();
        m.threads[0].earliest_loaded_seq = Some(500);
        m.threads[0].has_older_history = true;
    }
    let cap_req = PreflightReviewRequest {
        request_id: 302,
        draft_key: "thr-budget".to_owned(),
        draft_version: 2,
        host_id: None,
        thread_id: Some("thr-budget".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-cap",
            "a-never-found",
            0..6,
            "旧文",
            "查",
        )],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &cap_req),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    for step in 1..=MAX_PREFLIGHT_PAGE_STEPS {
        let next_cursor = 500 - i64::from(step) * 10;
        {
            let mut m = cx.store.model.borrow_mut();
            m.threads[0].earliest_loaded_seq = Some(next_cursor);
            m.threads[0].has_older_history = true;
        }
        cx.store.event_observers.notify(
            &cx.store,
            &CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                thread_id: "thr-budget".to_owned(),
                items: Vec::new(),
                earliest_seq: Some(next_cursor),
                latest_seq: Some(next_cursor),
                total_items: 1,
                has_more: true,
                has_newer: false,
                payload_blobs: Vec::new(),
            }),
        );
    }
    assert_eq!(notices.borrow().len(), 1);
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &cap_req),
        PreflightReviewOutcome::Blocked { .. }
    ));
}

#[test]
fn wo213d_p2_02_mounted_long_row_sequential_reveals_cancel_same_id_and_live_rail_viewport() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let long_body = "alpha first target paragraph\n\nomega second target paragraph";
    let first_start = long_body.find("first target").unwrap();
    let first_end = first_start + "first target".len();
    let second_start = long_body.find("second target").unwrap();
    let second_end = second_start + "second target".len();

    let mut model = WorkbenchStore::empty_state();
    let item_long = TranscriptItem::assistant("a-long", long_body, "10:00", false);
    model.threads.push(make_thread(
        "thr-same",
        vec![
            TranscriptItem::user("u-1", "第一轮提问", "09:59"),
            item_long.clone(),
            TranscriptItem::user("u-2", "第二轮提问", "10:05"),
            TranscriptItem::user("u-3", "第三轮提问", "10:10"),
        ],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-same".to_owned());
    let _ = model.upsert_draft_annotation(
        Some("thr-same"),
        DraftAnnotation::new(
            "ann-1",
            "a-long",
            first_start..first_end,
            "first target",
            "位置 1",
        ),
    );
    let _ = model.upsert_draft_annotation(
        Some("thr-same"),
        DraftAnnotation::new(
            "ann-2",
            "a-long",
            second_start..second_end,
            "second target",
            "位置 2",
        ),
    );

    let (cx, _) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let rk_local = RowKey::local("thr-same", "a-long");
    let sm_long = build_test_sourcemap_with_links(long_body);
    ctrl.register_test_source_map(rk_local.clone(), Rc::clone(&sm_long));

    let cancel_sig = signal(false);
    // Notice `host.reveal_request_id` is `None` (simulating an ALREADY-MOUNTED long row!).
    let host = MessageHostContext {
        row_key: rk_local.clone(),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(|| {}),
        reveal_request_id: None,
        reveal_cancelled: cancel_sig,
    };

    // 1. Jump to annotation 1 on already-mounted row -> exact range 1 recorded.
    let req_1 = RevealAnnotationRequest {
        request_id: 101,
        host_id: None,
        thread_id: "thr-same".to_owned(),
        item_id: "a-long".to_owned(),
        annotation_id: "ann-1".to_owned(),
    };
    cx.store
        .signals
        .pending_reveal_annotation
        .set(Some(req_1.clone()));
    let _ = sync_message_annotations_host(&cx, &ctrl, &host, &item_long, 1, 1);
    assert_eq!(
        ctrl.last_precise_reveal.borrow().get(&rk_local).copied(),
        Some((
            101,
            TextViewRange::new(first_start as u32, first_end as u32)
        ))
    );

    // 2. Jump to annotation 2 on the SAME already-mounted row -> exact range 2 recorded!
    let req_2 = RevealAnnotationRequest {
        request_id: 102,
        host_id: None,
        thread_id: "thr-same".to_owned(),
        item_id: "a-long".to_owned(),
        annotation_id: "ann-2".to_owned(),
    };
    cx.store
        .signals
        .pending_reveal_annotation
        .set(Some(req_2.clone()));
    let _ = sync_message_annotations_host(&cx, &ctrl, &host, &item_long, 2, 1);
    assert_eq!(
        ctrl.last_precise_reveal.borrow().get(&rk_local).copied(),
        Some((
            102,
            TextViewRange::new(second_start as u32, second_end as u32)
        ))
    );

    // 3. Same-ID remote row MUST NOT match local reveal request!
    let rk_remote_same = RowKey::remote("peer-1", "thr-same", "a-long");
    assert!(!matches_reveal_request(&req_2, &rk_remote_same));

    // 4. Wheel cancel (`reveal_cancelled = true`) clears reveal and NEVER jumps back!
    cancel_sig.set(true);
    let _ = sync_message_annotations_host(&cx, &ctrl, &host, &item_long, 3, 1);
    assert!(ctrl.last_precise_reveal.borrow().get(&rk_local).is_none());

    // 5. Prompt Rail live viewport highlighting reacts to scrolled top item & bottom flag.
    let rail_data = resolve_prompt_rail_data(&cx.store.model.borrow()).expect("rail data");
    let vp_top_u1 = crate::features::transcript::stream::LiveTranscriptViewportPosition {
        origin: crate::store::Origin::Local,
        thread_id: "thr-same".to_owned(),
        top_item_id: Some("u-1".to_owned()),
        visible_item_ids: vec!["u-1".to_owned(), "a-long".to_owned()],
        is_at_bottom: false,
    };
    assert_eq!(
        resolve_active_prompt_anchor_for_viewport(&rail_data, Some(&vp_top_u1), None).as_deref(),
        Some("u-1")
    );
    let vp_top_u2 = crate::features::transcript::stream::LiveTranscriptViewportPosition {
        origin: crate::store::Origin::Local,
        thread_id: "thr-same".to_owned(),
        top_item_id: Some("u-2".to_owned()),
        visible_item_ids: vec!["u-2".to_owned()],
        is_at_bottom: false,
    };
    assert_eq!(
        resolve_active_prompt_anchor_for_viewport(&rail_data, Some(&vp_top_u2), Some("u-1"))
            .as_deref(),
        Some("u-2")
    );
    let vp_bottom = crate::features::transcript::stream::LiveTranscriptViewportPosition {
        origin: crate::store::Origin::Local,
        thread_id: "thr-same".to_owned(),
        top_item_id: Some("u-2".to_owned()),
        visible_item_ids: vec!["u-2".to_owned(), "u-3".to_owned()],
        is_at_bottom: true,
    };
    assert_eq!(
        resolve_active_prompt_anchor_for_viewport(&rail_data, Some(&vp_bottom), Some("u-1"))
            .as_deref(),
        Some("u-3")
    );
}

#[test]
fn wo213d_r2_p1_2_error_cleanup_retry_unlock_and_no_more_history_blocked() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-err",
        vec![TranscriptItem::assistant("a-100", "最新页", "10:00", false)],
        Some(100),
        true,
    ));
    model.active_thread_id = Some("thr-err".to_owned());

    let (cx, intents) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> = Rc::new(RefCell::new(Vec::new()));
    let notices_cb = Rc::clone(&notices);
    cx.register_preflight_revalidate_listener("test_208_err", move |_, n| {
        notices_cb.borrow_mut().push(n.clone());
    });
    let reviewer = cx.store.preflight_review.borrow().clone();

    let req1 = PreflightReviewRequest {
        request_id: 401,
        draft_key: "thr-err".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-err".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-err", "a-50", 0..6, "旧文", "查")],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &req1),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert_eq!(intents.borrow().len(), 1);
    assert_eq!(ctrl.pending_preflights.borrow().len(), 1);

    // 1. CoreEvent::Error(LoadOlderTranscriptPage) cleans pending_preflights and notifies `208`
    //    so failed `req1` transitions deterministically to `Blocked` (NEVER infinite wait!).
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::Error {
            operation: "LoadOlderTranscriptPage(thr-err)".to_owned(),
            message: "storage busy".to_owned(),
        },
    );
    assert!(ctrl.pending_preflights.borrow().is_empty());
    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(notices.borrow()[0].request_id, 401);
    match reviewer.review_before_submit(&cx.store, &req1) {
        PreflightReviewOutcome::Blocked { reason } => {
            assert!(reason.contains("历史补页失败"));
            assert!(reason.contains("storage busy"));
        }
        other => panic!("expected Blocked after page load error, got {other:?}"),
    }

    // 2. Fresh retry `req2` on the SAME `(thread_id, cursor)` is UNBLOCKED and genuinely
    //    dispatches a new `LoadOlderTranscriptPage`!
    intents.borrow_mut().clear();
    notices.borrow_mut().clear();
    let req2 = PreflightReviewRequest {
        request_id: 402,
        draft_key: "thr-err".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-err".to_owned()),
        annotations: req1.annotations.clone(),
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &req2),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert_eq!(
        intents.borrow().len(),
        1,
        "retry request after CoreEvent::Error must dispatch a fresh page load"
    );

    // 3. If `req2` is abandoned without error (coordinator has NO active in-flight request),
    //    a newer `req3` on the same `(thread_id, cursor)` prunes the stale `req2` pending entry
    //    and genuinely dispatches a fresh page load; whereas when `PageCoordinatorState` DOES
    //    have an active `older_in_flight`, a concurrent `req4` is cleanly deduplicated.
    intents.borrow_mut().clear();
    let req3 = PreflightReviewRequest {
        request_id: 403,
        draft_key: "thr-err".to_owned(),
        draft_version: 2,
        host_id: None,
        thread_id: Some("thr-err".to_owned()),
        annotations: req1.annotations.clone(),
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &req3),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert_eq!(
        intents.borrow().len(),
        1,
        "idle coordinator must prune stale pending and allow req3 to dispatch"
    );
    assert!(
        !ctrl
            .pending_preflights
            .borrow()
            .iter()
            .any(|p| p.request_id == 402),
        "stale pending entry from abandoned req2 must be pruned"
    );

    intents.borrow_mut().clear();
    cx.store.page_coordinator.borrow_mut().older_in_flight = Some(ActivePageRequest {
        consumer: PageConsumer::Transcript,
        host_id: None,
        thread_id: "thr-err".to_owned(),
        direction: PageDirection::Older,
        cursor_seq: 100,
        limit: 40,
        until_seq: None,
        generation: 1,
    });
    let req4 = PreflightReviewRequest {
        request_id: 404,
        draft_key: "thr-err".to_owned(),
        draft_version: 3,
        host_id: None,
        thread_id: Some("thr-err".to_owned()),
        annotations: req1.annotations.clone(),
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &req4),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert!(
        intents.borrow().is_empty(),
        "live PageCoordinatorState in-flight request must deduplicate req4"
    );

    // 4. Genuine `has_more_history == false` (`NoMoreHistory -> Blocked`) coverage!
    cx.store.page_coordinator.borrow_mut().older_in_flight = None;
    notices.borrow_mut().clear();
    let final_page = TranscriptPage {
        thread_id: "thr-err".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 10,
            item: TranscriptItem::assistant("a-10", "别的旧消息", "09:00", false),
        }],
        earliest_seq: Some(10),
        latest_seq: Some(10),
        total_items: 2,
        has_more: false,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    cx.store
        .model
        .borrow_mut()
        .apply_older_transcript_page(final_page.clone());
    assert!(!cx.store.model.borrow().threads[0].has_more_history());
    cx.store
        .event_observers
        .notify(&cx.store, &CoreEvent::OlderTranscriptPageLoaded(final_page));
    assert!(
        notices.borrow().iter().any(|n| n.request_id == 404),
        "NoMoreHistory must notify 208 to revalidate"
    );
    match reviewer.review_before_submit(&cx.store, &req4) {
        PreflightReviewOutcome::Blocked { reason } => {
            assert!(
                reason.contains("已加载全部历史消息") || reason.contains("不存在"),
                "unexpected NoMoreHistory blocked reason: {reason}"
            );
        }
        other => panic!("expected Blocked on NoMoreHistory, got {other:?}"),
    }
}

#[test]
fn wo213d_r2_p2_1_and_p2_2_non_older_events_and_stale_inspector_never_false_lock_cursor_stalled() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-p21",
        vec![TranscriptItem::assistant("a-100", "最新页", "10:00", false)],
        Some(100),
        true,
    ));
    model.active_thread_id = Some("thr-p21".to_owned());

    let remote_snap = TranscriptPage {
        thread_id: "thr-r21".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 100,
            item: TranscriptItem::assistant("ra-100", "远端最新页", "10:00", false),
        }],
        earliest_seq: Some(100),
        latest_seq: Some(100),
        total_items: 2,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-1".to_owned(),
        "Peer 1".to_owned(),
        make_remote_summary("peer-1", "sws-1", "thr-r21"),
        remote_snap,
        1,
    ));

    let (cx, _) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> = Rc::new(RefCell::new(Vec::new()));
    let notices_cb = Rc::clone(&notices);
    cx.register_preflight_revalidate_listener("test_208_p21", move |_, n| {
        notices_cb.borrow_mut().push(n.clone());
    });
    let reviewer = cx.store.preflight_review.borrow().clone();

    // 1. Arm local pending NeedPage (`cursor = 100`).
    let local_req = PreflightReviewRequest {
        request_id: 501,
        draft_key: "thr-p21".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-p21".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-l", "a-50", 0..6, "旧文", "查")],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &local_req),
        PreflightReviewOutcome::NeedPage { .. }
    ));

    // NewerTranscriptPageLoaded & ThreadTailPageLoaded MUST NOT latch CursorStalled!
    let newer_page = TranscriptPage {
        thread_id: "thr-p21".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 101,
            item: TranscriptItem::assistant("a-101", "更新页", "10:01", false),
        }],
        earliest_seq: Some(101),
        latest_seq: Some(101),
        total_items: 2,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    cx.store
        .model
        .borrow_mut()
        .apply_newer_transcript_page(newer_page.clone());
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::NewerTranscriptPageLoaded(newer_page.clone()),
    );
    let thr_clone = cx.store.model.borrow().threads[0].clone();
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::ThreadTailPageLoaded {
            thread: thr_clone,
            tail_page: newer_page,
        },
    );
    assert!(notices.borrow().is_empty());
    assert_eq!(ctrl.pending_preflights.borrow().len(), 1);

    // Stale dropped LibraryInspector page (`inspector_older_generation = 2`,
    // `transcript_older_generation = 1`, `library_inspector_page = None`, page NOT applied to
    // `ui.model`) MUST NOT trigger CursorStalled!
    {
        let mut coord = cx.store.page_coordinator.borrow_mut();
        coord.inspector_older_generation = 2;
        coord.transcript_older_generation = 1;
        coord.older_in_flight = None;
    }
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
            thread_id: "thr-p21".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 80,
                item: TranscriptItem::assistant("a-stale-insp", "被丢弃检视器页", "09:50", false),
            }],
            earliest_seq: Some(80),
            latest_seq: Some(80),
            total_items: 2,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        }),
    );
    assert!(notices.borrow().is_empty());
    assert_eq!(ctrl.pending_preflights.borrow().len(), 1);

    // 2. Arm remote pending NeedPage (`cursor = 100`).
    let remote_req = PreflightReviewRequest {
        request_id: 502,
        draft_key: "remote:peer-1:thr-r21".to_owned(),
        draft_version: 1,
        host_id: Some("peer-1".to_owned()),
        thread_id: Some("thr-r21".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-r",
            "ra-50",
            0.."远端旧文".len(),
            "远端旧文",
            "查",
        )],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &remote_req),
        PreflightReviewOutcome::NeedPage { .. }
    ));

    // RemoteThreadResynced(Lagged / Reconnected / NewerHistoryPage) MUST NOT latch CursorStalled!
    for reason in [
        RemoteResyncReason::Lagged {
            missed_from_seq: 99,
        },
        RemoteResyncReason::Reconnected,
        RemoteResyncReason::NewerHistoryPage { has_more: false },
    ] {
        cx.store.event_observers.notify(
            &cx.store,
            &CoreEvent::RemoteThreadResynced {
                host_id: "peer-1".to_owned(),
                thread_id: "thr-r21".to_owned(),
                items: Vec::new(),
                latest_seq: Some(100),
                thread: None,
                pending_interactions: Vec::new(),
                reason,
            },
        );
    }
    assert!(notices.borrow().is_empty());
    assert!(
        ctrl.pending_preflights
            .borrow()
            .iter()
            .any(|p| p.request_id == 502)
    );

    // Once target naturally becomes resident during `Reconnected`, read-only residency check
    // notices it and revalidation returns `Ready`!
    {
        let mut m = cx.store.model.borrow_mut();
        if let Some(ref mut r) = m.active_remote_thread {
            r.thread.transcript.insert(
                0,
                TranscriptItem::assistant("ra-50", "远端旧文在此", "09:50", false),
            );
        }
    }
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::RemoteThreadResynced {
            host_id: "peer-1".to_owned(),
            thread_id: "thr-r21".to_owned(),
            items: Vec::new(),
            latest_seq: Some(100),
            thread: None,
            pending_interactions: Vec::new(),
            reason: RemoteResyncReason::Reconnected,
        },
    );
    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(notices.borrow()[0].request_id, 502);
    assert_eq!(
        reviewer.review_before_submit(&cx.store, &remote_req),
        PreflightReviewOutcome::Ready
    );
}

#[test]
fn wo213d_r2_p2_4_popover_send_to_btw_refuses_without_plain_range_or_sourcemap() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    let item = TranscriptItem::assistant("a-nosm", "**bold** excerpt text", "10:00", false);
    model
        .threads
        .push(make_thread("thr-nosm", vec![item.clone()], Some(1), false));
    model.active_thread_id = Some("thr-nosm".to_owned());

    let (cx, intents) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let rk = RowKey::local("thr-nosm", "a-nosm");
    let host = MessageHostContext {
        row_key: rk.clone(),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(|| {}),
        reveal_request_id: None,
        reveal_cancelled: signal(false),
    };
    let pop = AnnotationPopoverState {
        row_key: rk.clone(),
        primary_row_key: rk,
        annotation_id: None,
        source_range: 0..8,
        extra_ranges: Vec::new(),
        plain_range: None,
        quote: "bold".to_owned(),
        draft_note: String::new(),
        is_submitted_readonly: false,
    };

    assert!(
        !dispatch_popover_send_to_btw(&cx, &ctrl, &host, &item, &pop),
        "dispatch_popover_send_to_btw must refuse when both plain_range and SourceMap are absent"
    );
    assert!(intents.borrow().is_empty());
    let toast = cx
        .store
        .toast
        .borrow()
        .current()
        .cloned()
        .expect("warning toast expected");
    assert_eq!(toast.tone, ToastTone::Warning);
}

#[test]
fn wo213d_r3_p2_1_p2_2_p2_3_concurrent_error_isolation_inspector_zero_and_focus_highlight() {
    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    model.threads.push(make_thread(
        "thr-a",
        vec![TranscriptItem::assistant(
            "a-100",
            "线程 A 最新页",
            "10:00",
            false,
        )],
        Some(100),
        true,
    ));
    model.threads.push(make_thread(
        "thr-b",
        vec![TranscriptItem::assistant(
            "b-100",
            "prefix TARGET suffix",
            "10:00",
            false,
        )],
        Some(100),
        true,
    ));
    model.active_thread_id = Some("thr-a".to_owned());

    let (cx, _) = make_ctx(model);
    let ctrl = ensure_controller(&cx.store);
    let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> = Rc::new(RefCell::new(Vec::new()));
    let notices_cb = Rc::clone(&notices);
    cx.register_preflight_revalidate_listener("test_208_r3", move |_, n| {
        notices_cb.borrow_mut().push(n.clone());
    });
    let reviewer = cx.store.preflight_review.borrow().clone();

    // 1. P2-1: Arm concurrent local preflight waits on `thr-b` and `thr-a` (with `thr-a` last
    //    dispatched & active). Core emits UNTARGETED `"LoadOlderTranscriptPage"` error -> MUST
    //    drain/block ONLY `thr-a` and NEVER kill unrelated `thr-b`!
    let req_b = PreflightReviewRequest {
        request_id: 601,
        draft_key: "thr-b".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-b".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-b", "b-10", 0..6, "旧文", "查")],
    };
    let req_a = PreflightReviewRequest {
        request_id: 602,
        draft_key: "thr-a".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-a".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-a", "a-10", 0..6, "旧文", "查")],
    };
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &req_b),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert!(matches!(
        reviewer.review_before_submit(&cx.store, &req_a),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert_eq!(ctrl.pending_preflights.borrow().len(), 2);

    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::Error {
            operation: "LoadOlderTranscriptPage".to_owned(),
            message: "disk io failed".to_owned(),
        },
    );
    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(notices.borrow()[0].request_id, 602);
    assert!(
        matches!(
            reviewer.review_before_submit(&cx.store, &req_a),
            PreflightReviewOutcome::Blocked { .. }
        ),
        "failed thr-a request must converge to Blocked"
    );
    assert_eq!(
        ctrl.pending_preflights.borrow().len(),
        1,
        "unrelated thr-b pending preflight must stay untouched"
    );
    assert_eq!(ctrl.pending_preflights.borrow()[0].request_id, 601);

    // 2. P2-2 (`inspector_gen == 0`): stale/unapplied Transcript page for `thr-b` must be
    //    rejected by `is_accepted_local_transcript_page` and NEVER latch `CursorStalled`!
    notices.borrow_mut().clear();
    assert_eq!(
        cx.store
            .page_coordinator
            .borrow()
            .inspector_older_generation,
        0
    );
    cx.store.event_observers.notify(
        &cx.store,
        &CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
            thread_id: "thr-b".to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 80,
                item: TranscriptItem::assistant("b-stale", "未落地旧页", "09:50", false),
            }],
            earliest_seq: Some(80),
            latest_seq: Some(80),
            total_items: 2,
            has_more: true,
            has_newer: false,
            payload_blobs: Vec::new(),
        }),
    );
    assert!(notices.borrow().is_empty());
    assert_eq!(ctrl.pending_preflights.borrow().len(), 1);

    // 3. P2-3: `focus-locate:<item>:<start>:<end>` produces inline `PRIORITY_SEARCH` highlight
    //    and triggers `reveal_precise` at exact UTF-16 range `(7..13)`!
    let rk_b = RowKey::local("thr-b", "b-100");
    let item_b = cx.store.model.borrow().threads[1].transcript[0].clone();
    let sm_b = build_test_sourcemap_with_links("prefix TARGET suffix");
    ctrl.register_test_source_map(rk_b.clone(), Rc::clone(&sm_b));
    let cancel_sig = signal(false);
    let host = MessageHostContext {
        row_key: rk_b.clone(),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(|| {}),
        reveal_request_id: None,
        reveal_cancelled: cancel_sig,
    };
    cx.store
        .signals
        .pending_reveal_annotation
        .set(Some(RevealAnnotationRequest {
            request_id: 707,
            host_id: None,
            thread_id: "thr-b".to_owned(),
            item_id: "b-100".to_owned(),
            annotation_id: "focus-locate:b-100:7:13".to_owned(),
        }));
    let deferred = sync_message_annotations_host(&cx, &ctrl, &host, &item_b, 1, 1);
    assert!(!deferred);
    assert_eq!(
        ctrl.last_precise_reveal.borrow().get(&rk_b).copied(),
        Some((707, TextViewRange::new(7, 13)))
    );
}

fn make_real_dispatch_ctx(model: WorkbenchStore) -> FeatureCtx {
    let store = Rc::new(UiStore::new(
        model,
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
        store.preflight_review.borrow().clone(),
        Rc::clone(&store.settings_close_interceptors),
        Rc::clone(&store.focus_consumers),
    ));
    let store_emit = Rc::clone(&store);
    let cx = FeatureCtx {
        store,
        emit: Rc::new(move |intent| {
            crate::bridge::dispatch::handle_intent(&store_emit, intent);
        }),
        ports,
        window_scope: WindowScope::Workbench,
    };
    install(&cx);
    crate::features::transcript::install(&cx);
    cx
}

#[test]
fn wo213g_b01_real_pipeline_concurrent_preflight_fifo_error_isolation_inspector_and_remote_dedup() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    for (tid, item_id) in [("thr-a", "a-50"), ("thr-b", "b-50"), ("thr-c", "c-50")] {
        model.threads.push(make_thread(
            tid,
            vec![TranscriptItem::assistant(
                item_id,
                "最新页正文",
                "10:00",
                false,
            )],
            Some(50),
            true,
        ));
    }
    model.active_thread_id = Some("thr-a".to_owned());

    let cx = make_real_dispatch_ctx(model);
    let ui = Rc::clone(&cx.store);
    let ctrl = ensure_controller(&ui);
    let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
    let sent_cb = Rc::clone(&sent_cmds);
    *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
        sent_cb.borrow_mut().push(cmd);
        Ok(SendDisposition::Queued)
    }));

    let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> = Rc::new(RefCell::new(Vec::new()));
    let notices_cb = Rc::clone(&notices);
    cx.register_preflight_revalidate_listener("test_208_b01", move |_, n| {
        notices_cb.borrow_mut().push(n.clone());
    });
    let reviewer = ui.preflight_review.borrow().clone();

    // 1. Concurrent local preflight requests A (in-flight), B (queued head), C (FIFO overflow).
    let req_a = PreflightReviewRequest {
        request_id: 701,
        draft_key: "thr-a".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-a".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-a", "a-42", 0..6, "旧文", "查 A")],
    };
    let req_b = PreflightReviewRequest {
        request_id: 702,
        draft_key: "thr-b".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-b".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-b", "b-42", 0..6, "旧文", "查 B")],
    };
    let req_c = PreflightReviewRequest {
        request_id: 703,
        draft_key: "thr-c".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-c".to_owned()),
        annotations: vec![DraftAnnotation::new("ann-c", "c-42", 0..6, "旧文", "查 C")],
    };
    assert!(matches!(
        reviewer.review_before_submit(&ui, &req_a),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert!(matches!(
        reviewer.review_before_submit(&ui, &req_b),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert!(matches!(
        reviewer.review_before_submit(&ui, &req_c),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert_eq!(
        sent_cmds.borrow().len(),
        1,
        "only A is dispatched immediately"
    );
    assert_eq!(ctrl.pending_preflights.borrow().len(), 3);

    // 2. A's older page lands through real PumpDriver -> MUST land despite B/C queued, emit
    //    PreflightRevalidateNotice(701), converge A to Ready, and auto-promote B!
    let mut drv = crate::bridge::pump::PumpDriver::new();
    let out_a = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                thread_id: "thr-a".to_owned(),
                items: vec![SequencedTranscriptItem {
                    item_seq: 42,
                    item: TranscriptItem::assistant("a-42", "旧文", "09:42", false),
                }],
                earliest_seq: Some(42),
                latest_seq: Some(42),
                total_items: 2,
                has_more: true,
                has_newer: false,
                payload_blobs: Vec::new(),
            }),
        })],
        1,
    );
    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(notices.borrow()[0].request_id, 701);
    assert_eq!(
        reviewer.review_before_submit(&ui, &req_a),
        PreflightReviewOutcome::Ready
    );
    assert_eq!(out_a.commands.len(), 1);
    let meta_b = out_a.command_read_metas[0]
        .clone()
        .expect("promoted B read meta");
    assert!(
        crate::bridge::dispatch::dispatch_tracked_read_command(
            &ui,
            out_a.commands[0].clone(),
            meta_b
        )
        .is_ok()
    );

    // 3. Untargeted `CoreEvent::Error("LoadOlderTranscriptPage")` while B is in-flight and C is
    //    queued -> MUST fail ONLY B (702) and NEVER misattribute failure to queued C (703),
    //    while automatically promoting C so C still lands Ready!
    notices.borrow_mut().clear();
    let out_err_b = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::Error {
                operation: "LoadOlderTranscriptPage".to_owned(),
                message: "sqlite busy".to_owned(),
            },
        })],
        2,
    );
    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(notices.borrow()[0].request_id, 702);
    assert!(
        matches!(
            reviewer.review_before_submit(&ui, &req_b),
            PreflightReviewOutcome::Blocked { ref reason } if reason.contains("sqlite busy")
        ),
        "failed B must converge to Blocked with error reason"
    );
    assert_eq!(
        ctrl.pending_preflights.borrow().len(),
        1,
        "queued C must stay untouched when B fails"
    );
    assert_eq!(ctrl.pending_preflights.borrow()[0].request_id, 703);

    // 4. LibraryInspector failure on the SAME thread `thr-c` MUST NOT touch `210`'s pending C!
    notices.borrow_mut().clear();
    let meta_c = out_err_b.command_read_metas[0]
        .clone()
        .expect("promoted C read meta");
    // Park C in queued state while LibraryInspector holds in_flight, then fail LibraryInspector.
    {
        let mut coord = ui.page_coordinator.borrow_mut();
        let c_req = coord
            .older_pending_dispatch
            .take()
            .expect("C pending dispatch");
        let _ = coord.push_queued_request(c_req);
        let gen_insp = coord.bump_generation(PageConsumer::LibraryInspector, PageDirection::Older);
        coord.older_in_flight = Some(ActivePageRequest {
            consumer: PageConsumer::LibraryInspector,
            host_id: None,
            thread_id: "thr-c".to_owned(),
            direction: PageDirection::Older,
            cursor_seq: 50,
            limit: 10,
            until_seq: None,
            generation: gen_insp,
        });
    }
    let out_insp = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::Error {
                operation: "LoadOlderTranscriptPage".to_owned(),
                message: "inspector io err".to_owned(),
            },
        })],
        3,
    );
    assert!(
        notices.borrow().is_empty(),
        "LibraryInspector error MUST NEVER trigger 210 PreflightRevalidateNotice"
    );
    assert_eq!(ctrl.pending_preflights.borrow().len(), 1);
    assert_eq!(ctrl.pending_preflights.borrow()[0].request_id, 703);
    assert_eq!(out_insp.commands.len(), 1);
    let promoted_c_meta = out_insp.command_read_metas[0].clone().unwrap_or(meta_c);
    assert!(
        crate::bridge::dispatch::dispatch_tracked_read_command(
            &ui,
            out_insp.commands[0].clone(),
            promoted_c_meta
        )
        .is_ok()
    );

    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                thread_id: "thr-c".to_owned(),
                items: vec![SequencedTranscriptItem {
                    item_seq: 42,
                    item: TranscriptItem::assistant("c-42", "旧文", "09:42", false),
                }],
                earliest_seq: Some(42),
                latest_seq: Some(42),
                total_items: 2,
                has_more: false,
                has_newer: false,
                payload_blobs: Vec::new(),
            }),
        })],
        4,
    );
    assert_eq!(notices.borrow().len(), 1);
    assert_eq!(notices.borrow()[0].request_id, 703);
    assert_eq!(
        reviewer.review_before_submit(&ui, &req_c),
        PreflightReviewOutcome::Ready
    );

    // 5. Remote same-cursor two concurrent preflight requests share ONE in-flight remote RPC and
    //    NEVER prune the first valid waiter!
    sent_cmds.borrow_mut().clear();
    notices.borrow_mut().clear();
    let remote_summary = RemoteThreadSummary {
        host_id: "peer-r".to_owned(),
        shared_workspace_id: "sws-r".to_owned(),
        thread_id: "rthr-1".to_owned(),
        title: "Remote".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 2,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let remote_tail = TranscriptPage {
        thread_id: "rthr-1".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 60,
            item: TranscriptItem::assistant("r-60", "远端最新", "10:00", false),
        }],
        earliest_seq: Some(60),
        latest_seq: Some(60),
        total_items: 2,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };
    ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-r".to_owned(),
        "Peer R".to_owned(),
        remote_summary,
        remote_tail,
        1,
    ));
    let rkey = WorkbenchStore::remote_draft_key("peer-r", "rthr-1");
    let rreq_1 = PreflightReviewRequest {
        request_id: 810,
        draft_key: rkey.clone(),
        draft_version: 1,
        host_id: Some("peer-r".to_owned()),
        thread_id: Some("rthr-1".to_owned()),
        annotations: vec![DraftAnnotation::new("rann-1", "r-50", 0..6, "远端", "查1")],
    };
    let rreq_2 = PreflightReviewRequest {
        request_id: 811,
        draft_key: rkey,
        draft_version: 2,
        host_id: Some("peer-r".to_owned()),
        thread_id: Some("rthr-1".to_owned()),
        annotations: vec![DraftAnnotation::new("rann-2", "r-50", 0..6, "远端", "查2")],
    };
    assert!(matches!(
        reviewer.review_before_submit(&ui, &rreq_1),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert!(matches!(
        reviewer.review_before_submit(&ui, &rreq_2),
        PreflightReviewOutcome::NeedPage { .. }
    ));
    assert_eq!(
        sent_cmds.borrow().len(),
        1,
        "same-cursor remote preflight must dispatch exactly one LoadRemoteTranscriptPage"
    );
    assert_eq!(
        ctrl.pending_preflights.borrow().len(),
        2,
        "second remote preflight MUST NOT prune the first valid waiter"
    );

    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 5,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-r".to_owned(),
                thread_id: "rthr-1".to_owned(),
                items: vec![SequencedTranscriptItem {
                    item_seq: 50,
                    item: TranscriptItem::assistant("r-50", "远端", "09:50", false),
                }],
                latest_seq: Some(60),
                thread: None,
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
            },
        })],
        5,
    );
    let notified_ids: Vec<u64> = notices.borrow().iter().map(|n| n.request_id).collect();
    assert_eq!(notified_ids, vec![810, 811]);
    assert_eq!(
        reviewer.review_before_submit(&ui, &rreq_1),
        PreflightReviewOutcome::Ready
    );
    assert_eq!(
        reviewer.review_before_submit(&ui, &rreq_2),
        PreflightReviewOutcome::Ready
    );
}

#[test]
fn wo213g_b02_sync_disconnect_backpressure_exhausted_async_disconnect_and_lagged_unblock_preflight()
{
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use workbench_core::command::{CommandSendError, SendDisposition};
    use workbench_core::control::SubscriberFrame;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_req = |req_id: u64| PreflightReviewRequest {
        request_id: req_id,
        draft_key: "thr-b02".to_owned(),
        draft_version: 1,
        host_id: None,
        thread_id: Some("thr-b02".to_owned()),
        annotations: vec![DraftAnnotation::new(
            "ann-b02",
            "old-10",
            0..6,
            "旧文",
            "查",
        )],
    };

    // (a) No command transport / synchronous Disconnected -> MUST return Blocked immediately
    //     (never NeedPage!) and allow manual retry once transport is restored.
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-b02",
            vec![TranscriptItem::assistant(
                "cur-50",
                "最新页",
                "10:00",
                false,
            )],
            Some(50),
            true,
        ));
        model.active_thread_id = Some("thr-b02".to_owned());
        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        let reviewer = ui.preflight_review.borrow().clone();

        let out = reviewer.review_before_submit(&ui, &make_req(901));
        assert!(
            matches!(out, PreflightReviewOutcome::Blocked { .. }),
            "synchronous no-transport failure must immediately return Blocked, got {out:?}"
        );
        assert!(ctrl.pending_preflights.borrow().is_empty());

        // Restore transport -> manual retry dispatches cleanly!
        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        assert!(matches!(
            reviewer.review_before_submit(&ui, &make_req(902)),
            PreflightReviewOutcome::NeedPage { .. }
        ));
        assert_eq!(ctrl.pending_preflights.borrow().len(), 1);
    }

    // (b) Backpressure 5-attempt exhaustion (zero CoreEvent) -> drains pending_preflights,
    //     notifies 208, converges to Blocked, and allows manual retry!
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-b02",
            vec![TranscriptItem::assistant(
                "cur-50",
                "最新页",
                "10:00",
                false,
            )],
            Some(50),
            true,
        ));
        model.active_thread_id = Some("thr-b02".to_owned());
        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        *ui.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        }));
        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let n_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test_208_bp", move |_, n| {
            n_cb.borrow_mut().push(n.clone());
        });
        let reviewer = ui.preflight_review.borrow().clone();

        let req = make_req(910);
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::NeedPage { .. }
        ));
        for _ in 0..8 {
            let _ = crate::bridge::dispatch::retry_backpressured_commands(&ui);
        }
        assert!(ctrl.pending_preflights.borrow().is_empty());
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].request_id, 910);
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::Blocked { .. }
        ));

        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        assert!(matches!(
            reviewer.review_before_submit(&ui, &make_req(911)),
            PreflightReviewOutcome::NeedPage { .. }
        ));
    }

    // (c) Async disconnect (zero CoreEvent) -> clears pending_preflights & notifies 208.
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-b02",
            vec![TranscriptItem::assistant(
                "cur-50",
                "最新页",
                "10:00",
                false,
            )],
            Some(50),
            true,
        ));
        model.active_thread_id = Some("thr-b02".to_owned());
        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let n_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test_208_dc", move |_, n| {
            n_cb.borrow_mut().push(n.clone());
        });
        let reviewer = ui.preflight_review.borrow().clone();

        let req = make_req(920);
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::NeedPage { .. }
        ));
        crate::bridge::dispatch::fail_all_reads_on_disconnect(&ui, "pipe broken");
        assert!(ctrl.pending_preflights.borrow().is_empty());
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].request_id, 920);
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::Blocked { .. }
        ));
    }

    // (d) SubscriberFrame::Lagged (zero Core page event) -> clears pending_preflights & notifies 208.
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-b02",
            vec![TranscriptItem::assistant(
                "cur-50",
                "最新页",
                "10:00",
                false,
            )],
            Some(50),
            true,
        ));
        model.active_thread_id = Some("thr-b02".to_owned());
        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let n_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test_208_lag", move |_, n| {
            n_cb.borrow_mut().push(n.clone());
        });
        let reviewer = ui.preflight_review.borrow().clone();

        let req = make_req(930);
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::NeedPage { .. }
        ));
        let mut drv = crate::bridge::pump::PumpDriver::new();
        let _ = drv.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 1);
        assert!(ctrl.pending_preflights.borrow().is_empty());
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].request_id, 930);
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::Blocked { .. }
        ));
    }
}

#[test]
fn wo213g_b06_secondary_span_highlight_and_chip_edit_quote_only_and_btw_preserve_primary_anchor() {
    use super::annotations::{
        commit_popover_annotation_upsert, open_popover_from_chip_click,
        open_popover_from_highlight_click,
    };

    let rt = Runtime::default();
    let _entered = rt.enter();

    let mut model = WorkbenchStore::empty_state();
    let item_a = TranscriptItem::assistant("a-msg", "left", "10:00", false);
    let item_b = TranscriptItem::assistant("b-msg", "right", "10:01", false);
    model.threads.push(make_thread(
        "thr-b06",
        vec![item_a.clone(), item_b.clone()],
        Some(1),
        false,
    ));
    model.active_thread_id = Some("thr-b06".to_owned());
    let initial_ann =
        DraftAnnotation::new("ann-cross", "a-msg", 0..4, "left\nright", "initial note")
            .with_extra_ranges(vec![AnnotationSourceSpan {
                target_item_id: "b-msg".to_owned(),
                source_start: 0,
                source_end: 5,
            }]);
    let _ = model.upsert_draft_annotation(Some("thr-b06"), initial_ann);

    let cx = make_real_dispatch_ctx(model);
    let ui = Rc::clone(&cx.store);
    let ctrl = ensure_controller(&ui);
    let rk_a = RowKey::local("thr-b06", "a-msg");
    let rk_b = RowKey::local("thr-b06", "b-msg");
    ctrl.register_test_source_map(rk_a.clone(), build_test_sourcemap_with_links("left"));
    ctrl.register_test_source_map(rk_b.clone(), build_test_sourcemap_with_links("right"));

    let host_b = MessageHostContext {
        row_key: rk_b.clone(),
        content_rev: 1,
        annotations: TextViewAnnotations::new(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::new(|_| {}),
        restore_focus: Rc::new(|| {}),
        reveal_request_id: None,
        reveal_cancelled: signal(false),
    };

    let captured_btw: Rc<RefCell<Vec<BtwSelectionPayload>>> = Rc::new(RefCell::new(Vec::new()));
    let btw_cb = Rc::clone(&captured_btw);
    cx.register_intent_handler("test_b06_btw", move |_, intent| {
        if let UiIntent::Custom {
            domain,
            action,
            payload: Some(raw),
        } = intent
            && *domain == ACTION_DOMAIN_AUXILIARY
            && action == ACTION_ENQUEUE_BTW_SELECTION
            && let Some(decoded) = BtwSelectionPayload::decode(raw)
        {
            btw_cb.borrow_mut().push(decoded);
            return true;
        }
        false
    });

    let reviewer = ui.preflight_review.borrow().clone();

    for entry_mode in ["highlight", "chip"] {
        // Open popover strictly from secondary span row `B`.
        if entry_mode == "highlight" {
            assert!(open_popover_from_highlight_click(
                &ui,
                &ctrl,
                &rk_b,
                "ann-cross",
                None
            ));
        } else {
            let live = ui
                .model
                .borrow()
                .draft_annotations_for(Some("thr-b06"))
                .iter()
                .find(|a| a.id == "ann-cross")
                .cloned()
                .expect("live cross annotation");
            open_popover_from_chip_click(&ui, &ctrl, &rk_b, &live, false, None);
        }

        let pop = ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("popover opened on B");
        assert_eq!(pop.row_key, rk_b, "popover stays mounted on clicked row B");
        assert_eq!(
            pop.primary_row_key, rk_a,
            "primary_row_key MUST remain anchored to row A ({entry_mode})"
        );

        // (a) Save modified note -> byte-exact target A (0..4) + extra B (0..5) preserved & Ready!
        let new_note = format!("edited via {entry_mode}");
        assert!(commit_popover_annotation_upsert(
            &cx,
            &ctrl,
            &pop,
            new_note.clone(),
            false
        ));
        let saved = ui
            .model
            .borrow()
            .draft_annotations_for(Some("thr-b06"))
            .iter()
            .find(|a| a.id == "ann-cross")
            .cloned()
            .expect("annotation still present");
        assert_eq!(saved.target_item_id, "a-msg");
        assert_eq!(saved.source_start, 0);
        assert_eq!(saved.source_end, 4);
        assert_eq!(
            saved.extra_ranges,
            vec![AnnotationSourceSpan {
                target_item_id: "b-msg".to_owned(),
                source_start: 0,
                source_end: 5,
            }]
        );
        assert_eq!(saved.quote, "left\nright");
        assert_eq!(saved.note, new_note);
        assert_eq!(
            reviewer.review_before_submit(
                &ui,
                &PreflightReviewRequest {
                    request_id: 950,
                    draft_key: "thr-b06".to_owned(),
                    draft_version: ui.model.borrow().draft_version_for(Some("thr-b06")),
                    host_id: None,
                    thread_id: Some("thr-b06".to_owned()),
                    annotations: vec![saved.clone()],
                }
            ),
            PreflightReviewOutcome::Ready
        );

        // (b) Re-open from B and click "Quote only (Q)" -> clears note ONLY, keeps A+B intact!
        if entry_mode == "highlight" {
            assert!(open_popover_from_highlight_click(
                &ui,
                &ctrl,
                &rk_b,
                "ann-cross",
                None
            ));
        } else {
            open_popover_from_chip_click(&ui, &ctrl, &rk_b, &saved, false, None);
        }
        let pop_q = ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("popover reopened");
        assert!(commit_popover_annotation_upsert(
            &cx,
            &ctrl,
            &pop_q,
            String::new(),
            true
        ));
        let quote_only = ui
            .model
            .borrow()
            .draft_annotations_for(Some("thr-b06"))
            .iter()
            .find(|a| a.id == "ann-cross")
            .cloned()
            .expect("quote-only annotation present");
        assert_eq!(quote_only.target_item_id, "a-msg");
        assert_eq!(quote_only.source_start, 0);
        assert_eq!(quote_only.source_end, 4);
        assert_eq!(quote_only.extra_ranges, saved.extra_ranges);
        assert_eq!(quote_only.quote, "left\nright");
        assert!(quote_only.note.is_empty());

        // (c) Re-open from B and click "/btw explain" -> payload points to primary row A (`0..4`)!
        captured_btw.borrow_mut().clear();
        if entry_mode == "highlight" {
            assert!(open_popover_from_highlight_click(
                &ui,
                &ctrl,
                &rk_b,
                "ann-cross",
                None
            ));
        } else {
            open_popover_from_chip_click(&ui, &ctrl, &rk_b, &quote_only, false, None);
        }
        let pop_btw = ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("popover reopened for btw");
        assert!(dispatch_popover_send_to_btw(
            &cx, &ctrl, &host_b, &item_b, &pop_btw
        ));
        assert_eq!(captured_btw.borrow().len(), 1);
        let btw = &captured_btw.borrow()[0];
        assert_eq!(btw.item_id, "a-msg");
        assert_eq!(btw.start_utf16, 0);
        assert_eq!(btw.end_utf16, 4);
        assert_eq!(btw.selected_text, "left\nright");
    }
}

#[test]
fn wo213g_n01_and_n03_preflight_cancel_stops_continuation_and_html_entities_align_with_sourcemap() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::store::PreflightRequestContext;
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;

    let rt = Runtime::default();
    let _entered = rt.enter();

    // N01: `ui.remove_preflight_context(req_id)` immediately clears `pending_preflights` &
    // `preflight_budgets` via `ui.preflight_cancelled` so subsequent page arrivals do NOT
    // continue paginating or emit stale revalidate notices.
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-n01",
            vec![TranscriptItem::assistant("m-50", "最新页", "10:00", false)],
            Some(50),
            true,
        ));
        model.active_thread_id = Some("thr-n01".to_owned());
        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
        let s_cb = Rc::clone(&sent_cmds);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            s_cb.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let n_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test_n01", move |_, n| {
            n_cb.borrow_mut().push(n.clone());
        });

        ui.register_preflight_context(PreflightRequestContext {
            request_id: 991,
            draft_key: "thr-n01".to_owned(),
            draft_version: 1,
            queue_item_id: None,
            annotations_fingerprint: String::new(),
        });
        let reviewer = ui.preflight_review.borrow().clone();
        let req = PreflightReviewRequest {
            request_id: 991,
            draft_key: "thr-n01".to_owned(),
            draft_version: 1,
            host_id: None,
            thread_id: Some("thr-n01".to_owned()),
            annotations: vec![DraftAnnotation::new("ann-n01", "m-10", 0..6, "更早", "查")],
        };
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::NeedPage { .. }
        ));
        assert_eq!(ctrl.pending_preflights.borrow().len(), 1);
        assert_eq!(sent_cmds.borrow().len(), 1);

        // Cancel via UiStore -> 210 immediately clears tracking!
        assert!(ui.remove_preflight_context(991).is_some());
        assert!(ctrl.pending_preflights.borrow().is_empty());
        assert!(ctrl.preflight_budgets.borrow().is_empty());

        // Older page arrives without `m-10` -> MUST NOT dispatch a second page or emit revalidate!
        let mut drv = crate::bridge::pump::PumpDriver::new();
        let _ = drv.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                    thread_id: "thr-n01".to_owned(),
                    items: vec![SequencedTranscriptItem {
                        item_seq: 40,
                        item: TranscriptItem::assistant("m-40", "中间页", "09:40", false),
                    }],
                    earliest_seq: Some(40),
                    latest_seq: Some(40),
                    total_items: 2,
                    has_more: true,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                }),
            })],
            1,
        );
        assert_eq!(
            sent_cmds.borrow().len(),
            1,
            "cancelled preflight must not continue fetching older pages"
        );
        assert!(notices.borrow().is_empty());
    }

    // N03: Raw Markdown containing HTML entities (`a &amp; b`, `&lt;`, `&#39;`, `&#x26;`) passes
    // preflight as `Ready`, while true source edits (`a | b`) still strictly return `StaleLocked`.
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-n03",
            vec![TranscriptItem::assistant(
                "m-ent",
                "a &amp; b &lt;c&gt; &#39;d&#39; &#x26; e",
                "10:00",
                false,
            )],
            Some(1),
            false,
        ));
        model.active_thread_id = Some("thr-n03".to_owned());
        let (cx, _) = make_ctx(model);
        let reviewer = cx.store.preflight_review.borrow().clone();

        // Single entity `&amp;` selected as `"&"`.
        let req_amp = PreflightReviewRequest {
            request_id: 992,
            draft_key: "thr-n03".to_owned(),
            draft_version: 1,
            host_id: None,
            thread_id: Some("thr-n03".to_owned()),
            annotations: vec![DraftAnnotation::new("ann-amp", "m-ent", 2..7, "&", "")],
        };
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &req_amp),
            PreflightReviewOutcome::Ready
        );

        // Full expression with named, decimal, and hex entities.
        let req_full = PreflightReviewRequest {
            request_id: 993,
            draft_key: "thr-n03".to_owned(),
            draft_version: 1,
            host_id: None,
            thread_id: Some("thr-n03".to_owned()),
            annotations: vec![DraftAnnotation::new(
                "ann-full",
                "m-ent",
                0..40,
                "a & b <c> 'd' & e",
                "",
            )],
        };
        assert_eq!(
            reviewer.review_before_submit(&cx.store, &req_full),
            PreflightReviewOutcome::Ready
        );

        // Mutate raw source to `a | b` -> MUST still strictly latch `StaleLocked`!
        cx.store.model.borrow_mut().threads[0].transcript[0] =
            TranscriptItem::assistant("m-ent", "a | b  ", "10:00", false);
        assert!(matches!(
            reviewer.review_before_submit(&cx.store, &req_amp),
            PreflightReviewOutcome::StaleLocked { .. }
        ));
    }
}

#[test]
fn wo213j_d06_and_d07_superseded_failed_keeps_active_preflight_and_dedup_ages_out() {
    use std::time::{Duration, Instant};

    use super::RecentFailedPageOutcome;
    use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};
    use workbench_core::command::{CommandSendError, SendDisposition};

    let rt = Runtime::default();
    let _entered = rt.enter();

    // 1. D06: when a newer cursor request for the SAME thread supersedes an older pending-dispatch
    //    request and emits `PageOutcomeKind::Failed` for the replaced old cursor, any `210`
    //    pending preflight whose own requested cursor is STILL active in `PageCoordinatorState`
    //    MUST survive intact (zero `PageLoadFailed`, zero premature `PreflightRevalidateNotice`).
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-d06",
            vec![TranscriptItem::assistant("m-40", "较新页", "10:00", false)],
            Some(40),
            true,
        ));
        model.active_thread_id = Some("thr-d06".to_owned());

        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        *ui.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        }));

        let notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
            Rc::new(RefCell::new(Vec::new()));
        let n_cb = Rc::clone(&notices);
        cx.register_preflight_revalidate_listener("test_213j_d06", move |_, n| {
            n_cb.borrow_mut().push(n.clone());
        });

        // Pre-seed an older pending-dispatch request at cursor 50 for the same thread `thr-d06`.
        ui.dispatch_load_older_for_test_seed("thr-d06", 50);

        // Now trigger preflight `NeedPage` at the thread's real cursor 40 -> parent layer
        // replaces cursor 50 with cursor 40 and synchronously broadcasts `Failed` for cursor 50!
        let reviewer = ui.preflight_review.borrow().clone();
        let req = PreflightReviewRequest {
            request_id: 21306,
            draft_key: "thr-d06".to_owned(),
            draft_version: 1,
            host_id: None,
            thread_id: Some("thr-d06".to_owned()),
            annotations: vec![DraftAnnotation::new(
                "ann-d06",
                "m-10",
                0..6,
                "更早正文",
                "核对",
            )],
        };
        assert!(matches!(
            reviewer.review_before_submit(&ui, &req),
            PreflightReviewOutcome::NeedPage { .. }
        ));
        assert_eq!(ctrl.pending_preflights.borrow().len(), 1);
        assert_eq!(
            ctrl.pending_preflights.borrow()[0].last_requested_cursor,
            Some(40)
        );

        // Explicitly fire another stale `Failed` notice for superseded cursor 50 while cursor 40
        // remains active in `PageCoordinatorState` -> cursor 40 preflight MUST stay intact!
        ui.page_outcomes.notify(
            &ui,
            &PageOutcomeNotice {
                consumer: PageConsumer::Transcript,
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-d06".to_owned(),
                direction: PageDirection::Older,
                cursor_seq: 50,
                generation: 1,
                outcome: PageOutcomeKind::Failed {
                    reason: "被更新的同会话分页请求取代".to_owned(),
                },
            },
        );
        assert_eq!(
            ctrl.pending_preflights.borrow().len(),
            1,
            "superseded cursor 50 Failed must NOT kill active cursor 40 preflight waiter"
        );
        assert!(
            notices.borrow().is_empty(),
            "no premature revalidate notice should fire while cursor 40 is still active"
        );

        // Now genuinely fail cursor 40 (drain coordinator) -> preflight fails cleanly & notifies 208.
        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        crate::bridge::dispatch::fail_all_reads_on_disconnect(&ui, "connection reset");
        assert!(ctrl.pending_preflights.borrow().is_empty());
        assert_eq!(notices.borrow().len(), 1);
        assert_eq!(notices.borrow()[0].request_id, 21306);
    }

    // 2. D07: `recent_failed_page_outcomes` ages out past the short same-frame window AND checks
    //    `(host_id, thread_id)` so a later or different-target `CoreEvent::Error` with identical
    //    message text is NEVER falsely swallowed.
    {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-d07",
            vec![TranscriptItem::assistant("m-20", "正文", "10:00", false)],
            Some(20),
            true,
        ));
        model.active_thread_id = Some("thr-d07".to_owned());
        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);

        // (a) Expired entry (> 50ms old) MUST NOT swallow a subsequent identical `CoreEvent::Error`.
        ctrl.recent_failed_page_outcomes
            .borrow_mut()
            .push_back(RecentFailedPageOutcome {
                host_id: None,
                thread_id: "thr-d07".to_owned(),
                direction: PageDirection::Older,
                reason: "same error text".to_owned(),
                recorded_at: Instant::now() - Duration::from_millis(120),
            });
        assert!(
            !ctrl.consume_failed_page_outcome_for_core_error(
                "LoadOlderTranscriptPage",
                "same error text"
            ),
            "expired failed page outcome record must NOT swallow a later same-text CoreEvent::Error"
        );
        assert!(ctrl.recent_failed_page_outcomes.borrow().is_empty());

        // (b) Fresh entry for ANOTHER remote target MUST NOT swallow `(host-a/thr-a)` error.
        ctrl.record_failed_page_outcome(
            Some("host-other".to_owned()),
            "thr-other".to_owned(),
            PageDirection::Older,
            "rpc timeout".to_owned(),
        );
        assert!(
            !ctrl.consume_failed_page_outcome_for_core_error(
                "LoadRemoteTranscriptPage(host-a/thr-a)",
                "rpc timeout"
            ),
            "failed outcome for host-other/thr-other must NOT swallow host-a/thr-a CoreEvent::Error"
        );
        // Exact matching fresh entry IS consumed once.
        assert!(ctrl.consume_failed_page_outcome_for_core_error(
            "LoadRemoteTranscriptPage(host-other/thr-other)",
            "rpc timeout"
        ));
    }
}

trait UiStoreTestSeedExt {
    fn dispatch_load_older_for_test_seed(&self, thread_id: &str, cursor_seq: i64);
}

impl UiStoreTestSeedExt for UiStore {
    fn dispatch_load_older_for_test_seed(&self, thread_id: &str, cursor_seq: i64) {
        let mut coord = self.page_coordinator.borrow_mut();
        let gen_id = coord.bump_generation(PageConsumer::Transcript, PageDirection::Older);
        coord.older_pending_dispatch = Some(ActivePageRequest {
            consumer: PageConsumer::Transcript,
            host_id: None,
            thread_id: thread_id.to_owned(),
            direction: PageDirection::Older,
            cursor_seq,
            limit: 50,
            until_seq: None,
            generation: gen_id,
        });
    }
}

#[test]
fn wo213j_d10_removed_annotation_not_resurrected_by_stale_edit_popover() {
    use super::annotations::{commit_popover_annotation_upsert, open_popover_from_highlight_click};
    use crate::contracts::DraftMutation;

    let rt = Runtime::default();
    let _entered = rt.enter();

    for quote_only in [false, true] {
        let mut model = WorkbenchStore::empty_state();
        model.threads.push(make_thread(
            "thr-d10",
            vec![TranscriptItem::assistant(
                "m-d10",
                "hello world",
                "10:00",
                false,
            )],
            Some(1),
            false,
        ));
        model.active_thread_id = Some("thr-d10".to_owned());
        let initial = DraftAnnotation::new("ann-d10", "m-d10", 0..5, "hello", "初始批注");
        let _ = model.upsert_draft_annotation(Some("thr-d10"), initial);

        let cx = make_real_dispatch_ctx(model);
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        let rk = RowKey::local("thr-d10", "m-d10");

        // 1. Open edit popover for existing annotation `ann-d10`.
        assert!(open_popover_from_highlight_click(
            &ui, &ctrl, &rk, "ann-d10", None
        ));
        let pop = ctrl
            .annotation_popover
            .borrow()
            .clone()
            .expect("edit popover open");
        assert_eq!(pop.annotation_id.as_deref(), Some("ann-d10"));
        assert!(ui.overlays.borrow().annotation_popover_open);

        // 2. Concurrently remove `ann-d10` via composer attachment chip (`RemoveAnnotation`).
        cx.dispatch(UiIntent::MutateDraft {
            target_owner: Some("thr-d10".to_owned()),
            expected_version: None,
            mutation: DraftMutation::RemoveAnnotation("ann-d10".to_owned()),
        });
        assert!(
            ui.model
                .borrow()
                .draft_annotations_for(Some("thr-d10"))
                .is_empty()
        );

        // 3. Clicking "Save note" OR "Quote only (Q)" in the stale popover MUST NOT resurrect
        //    the deleted annotation, must close the popover cleanly, and must show a warning Toast!
        assert!(
            !commit_popover_annotation_upsert(
                &cx,
                &ctrl,
                &pop,
                "尝试修改已删批注".to_owned(),
                quote_only
            ),
            "stale edit popover must refuse commit (quote_only={quote_only})"
        );
        assert!(
            ui.model
                .borrow()
                .draft_annotations_for(Some("thr-d10"))
                .is_empty(),
            "deleted annotation MUST NOT be resurrected (quote_only={quote_only})"
        );
        assert!(ctrl.annotation_popover.borrow().is_none());
        assert!(!ui.overlays.borrow().annotation_popover_open);
        let toast = ui
            .toast
            .borrow()
            .current()
            .cloned()
            .expect("warning toast explaining deleted annotation");
        assert_eq!(toast.tone, ToastTone::Warning);
        assert!(toast.message.contains("已被移除"));
    }
}

#[test]
fn wo213j_d13_prompt_rail_exits_loading_on_sync_disconnect_and_async_page_failure() {
    use workbench_core::command::SendDisposition;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_rail_thread = || {
        let mut model = WorkbenchStore::empty_state();
        let thr = make_thread(
            "thr-d13",
            vec![
                TranscriptItem::user("u-50", "最新提问", "10:05"),
                TranscriptItem::assistant("a-51", "最新回复", "10:06", false),
            ],
            Some(50),
            true,
        );
        model.prompt_anchors.insert(
            "thr-d13".to_owned(),
            vec![
                ThreadPromptAnchor {
                    item_seq: 10,
                    item_id: "u-10".to_owned(),
                    turn_index: 1,
                    prompt_preview: "早期未常驻提问".to_owned(),
                    reply_preview: None,
                    timestamp: "09:10".to_owned(),
                },
                ThreadPromptAnchor {
                    item_seq: 50,
                    item_id: "u-50".to_owned(),
                    turn_index: 2,
                    prompt_preview: "最新提问".to_owned(),
                    reply_preview: None,
                    timestamp: "10:05".to_owned(),
                },
            ],
        );
        model.threads.push(thr);
        model.active_thread_id = Some("thr-d13".to_owned());
        model
    };

    let unloaded_anchor = ThreadPromptAnchor {
        item_seq: 10,
        item_id: "u-10".to_owned(),
        turn_index: 1,
        prompt_preview: "早期未常驻提问".to_owned(),
        reply_preview: None,
        timestamp: "09:10".to_owned(),
    };

    // 1. Synchronous disconnect (no command transport): clicking an unloaded Prompt Rail anchor
    //    MUST immediately exit `LoadingTarget` via `PageOutcomeKind::Failed`!
    {
        let cx = make_real_dispatch_ctx(make_rail_thread());
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        let cx_jump = cx.clone();
        let host = PromptRailHostContext {
            viewport_width: 1440.0,
            main_width: 960.0,
            scroll_to_anchor: Rc::new(move |target, seq| {
                cx_jump.dispatch(UiIntent::SelectThread {
                    host_id: target.host_id,
                    shared_workspace_id: target.shared_workspace_id,
                    thread_id: target.thread_id,
                    target_seq: seq,
                });
            }),
        };

        assert!(dispatch_prompt_anchor_jump(
            &cx,
            &ctrl,
            &host,
            CardTargetContext::local("thr-d13"),
            &unloaded_anchor,
            false,
        ));
        let pending_after_sync_dc = ctrl.prompt_rail.borrow().pending_jump_item_id.clone();
        assert!(
            pending_after_sync_dc.is_none(),
            "sync disconnect must immediately clear pending_jump_item_id"
        );
        assert_ne!(
            resolve_prompt_anchor_tick_state(
                &unloaded_anchor,
                false,
                None,
                pending_after_sync_dc.as_deref()
            ),
            PromptAnchorTickState::LoadingTarget
        );
    }

    // 2. Live transport enters `LoadingTarget`, then async pagination failure (`Failed` notice on
    //    disconnect / backpressure exhaustion / error) immediately exits `LoadingTarget` and bumps
    //    `rail_rev`!
    {
        let cx = make_real_dispatch_ctx(make_rail_thread());
        let ui = Rc::clone(&cx.store);
        let ctrl = ensure_controller(&ui);
        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
        let cx_jump = cx.clone();
        let host = PromptRailHostContext {
            viewport_width: 1440.0,
            main_width: 960.0,
            scroll_to_anchor: Rc::new(move |target, seq| {
                cx_jump.dispatch(UiIntent::SelectThread {
                    host_id: target.host_id,
                    shared_workspace_id: target.shared_workspace_id,
                    thread_id: target.thread_id,
                    target_seq: seq,
                });
            }),
        };

        assert!(dispatch_prompt_anchor_jump(
            &cx,
            &ctrl,
            &host,
            CardTargetContext::local("thr-d13"),
            &unloaded_anchor,
            false,
        ));
        let pending_loading = ctrl.prompt_rail.borrow().pending_jump_item_id.clone();
        assert_eq!(pending_loading.as_deref(), Some("u-10"));
        assert_eq!(
            resolve_prompt_anchor_tick_state(
                &unloaded_anchor,
                false,
                None,
                pending_loading.as_deref()
            ),
            PromptAnchorTickState::LoadingTarget
        );

        let rev_before = ctrl.rail_rev.get_untracked();
        crate::bridge::dispatch::fail_all_reads_on_disconnect(&ui, "async read failed");
        let pending_after_fail = ctrl.prompt_rail.borrow().pending_jump_item_id.clone();
        assert!(
            pending_after_fail.is_none(),
            "async pagination Failed must immediately clear pending_jump_item_id"
        );
        assert!(
            ctrl.rail_rev.get_untracked() > rev_before,
            "clearing LoadingTarget on failure must bump rail_rev"
        );
        assert_ne!(
            resolve_prompt_anchor_tick_state(
                &unloaded_anchor,
                false,
                None,
                pending_after_fail.as_deref()
            ),
            PromptAnchorTickState::LoadingTarget
        );
    }
}

#[test]
fn wo213l_e03_and_f07_real_207_208_210_pump_isolated_late_error_and_late_reply() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::contracts::{DraftSubmitSource, SendDraftPayload};
    use crate::features::composer::preflight::{ComposerSubmitDecision, submit_with_preflight};
    use crate::features::composer::state::runtime_for_store as composer_runtime_for_store;
    use workbench_core::command::{CommandSendError, SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::ThinkingLevel;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let remote_summary = RemoteThreadSummary {
        host_id: "peer-e03".to_owned(),
        shared_workspace_id: "sw-e03".to_owned(),
        thread_id: "thr-e03".to_owned(),
        title: "Remote E03".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 40,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let make_remote_tail = || TranscriptPage {
        thread_id: "thr-e03".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 40,
            item: TranscriptItem::assistant("r-40", "远端最新尾页", "10:00", false),
        }],
        earliest_seq: Some(40),
        latest_seq: Some(40),
        total_items: 40,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };

    let mut model = WorkbenchStore::empty_state();
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-e03".to_owned(),
        "Peer E03".to_owned(),
        remote_summary.clone(),
        make_remote_tail(),
        1,
    ));
    let remote_draft_key = WorkbenchStore::remote_draft_key("peer-e03", "thr-e03");
    let ann = DraftAnnotation::new("ann-e03", "m-25", 0..15, "目标旧正文", "核对");
    let _ = model.upsert_draft_annotation(Some(&remote_draft_key), ann.clone());
    let draft_version = model.draft_version_for(Some(&remote_draft_key));

    // Mount REAL 207 (`transcript::install`) + 208 (`composer::install`) + 210 (`install`)!
    let cx = make_real_dispatch_ctx(model);
    crate::features::composer::install(&cx);
    let ui = Rc::clone(&cx.store);
    let extras_ctrl = ensure_controller(&ui);
    let transcript_ctrl = crate::features::transcript::stream::ensure_controller(&cx);
    let composer_rt = composer_runtime_for_store(&ui);

    let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
    let mode = Rc::new(Cell::new(0u8)); // 0 = Queued, 1 = Backpressure
    {
        let cmds_c = Rc::clone(&sent_cmds);
        let mode_c = Rc::clone(&mode);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            if mode_c.get() == 1 {
                Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                })
            } else {
                cmds_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }
        }));
    }

    let revalidate_notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
        Rc::new(RefCell::new(Vec::new()));
    let rn_c = Rc::clone(&revalidate_notices);
    cx.register_preflight_revalidate_listener("test_213l_e03_observer", move |_, n| {
        rn_c.borrow_mut().push(n.clone());
    });

    // 1. Organically produce `abandoned_remote_count("peer-e03", "thr-e03") == 1`:
    //    dispatch an older page and close remote thread while in flight, then re-open it.
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::LoadRemoteTranscriptPage {
            host_id: "peer-e03".to_owned(),
            shared_workspace_id: Some("sw-e03".to_owned()),
            thread_id: "thr-e03".to_owned(),
            before_seq: Some(50),
            after_seq: None,
            limit: 50,
        },
    )));
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::CloseRemoteThread,
    )));
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .abandoned_remote_count("peer-e03", "thr-e03"),
        1
    );
    ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-e03".to_owned(),
        "Peer E03".to_owned(),
        remote_summary,
        make_remote_tail(),
        2,
    ));
    sent_cmds.borrow_mut().clear();

    // 2. Scenario A1 (new request in `remote_pending_dispatch_pages` via Backpressure):
    //    arm 208+210 preflight, 207 tool reveal + pending_older, and 210 PromptRail LoadingTarget.
    mode.set(1);
    let payload = SendDraftPayload {
        workspace_id: "sw-e03".to_owned(),
        thread_id: Some("thr-e03".to_owned()),
        remote_host_id: Some("peer-e03".to_owned()),
        remote_shared_workspace_id: Some("sw-e03".to_owned()),
        content: "请检查目标旧正文".to_owned(),
        harness: HarnessKind::Codex,
        model_id: Some("gpt-5.3-codex".to_owned()),
        thinking_level: Some(ThinkingLevel::High),
        references: Vec::new(),
        annotations: vec![ann],
        images: Vec::new(),
        files: Vec::new(),
        request_next_prompts: false,
        draft_key: remote_draft_key.clone(),
        draft_version,
        submit_source: DraftSubmitSource::Direct,
    };
    let submit_req_id = match submit_with_preflight(&ui, &composer_rt, payload, None) {
        ComposerSubmitDecision::AwaitingPage { request_id, .. } => request_id,
        other => panic!("expected AwaitingPage from 208+210 preflight, got {other:?}"),
    };
    assert_eq!(extras_ctrl.pending_preflights.borrow().len(), 1);
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .remote_pending_dispatch_pages
            .len(),
        1
    );

    let unloaded_anchor = ThreadPromptAnchor {
        item_seq: 25,
        item_id: "u-25".to_owned(),
        turn_index: 1,
        prompt_preview: "早期远端提问".to_owned(),
        reply_preview: None,
        timestamp: "09:25".to_owned(),
    };
    let rail_host = PromptRailHostContext {
        viewport_width: 1440.0,
        main_width: 960.0,
        scroll_to_anchor: Rc::new(|_, _| {}),
    };
    assert!(dispatch_prompt_anchor_jump(
        &cx,
        &extras_ctrl,
        &rail_host,
        CardTargetContext::remote("peer-e03", Some("sw-e03".to_owned()), "thr-e03"),
        &unloaded_anchor,
        false,
    ));
    assert_eq!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .as_deref(),
        Some("u-25")
    );

    assert!(transcript_ctrl.handle_jump_tool_item(&cx, &ui, Some("thr-e03|tool-25")));
    assert!(transcript_ctrl.pagination.borrow().pending_older.is_some());
    assert!(transcript_ctrl.active_reveal.borrow().is_some());

    // Deliver late abandoned `CoreEvent::Error("LoadRemoteTranscriptPage(peer-e03/thr-e03)")`
    // through REAL `PumpDriver`! Parent reducer absorbs it against abandoned=1 without emitting
    // `PageOutcomeKind::Failed`, then runs `NotifyObservers(CoreEvent::Error)`.
    let mut drv = crate::bridge::pump::PumpDriver::new();
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::Error {
                operation: "LoadRemoteTranscriptPage(peer-e03/thr-e03)".to_owned(),
                message: "late abandoned remote error".to_owned(),
            },
        })],
        1,
    );
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .abandoned_remote_count("peer-e03", "thr-e03"),
        0
    );
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .remote_pending_dispatch_pages
            .len(),
        1
    );
    assert!(
        transcript_ctrl.pagination.borrow().pending_older.is_some(),
        "E03: isolated late remote error must NOT clear 207 pending_older"
    );
    assert!(
        transcript_ctrl.active_reveal.borrow().is_some(),
        "E03: isolated late remote error must NOT clear 207 active_reveal"
    );
    assert_eq!(
        extras_ctrl.pending_preflights.borrow().len(),
        1,
        "E03: isolated late remote error must NOT kill 210 pending preflight"
    );
    assert!(
        revalidate_notices.borrow().is_empty(),
        "E03: isolated late remote error must emit 0 PreflightRevalidateNotice"
    );
    assert_eq!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .as_deref(),
        Some("u-25"),
        "E03: isolated late remote error must NOT clear PromptRail LoadingTarget"
    );
    assert!(
        composer_rt
            .state
            .borrow()
            .pending_preflight_submits
            .contains_key(&submit_req_id),
        "E03: 208 pending preflight submit must stay intact"
    );

    // 3. Scenario A2 (F07: active Older request sitting strictly in `remote_queued_pages` behind
    //    an active Newer slot): another isolated late error MUST ALSO preserve 207, 210, and Rail!
    {
        let mut coord = ui.page_coordinator.borrow_mut();
        let older_entry = coord
            .remote_pending_dispatch_pages
            .pop_front()
            .expect("pending cursor 40");
        coord.remote_queued_pages.push_back(older_entry);
        let gen_newer = coord.bump_generation(PageConsumer::Transcript, PageDirection::Newer);
        coord.remote_pending_dispatch_pages.push_back((
            ActivePageRequest {
                consumer: PageConsumer::Transcript,
                host_id: Some("peer-e03".to_owned()),
                thread_id: "thr-e03".to_owned(),
                direction: PageDirection::Newer,
                cursor_seq: 40,
                limit: 50,
                until_seq: None,
                generation: gen_newer,
            },
            Some("sw-e03".to_owned()),
        ));
        coord.note_abandoned_remote_in_flight("peer-e03".to_owned(), "thr-e03".to_owned());
    }
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::Error {
                operation: "LoadRemoteTranscriptPage(peer-e03/thr-e03)".to_owned(),
                message: "late error while queued".to_owned(),
            },
        })],
        2,
    );
    assert!(
        transcript_ctrl.pagination.borrow().pending_older.is_some(),
        "F07: remote_queued_pages must guard 207 pending_older"
    );
    assert!(
        transcript_ctrl.active_reveal.borrow().is_some(),
        "F07: remote_queued_pages must guard 207 active_reveal"
    );
    assert_eq!(
        extras_ctrl.pending_preflights.borrow().len(),
        1,
        "F07: remote_queued_pages must guard 210 pending preflight"
    );
    assert_eq!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .as_deref(),
        Some("u-25"),
        "F07: remote_queued_pages must guard PromptRail LoadingTarget"
    );
    assert!(revalidate_notices.borrow().is_empty());

    // Restore cursor 40 into `remote_in_flight_pages` (and drop synthetic Newer slot & old
    // backpressure entry from `mode == 1`).
    {
        let mut coord = ui.page_coordinator.borrow_mut();
        coord.remote_pending_dispatch_pages.clear();
        let older_entry = coord
            .remote_queued_pages
            .pop_front()
            .expect("queued cursor 40");
        coord.remote_in_flight_pages.push_back(older_entry);
        coord.note_abandoned_remote_in_flight("peer-e03".to_owned(), "thr-e03".to_owned());
    }
    ui.pending_backpressure.borrow_mut().clear();
    mode.set(0);

    // 4. Scenario B (in-flight `before_seq=40` + abandoned=1, late abandoned success
    //    `OlderHistoryPage` 40..=49 `has_more=true` does NOT advance cursor):
    //    parent isolates it (no Landed), 210 MUST NOT decrement budget or enter `CursorStalled`,
    //    208 MUST NOT prematurely fail or send!
    let pages_loaded_before = extras_ctrl.pending_preflights.borrow()[0].pages_loaded;
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-e03".to_owned(),
                thread_id: "thr-e03".to_owned(),
                items: (40..=49)
                    .map(|s| SequencedTranscriptItem {
                        item_seq: s,
                        item: TranscriptItem::assistant(
                            format!("r-{s}"),
                            format!("旧重发页 {s}"),
                            "09:50",
                            false,
                        ),
                    })
                    .collect(),
                latest_seq: Some(49),
                thread: None,
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
            },
        })],
        3,
    );
    assert_eq!(
        ui.page_coordinator.borrow().remote_in_flight_pages.len(),
        1,
        "parent reducer must keep P_new (before_seq=40) in flight after unadvancing abandoned reply"
    );
    assert_eq!(
        extras_ctrl.pending_preflights.borrow().len(),
        1,
        "E03: late abandoned OlderHistoryPage must NOT drain 210 pending preflight into CursorStalled"
    );
    assert_eq!(
        extras_ctrl.pending_preflights.borrow()[0].pages_loaded,
        pages_loaded_before,
        "E03: late abandoned OlderHistoryPage must NOT consume preflight pagination budget"
    );
    assert!(
        extras_ctrl
            .preflight_budgets
            .borrow()
            .values()
            .all(|b| b.terminal.is_none()),
        "E03: late abandoned OlderHistoryPage must NOT latch CursorStalled terminal"
    );
    assert!(
        revalidate_notices.borrow().is_empty(),
        "E03: 210 must NOT prematurely notify 208 on isolated late OlderHistoryPage"
    );
    assert!(
        transcript_ctrl.pagination.borrow().pending_older.is_some(),
        "E03: 207 pending_older must remain armed while P_new is still in flight"
    );
    assert!(
        sent_cmds
            .borrow()
            .iter()
            .all(|c| !matches!(c, UiCommand::SendRemoteAnnotatedPrompt { .. })),
        "E03: 208 must NOT send before the real page arrives"
    );

    // 5. Real new page 20..=39 (containing `tool-25`, `m-25`, and `u-25`) arrives ->
    //    `PageOutcomeNotice::Landed` drives 207/210/PromptRail to settle cleanly and 208
    //    dispatches ONCE!
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-e03".to_owned(),
                thread_id: "thr-e03".to_owned(),
                items: vec![
                    SequencedTranscriptItem {
                        item_seq: 20,
                        item: TranscriptItem::assistant("r-20", "更早正文", "09:20", false),
                    },
                    SequencedTranscriptItem {
                        item_seq: 24,
                        item: TranscriptItem::assistant("tool-25", "工具定位目标", "09:24", false),
                    },
                    SequencedTranscriptItem {
                        item_seq: 25,
                        item: TranscriptItem::assistant("m-25", "目标旧正文", "09:25", false),
                    },
                    SequencedTranscriptItem {
                        item_seq: 26,
                        item: TranscriptItem::user("u-25", "早期远端提问", "09:25"),
                    },
                    SequencedTranscriptItem {
                        item_seq: 39,
                        item: TranscriptItem::assistant("r-39", "邻接正文", "09:39", false),
                    },
                ],
                latest_seq: Some(49),
                thread: None,
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
            },
        })],
        4,
    );
    assert!(
        ui.page_coordinator
            .borrow()
            .remote_in_flight_pages
            .is_empty()
    );
    assert!(transcript_ctrl.pagination.borrow().pending_older.is_none());
    assert!(extras_ctrl.pending_preflights.borrow().is_empty());
    assert_eq!(
        revalidate_notices.borrow().len(),
        1,
        "real P_new landing must drive 210 revalidation EXACTLY once"
    );
    assert_eq!(revalidate_notices.borrow()[0].request_id, submit_req_id);
    assert!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .is_none(),
        "real P_new landing containing u-25 must exit PromptRail LoadingTarget"
    );
    let remote_send_count = sent_cmds
        .borrow()
        .iter()
        .filter(|c| matches!(c, UiCommand::SendRemoteAnnotatedPrompt { .. }))
        .count();
    assert_eq!(
        remote_send_count, 1,
        "208 must relay SendRemoteAnnotatedPrompt EXACTLY once after real P_new lands"
    );
}

#[test]
fn g02_same_batch_isolated_error_before_partial_page_keeps_207_208_210_rail_continuation() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::contracts::{DraftSubmitSource, SendDraftPayload};
    use crate::features::composer::preflight::{ComposerSubmitDecision, submit_with_preflight};
    use crate::features::composer::state::runtime_for_store as composer_runtime_for_store;
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::ThinkingLevel;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let remote_summary = RemoteThreadSummary {
        host_id: "peer-g02".to_owned(),
        shared_workspace_id: "sw-g02".to_owned(),
        thread_id: "thr-g02".to_owned(),
        title: "Remote G02".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 40,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let make_remote_tail = || TranscriptPage {
        thread_id: "thr-g02".to_owned(),
        items: vec![SequencedTranscriptItem {
            item_seq: 40,
            item: TranscriptItem::assistant("r-40", "远端最新尾页", "10:00", false),
        }],
        earliest_seq: Some(40),
        latest_seq: Some(40),
        total_items: 40,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };

    let mut model = WorkbenchStore::empty_state();
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-g02".to_owned(),
        "Peer G02".to_owned(),
        remote_summary.clone(),
        make_remote_tail(),
        1,
    ));
    let remote_draft_key = WorkbenchStore::remote_draft_key("peer-g02", "thr-g02");
    let ann = DraftAnnotation::new(
        "ann-g02",
        "m-15",
        0.."深层目标正文".len(),
        "深层目标正文",
        "核对",
    );
    let _ = model.upsert_draft_annotation(Some(&remote_draft_key), ann.clone());
    let draft_version = model.draft_version_for(Some(&remote_draft_key));

    // Mount REAL 207 + 208 + 210 + PromptRail + PumpDriver!
    let cx = make_real_dispatch_ctx(model);
    crate::features::composer::install(&cx);
    let ui = Rc::clone(&cx.store);
    let extras_ctrl = ensure_controller(&ui);
    let transcript_ctrl = crate::features::transcript::stream::ensure_controller(&cx);
    let composer_rt = composer_runtime_for_store(&ui);

    let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let cmds_c = Rc::clone(&sent_cmds);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            cmds_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
    }

    let revalidate_notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
        Rc::new(RefCell::new(Vec::new()));
    let rn_c = Rc::clone(&revalidate_notices);
    cx.register_preflight_revalidate_listener("test_g02_observer", move |_, n| {
        rn_c.borrow_mut().push(n.clone());
    });

    // 1. Organically create abandoned_remote_count("peer-g02", "thr-g02") == 1.
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::LoadRemoteTranscriptPage {
            host_id: "peer-g02".to_owned(),
            shared_workspace_id: Some("sw-g02".to_owned()),
            thread_id: "thr-g02".to_owned(),
            before_seq: Some(50),
            after_seq: None,
            limit: 50,
        },
    )));
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::CloseRemoteThread,
    )));
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .abandoned_remote_count("peer-g02", "thr-g02"),
        1
    );
    ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-g02".to_owned(),
        "Peer G02".to_owned(),
        remote_summary,
        make_remote_tail(),
        2,
    ));
    sent_cmds.borrow_mut().clear();

    // 2. Arm 208+210 preflight (`P1(before=40)` in flight), 207 tool reveal (`tool-15`), and
    //    210 PromptRail `LoadingTarget` (`u-15`).
    let payload = SendDraftPayload {
        workspace_id: "sw-g02".to_owned(),
        thread_id: Some("thr-g02".to_owned()),
        remote_host_id: Some("peer-g02".to_owned()),
        remote_shared_workspace_id: Some("sw-g02".to_owned()),
        content: "请检查深层目标正文".to_owned(),
        harness: HarnessKind::Codex,
        model_id: Some("gpt-5.3-codex".to_owned()),
        thinking_level: Some(ThinkingLevel::High),
        references: Vec::new(),
        annotations: vec![ann],
        images: Vec::new(),
        files: Vec::new(),
        request_next_prompts: false,
        draft_key: remote_draft_key,
        draft_version,
        submit_source: DraftSubmitSource::Direct,
    };
    let submit_req_id = match submit_with_preflight(&ui, &composer_rt, payload, None) {
        ComposerSubmitDecision::AwaitingPage { request_id, .. } => request_id,
        other => panic!("expected AwaitingPage from 208+210 preflight, got {other:?}"),
    };
    assert_eq!(
        extras_ctrl.pending_preflights.borrow()[0].pages_loaded,
        1,
        "G02: initial P1(before=40) dispatch initializes pages_loaded == 1"
    );
    let unloaded_anchor = ThreadPromptAnchor {
        item_seq: 15,
        item_id: "u-15".to_owned(),
        turn_index: 1,
        prompt_preview: "深层远端提问".to_owned(),
        reply_preview: None,
        timestamp: "09:15".to_owned(),
    };
    let rail_host = PromptRailHostContext {
        viewport_width: 1440.0,
        main_width: 960.0,
        scroll_to_anchor: Rc::new(|_, _| {}),
    };
    assert!(dispatch_prompt_anchor_jump(
        &cx,
        &extras_ctrl,
        &rail_host,
        CardTargetContext::remote("peer-g02", Some("sw-g02".to_owned()), "thr-g02"),
        &unloaded_anchor,
        false,
    ));
    assert!(transcript_ctrl.handle_jump_tool_item(&cx, &ui, Some("thr-g02|tool-15")));
    sent_cmds.borrow_mut().clear();

    // 3. SINGLE `drv.process_frames` batch: `[Old Error, P1(20..=39, has_more=true)]`!
    //    Old error is isolated at reduce-time (NO NotifyObservers), P1 lands and triggers
    //    continuation `P2(before=20)` without killing 207/208/210/Rail!
    let mut drv = crate::bridge::pump::PumpDriver::new();
    let batch1 = drv.process_frames(
        &ui,
        vec![
            SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::Error {
                    operation: "LoadRemoteTranscriptPage(peer-g02/thr-g02)".to_owned(),
                    message: "old abandoned error".to_owned(),
                },
            }),
            SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::RemoteThreadResynced {
                    host_id: "peer-g02".to_owned(),
                    thread_id: "thr-g02".to_owned(),
                    items: (20..=39)
                        .map(|s| SequencedTranscriptItem {
                            item_seq: s,
                            item: TranscriptItem::assistant(
                                format!("r-{s}"),
                                format!("中段历史 {s}"),
                                "09:30",
                                false,
                            ),
                        })
                        .collect(),
                    latest_seq: Some(40),
                    thread: None,
                    pending_interactions: Vec::new(),
                    reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                },
            }),
        ],
        1,
    );
    // Execute any outcome commands via real pump exit (must NOT include duplicate P1 confirm!).
    for cmd in batch1.commands {
        let _ = crate::bridge::dispatch::dispatch_core_command(&ui, cmd);
    }

    assert!(
        revalidate_notices.borrow().is_empty(),
        "G02: isolated same-batch error MUST NOT emit failure PreflightRevalidateNotice"
    );
    assert_eq!(
        extras_ctrl.pending_preflights.borrow().len(),
        1,
        "G02: 210 pending preflight must survive same-batch isolated error + partial P1"
    );
    assert_eq!(
        extras_ctrl.pending_preflights.borrow()[0].pages_loaded,
        2,
        "G02: 210 pagination budget must advance EXACTLY once on P1 (1 -> 2)"
    );
    assert!(
        transcript_ctrl.active_reveal.borrow().is_some(),
        "G02: 207 tool reveal must NOT be cancelled by same-batch isolated error"
    );
    assert_eq!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .as_deref(),
        Some("u-15"),
        "G02: PromptRail LoadingTarget must remain active until P2 lands"
    );
    let p2_page_cmds: Vec<Option<i64>> = sent_cmds
        .borrow()
        .iter()
        .filter_map(|c| match c {
            UiCommand::LoadRemoteTranscriptPage { before_seq, .. } => Some(*before_seq),
            _ => None,
        })
        .collect();
    assert_eq!(
        p2_page_cmds,
        vec![Some(20)],
        "G01+G02: only continuation P2(before=20) may be sent (zero duplicate P1 confirm read)"
    );

    // 4. Deliver P2(10..=19) containing `tool-15`, `m-15`, `u-15` -> 210 revalidates ONCE,
    //    208 sends ONCE, 207 & PromptRail settle cleanly!
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-g02".to_owned(),
                thread_id: "thr-g02".to_owned(),
                items: vec![
                    SequencedTranscriptItem {
                        item_seq: 10,
                        item: TranscriptItem::assistant("r-10", "更早正文", "09:10", false),
                    },
                    SequencedTranscriptItem {
                        item_seq: 14,
                        item: TranscriptItem::assistant("tool-15", "工具目标", "09:14", false),
                    },
                    SequencedTranscriptItem {
                        item_seq: 15,
                        item: TranscriptItem::assistant("m-15", "深层目标正文", "09:15", false),
                    },
                    SequencedTranscriptItem {
                        item_seq: 16,
                        item: TranscriptItem::user("u-15", "深层远端提问", "09:15"),
                    },
                    SequencedTranscriptItem {
                        item_seq: 19,
                        item: TranscriptItem::assistant("r-19", "邻接正文", "09:19", false),
                    },
                ],
                latest_seq: Some(40),
                thread: None,
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
            },
        })],
        2,
    );
    assert_eq!(
        revalidate_notices.borrow().len(),
        1,
        "G02: 210 must revalidate EXACTLY once when P2 lands"
    );
    assert_eq!(revalidate_notices.borrow()[0].request_id, submit_req_id);
    assert!(extras_ctrl.pending_preflights.borrow().is_empty());
    assert!(transcript_ctrl.pagination.borrow().pending_older.is_none());
    assert!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .is_none()
    );
    let remote_send_count = sent_cmds
        .borrow()
        .iter()
        .filter(|c| matches!(c, UiCommand::SendRemoteAnnotatedPrompt { .. }))
        .count();
    assert_eq!(
        remote_send_count, 1,
        "G02: 208 must dispatch SendRemoteAnnotatedPrompt EXACTLY once"
    );
}

#[test]
fn i01_remote_cross_view_non_adjacent_old_success_isolated_and_target_seq60_reachable() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::contracts::{DraftSubmitSource, SendDraftPayload};
    use crate::features::composer::preflight::{ComposerSubmitDecision, submit_with_preflight};
    use crate::features::composer::state::runtime_for_store as composer_runtime_for_store;
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::ThinkingLevel;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_seq_item = |s: i64| -> SequencedTranscriptItem {
        let item = match s {
            59 => TranscriptItem::assistant("tool-60", "工具目标 60", "09:59", false),
            60 => TranscriptItem::assistant("m-60", "深层目标批注正文", "10:00", false),
            61 => TranscriptItem::user("u-60", "深层远端提问 60", "10:00"),
            _ => {
                TranscriptItem::assistant(format!("r-{s}"), format!("远端历史 {s}"), "09:00", false)
            }
        };
        SequencedTranscriptItem { item_seq: s, item }
    };
    let make_range = |start: i64, end: i64| -> Vec<SequencedTranscriptItem> {
        (start..=end).map(make_seq_item).collect()
    };

    let remote_summary = RemoteThreadSummary {
        host_id: "peer-i01".to_owned(),
        shared_workspace_id: "sw-i01".to_owned(),
        thread_id: "thr-i01".to_owned(),
        title: "Remote I01".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: 160,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let make_remote_tail = || TranscriptPage {
        thread_id: "thr-i01".to_owned(),
        items: make_range(121, 160),
        earliest_seq: Some(121),
        latest_seq: Some(160),
        total_items: 160,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };

    let mut model = WorkbenchStore::empty_state();
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-i01".to_owned(),
        "Peer I01".to_owned(),
        remote_summary.clone(),
        make_remote_tail(),
        1,
    ));
    let remote_draft_key = WorkbenchStore::remote_draft_key("peer-i01", "thr-i01");
    let ann = DraftAnnotation::new(
        "ann-i01",
        "m-60",
        0.."深层目标批注正文".len(),
        "深层目标批注正文",
        "核对 60",
    );
    let _ = model.upsert_draft_annotation(Some(&remote_draft_key), ann.clone());
    let draft_version = model.draft_version_for(Some(&remote_draft_key));

    // Mount REAL 207 + 208 + 210 + PromptRail + PumpDriver!
    let cx = make_real_dispatch_ctx(model);
    crate::features::composer::install(&cx);
    let ui = Rc::clone(&cx.store);
    let extras_ctrl = ensure_controller(&ui);
    let transcript_ctrl = crate::features::transcript::stream::ensure_controller(&cx);
    let composer_rt = composer_runtime_for_store(&ui);

    let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let cmds_c = Rc::clone(&sent_cmds);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            cmds_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
    }

    let revalidate_notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
        Rc::new(RefCell::new(Vec::new()));
    let rn_c = Rc::clone(&revalidate_notices);
    cx.register_preflight_revalidate_listener("test_i01_observer", move |_, n| {
        rn_c.borrow_mut().push(n.clone());
    });

    // 1. Organically produce `abandoned_remote_count == 1` from an old view requesting `before_seq = 41`.
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::LoadRemoteTranscriptPage {
            host_id: "peer-i01".to_owned(),
            shared_workspace_id: Some("sw-i01".to_owned()),
            thread_id: "thr-i01".to_owned(),
            before_seq: Some(41),
            after_seq: None,
            limit: 40,
        },
    )));
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::CloseRemoteThread,
    )));
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .abandoned_remote_count("peer-i01", "thr-i01"),
        1
    );

    // Reopen tail `121..=160` (`total_items = 160, has_more = true`).
    ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-i01".to_owned(),
        "Peer I01".to_owned(),
        remote_summary.clone(),
        make_remote_tail(),
        2,
    ));
    sent_cmds.borrow_mut().clear();

    // 2. Arm 208+210 preflight (`P1(before=121)`), PromptRail jump (`u-60`), and 207 tool reveal (`tool-60`).
    let payload = SendDraftPayload {
        workspace_id: "sw-i01".to_owned(),
        thread_id: Some("thr-i01".to_owned()),
        remote_host_id: Some("peer-i01".to_owned()),
        remote_shared_workspace_id: Some("sw-i01".to_owned()),
        content: "核对 seq=60 目标正文".to_owned(),
        harness: HarnessKind::Codex,
        model_id: Some("gpt-5.3-codex".to_owned()),
        thinking_level: Some(ThinkingLevel::High),
        references: Vec::new(),
        annotations: vec![ann],
        images: Vec::new(),
        files: Vec::new(),
        request_next_prompts: false,
        draft_key: remote_draft_key,
        draft_version,
        submit_source: DraftSubmitSource::Direct,
    };
    let submit_req_id = match submit_with_preflight(&ui, &composer_rt, payload, None) {
        ComposerSubmitDecision::AwaitingPage { request_id, .. } => request_id,
        other => panic!("I01: expected AwaitingPage from 208+210 preflight, got {other:?}"),
    };
    let unloaded_anchor = ThreadPromptAnchor {
        item_seq: 61,
        item_id: "u-60".to_owned(),
        turn_index: 1,
        prompt_preview: "深层远端提问 60".to_owned(),
        reply_preview: None,
        timestamp: "10:00".to_owned(),
    };
    let rail_host = PromptRailHostContext {
        viewport_width: 1440.0,
        main_width: 960.0,
        scroll_to_anchor: Rc::new(|_, _| {}),
    };
    assert!(dispatch_prompt_anchor_jump(
        &cx,
        &extras_ctrl,
        &rail_host,
        CardTargetContext::remote("peer-i01", Some("sw-i01".to_owned()), "thr-i01"),
        &unloaded_anchor,
        false,
    ));
    assert!(transcript_ctrl.handle_jump_tool_item(&cx, &ui, Some("thr-i01|tool-60")));
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .peek_remote_in_flight("peer-i01", "thr-i01")
            .map(|(r, _)| r.cursor_seq),
        Some(121)
    );
    sent_cmds.borrow_mut().clear();

    // 3. Old cross-view reply arrives FIRST as Core's cumulative set `[1..=40, 121..=160]` with
    //    `has_more = false`: MUST be isolated BEFORE mutating `ui.model`!
    let mut drv = crate::bridge::pump::PumpDriver::new();
    let mut old_cumulative = make_range(1, 40);
    old_cumulative.extend(make_range(121, 160));
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-i01".to_owned(),
                thread_id: "thr-i01".to_owned(),
                items: old_cumulative,
                latest_seq: Some(160),
                thread: Some(remote_summary.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
            },
        })],
        1,
    );
    assert!(
        ui.page_coordinator.borrow().last_page_event_isolated,
        "I01: non-adjacent old cumulative page [1..=40, 121..=160] must be isolated"
    );
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .peek_remote_in_flight("peer-i01", "thr-i01")
            .map(|(r, _)| r.cursor_seq),
        Some(121),
        "I01: P1(before=121) must NOT be settled by non-adjacent old page"
    );
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(
            active.thread.earliest_loaded_seq,
            Some(121),
            "I01: earliest_loaded_seq must stay Some(121), NEVER corrupted to Some(1)"
        );
        assert!(
            active.thread.has_older_history,
            "I01: has_older_history must stay true, NEVER corrupted to false"
        );
    }
    assert!(
        revalidate_notices.borrow().is_empty(),
        "I01: 210 must emit 0 NoMoreHistory notices on isolated old page"
    );
    assert_eq!(extras_ctrl.pending_preflights.borrow().len(), 1);
    assert_eq!(extras_ctrl.pending_preflights.borrow()[0].pages_loaded, 1);
    assert!(transcript_ctrl.active_reveal.borrow().is_some());
    assert_eq!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .as_deref(),
        Some("u-60")
    );
    assert!(
        sent_cmds.borrow().is_empty(),
        "I01: isolated old page must trigger 0 commands"
    );

    // 4. Real P1 cumulative reply `[1..=40, 81..=120, 121..=160], has_more = true` arrives:
    //    shielded `1..=40` MUST be filtered out so `earliest_loaded_seq == Some(81)` and `P2(before=81)` dispatches!
    let mut p1_cumulative = make_range(1, 40);
    p1_cumulative.extend(make_range(81, 160));
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-i01".to_owned(),
                thread_id: "thr-i01".to_owned(),
                items: p1_cumulative,
                latest_seq: Some(160),
                thread: Some(remote_summary.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
            },
        })],
        2,
    );
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(
            active.thread.earliest_loaded_seq,
            Some(81),
            "I01: shielded 1..=40 must stay hidden so earliest_loaded_seq advances cleanly to Some(81)"
        );
        assert!(active.thread.has_older_history);
    }
    assert!(revalidate_notices.borrow().is_empty());
    assert_eq!(extras_ctrl.pending_preflights.borrow()[0].pages_loaded, 2);
    let p2_cursors: Vec<Option<i64>> = sent_cmds
        .borrow()
        .iter()
        .filter_map(|c| match c {
            UiCommand::LoadRemoteTranscriptPage { before_seq, .. } => Some(*before_seq),
            _ => None,
        })
        .collect();
    assert_eq!(
        p2_cursors,
        vec![Some(81)],
        "I01: must automatically request continuation P2(before_seq = 81)"
    );

    // 5. Real P2 cumulative reply `[1..=40, 41..=80 (with seq=60 target), 81..=120, 121..=160]` arrives:
    //    target `seq=60` is located, 210 revalidates ONCE, 208 sends ONCE, 207 & Rail settle cleanly!
    let p2_cumulative = make_range(1, 160);
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-i01".to_owned(),
                thread_id: "thr-i01".to_owned(),
                items: p2_cumulative,
                latest_seq: Some(160),
                thread: Some(remote_summary.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
            },
        })],
        3,
    );
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(
            active.thread.earliest_loaded_seq,
            Some(41),
            "I01: 1..=40 remains shielded until before_seq=41 is requested"
        );
        assert!(active.thread.has_older_history);
    }
    assert_eq!(
        revalidate_notices.borrow().len(),
        1,
        "I01: 210 must revalidate EXACTLY once when seq=60 lands"
    );
    assert_eq!(revalidate_notices.borrow()[0].request_id, submit_req_id);
    assert!(extras_ctrl.pending_preflights.borrow().is_empty());
    assert!(transcript_ctrl.pagination.borrow().pending_older.is_none());
    assert!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .is_none()
    );
    let remote_send_count = sent_cmds
        .borrow()
        .iter()
        .filter(|c| matches!(c, UiCommand::SendRemoteAnnotatedPrompt { .. }))
        .count();
    assert_eq!(
        remote_send_count, 1,
        "I01: 208 must send SendRemoteAnnotatedPrompt EXACTLY once"
    );

    // 6. Requesting `before_seq = 41` now unblocks adjacent `1..=40` cleanly!
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::LoadRemoteTranscriptPage {
            host_id: "peer-i01".to_owned(),
            shared_workspace_id: Some("sw-i01".to_owned()),
            thread_id: "thr-i01".to_owned(),
            before_seq: Some(41),
            after_seq: None,
            limit: 40,
        },
    )));
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-i01".to_owned(),
                thread_id: "thr-i01".to_owned(),
                items: make_range(1, 160),
                latest_seq: Some(160),
                thread: Some(remote_summary),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
            },
        })],
        4,
    );
    let model = ui.model.borrow();
    let active = model
        .active_remote_thread
        .as_ref()
        .expect("active remote thread present");
    assert_eq!(active.thread.earliest_loaded_seq, Some(1));
    assert!(!active.thread.has_older_history);
}

#[test]
fn k01_remote_non_paginated_reconnected_and_lagged_resync_preserve_isolated_gap_and_reach_seq60() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::contracts::{DraftSubmitSource, SendDraftPayload};
    use crate::features::composer::preflight::{ComposerSubmitDecision, submit_with_preflight};
    use crate::features::composer::state::runtime_for_store as composer_runtime_for_store;
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::ThinkingLevel;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let make_seq_item = |s: i64| -> SequencedTranscriptItem {
        let item = match s {
            59 => TranscriptItem::assistant("tool-60", "工具目标 60", "09:59", false),
            60 => TranscriptItem::assistant("m-60", "深层目标批注正文", "10:00", false),
            61 => TranscriptItem::user("u-60", "深层远端提问 60", "10:00"),
            161 => TranscriptItem::assistant("r-161", "重连补快照新尾消息 161", "10:01", false),
            162 => TranscriptItem::assistant("r-162", "重连补快照新尾消息 162", "10:02", false),
            _ => {
                TranscriptItem::assistant(format!("r-{s}"), format!("远端历史 {s}"), "09:00", false)
            }
        };
        SequencedTranscriptItem { item_seq: s, item }
    };
    let make_range = |start: i64, end: i64| -> Vec<SequencedTranscriptItem> {
        (start..=end).map(make_seq_item).collect()
    };

    let make_summary = |total: usize| RemoteThreadSummary {
        host_id: "peer-k01".to_owned(),
        shared_workspace_id: "sw-k01".to_owned(),
        thread_id: "thr-k01".to_owned(),
        title: "Remote K01".to_owned(),
        harness: HarnessKind::Codex,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".to_owned(),
        updated_at_ms: 1_700_000_000_000,
        total_transcript_items: total,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        pending_interaction_count: 0,
    };
    let remote_summary = make_summary(160);
    let remote_summary_162 = make_summary(162);
    let make_remote_tail = || TranscriptPage {
        thread_id: "thr-k01".to_owned(),
        items: make_range(121, 160),
        earliest_seq: Some(121),
        latest_seq: Some(160),
        total_items: 160,
        has_more: true,
        has_newer: false,
        payload_blobs: Vec::new(),
    };

    let mut model = WorkbenchStore::empty_state();
    model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-k01".to_owned(),
        "Peer K01".to_owned(),
        remote_summary.clone(),
        make_remote_tail(),
        1,
    ));
    let remote_draft_key = WorkbenchStore::remote_draft_key("peer-k01", "thr-k01");
    let ann = DraftAnnotation::new(
        "ann-k01",
        "m-60",
        0.."深层目标批注正文".len(),
        "深层目标批注正文",
        "核对 K01 60",
    );
    let _ = model.upsert_draft_annotation(Some(&remote_draft_key), ann.clone());
    let draft_version = model.draft_version_for(Some(&remote_draft_key));

    let cx = make_real_dispatch_ctx(model);
    crate::features::composer::install(&cx);
    let ui = Rc::clone(&cx.store);
    let extras_ctrl = ensure_controller(&ui);
    let transcript_ctrl = crate::features::transcript::stream::ensure_controller(&cx);
    let composer_rt = composer_runtime_for_store(&ui);

    let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let cmds_c = Rc::clone(&sent_cmds);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            cmds_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
    }

    let observed_resync_seqs: Rc<RefCell<Vec<Vec<i64>>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let obs_c = Rc::clone(&observed_resync_seqs);
        cx.register_event_observer("test_k01_raw_observer", move |_, ev| {
            if let CoreEvent::RemoteThreadResynced { items, .. } = ev {
                obs_c
                    .borrow_mut()
                    .push(items.iter().map(|i| i.item_seq).collect());
            }
        });
    }

    let revalidate_notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
        Rc::new(RefCell::new(Vec::new()));
    {
        let rn_c = Rc::clone(&revalidate_notices);
        cx.register_preflight_revalidate_listener("test_k01_revalidate", move |_, n| {
            rn_c.borrow_mut().push(n.clone());
        });
    }

    // 1. Produce `abandoned_remote_count == 1` from an old view requesting `before_seq = 41`.
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::LoadRemoteTranscriptPage {
            host_id: "peer-k01".to_owned(),
            shared_workspace_id: Some("sw-k01".to_owned()),
            thread_id: "thr-k01".to_owned(),
            before_seq: Some(41),
            after_seq: None,
            limit: 40,
        },
    )));
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::CloseRemoteThread,
    )));
    ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-k01".to_owned(),
        "Peer K01".to_owned(),
        remote_summary.clone(),
        make_remote_tail(),
        2,
    ));
    sent_cmds.borrow_mut().clear();

    // 2. Arm 208+210 preflight (`P1(before=121)`), PromptRail jump (`u-60`), and 207 reveal (`tool-60`).
    let payload = SendDraftPayload {
        workspace_id: "sw-k01".to_owned(),
        thread_id: Some("thr-k01".to_owned()),
        remote_host_id: Some("peer-k01".to_owned()),
        remote_shared_workspace_id: Some("sw-k01".to_owned()),
        content: "K01 核对 seq=60".to_owned(),
        harness: HarnessKind::Codex,
        model_id: Some("gpt-5.3-codex".to_owned()),
        thinking_level: Some(ThinkingLevel::High),
        references: Vec::new(),
        annotations: vec![ann],
        images: Vec::new(),
        files: Vec::new(),
        request_next_prompts: false,
        draft_key: remote_draft_key,
        draft_version,
        submit_source: DraftSubmitSource::Direct,
    };
    let submit_req_id = match submit_with_preflight(&ui, &composer_rt, payload, None) {
        ComposerSubmitDecision::AwaitingPage { request_id, .. } => request_id,
        other => panic!("K01: expected AwaitingPage from 208+210 preflight, got {other:?}"),
    };
    let unloaded_anchor = ThreadPromptAnchor {
        item_seq: 61,
        item_id: "u-60".to_owned(),
        turn_index: 1,
        prompt_preview: "深层远端提问 60".to_owned(),
        reply_preview: None,
        timestamp: "10:00".to_owned(),
    };
    let rail_host = PromptRailHostContext {
        viewport_width: 1440.0,
        main_width: 960.0,
        scroll_to_anchor: Rc::new(|_, _| {}),
    };
    assert!(dispatch_prompt_anchor_jump(
        &cx,
        &extras_ctrl,
        &rail_host,
        CardTargetContext::remote("peer-k01", Some("sw-k01".to_owned()), "thr-k01"),
        &unloaded_anchor,
        false,
    ));
    assert!(transcript_ctrl.handle_jump_tool_item(&cx, &ui, Some("thr-k01|tool-60")));
    sent_cmds.borrow_mut().clear();

    // 3. Isolate old cross-view cumulative reply `[1..=40, 121..=160]`.
    let mut drv = crate::bridge::pump::PumpDriver::new();
    let mut old_cumulative = make_range(1, 40);
    old_cumulative.extend(make_range(121, 160));
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 1,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-k01".to_owned(),
                thread_id: "thr-k01".to_owned(),
                items: old_cumulative.clone(),
                latest_seq: Some(160),
                thread: Some(remote_summary.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
            },
        })],
        1,
    );
    assert!(ui.page_coordinator.borrow().last_page_event_isolated);
    assert!(observed_resync_seqs.borrow().is_empty());

    // 4. K01-A: Non-paginated `RemoteResyncReason::Reconnected` carries Core's cumulative cache
    //    `[1..=40, 121..=160]` BEFORE true P1 returns: MUST keep `1..=40` shielded in BOTH model
    //    and observer payload, keep `earliest_loaded_seq == Some(121)`, `has_older_history == true`,
    //    and leave `P1(before=121)` slot intact!
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 2,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-k01".to_owned(),
                thread_id: "thr-k01".to_owned(),
                items: old_cumulative,
                latest_seq: Some(160),
                thread: Some(remote_summary.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::Reconnected,
            },
        })],
        2,
    );
    assert_eq!(observed_resync_seqs.borrow().len(), 1);
    assert!(
        observed_resync_seqs.borrow()[0].iter().all(|&s| s >= 121),
        "K01: Reconnected observer payload must NOT leak isolated 1..=40"
    );
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(active.thread.earliest_loaded_seq, Some(121));
        assert!(active.thread.has_older_history);
        assert!(active.items_by_seq.keys().all(|&s| s >= 121));
    }
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .peek_remote_in_flight("peer-k01", "thr-k01")
            .map(|(r, _)| r.cursor_seq),
        Some(121),
        "K01: Reconnected resync must NOT disturb in-flight P1(before=121)"
    );

    // 5. K01-B: Non-paginated `RemoteResyncReason::Lagged { missed_from_seq: 161 }` carries
    //    `[1..=40, 121..=162]` (both old isolated 1..=40 AND new tail items 161, 162):
    //    MUST apply 161 & 162 cleanly while STILL keeping 1..=40 shielded from model & observer!
    let mut lagged_cumulative = make_range(1, 40);
    lagged_cumulative.extend(make_range(121, 162));
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 3,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-k01".to_owned(),
                thread_id: "thr-k01".to_owned(),
                items: lagged_cumulative,
                latest_seq: Some(162),
                thread: Some(remote_summary_162.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::Lagged {
                    missed_from_seq: 161,
                },
            },
        })],
        3,
    );
    assert_eq!(observed_resync_seqs.borrow().len(), 2);
    assert!(
        observed_resync_seqs.borrow()[1].iter().all(|&s| s >= 121),
        "K01: Lagged resync observer payload must NOT leak isolated 1..=40"
    );
    assert!(observed_resync_seqs.borrow()[1].contains(&161));
    assert!(observed_resync_seqs.borrow()[1].contains(&162));
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(active.thread.earliest_loaded_seq, Some(121));
        assert_eq!(active.thread.latest_loaded_seq, Some(162));
        assert!(active.items_by_seq.contains_key(&161));
        assert!(active.items_by_seq.contains_key(&162));
        assert!(active.thread.has_older_history);
    }
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .peek_remote_in_flight("peer-k01", "thr-k01")
            .map(|(r, _)| r.cursor_seq),
        Some(121)
    );
    assert!(revalidate_notices.borrow().is_empty());

    // 6. Real P1 (`81..=120` in cumulative `[1..=40, 81..=162]`) arrives -> earliest advances to 81
    //    and continuation `P2(before=81)` dispatches automatically!
    let mut p1_cumulative = make_range(1, 40);
    p1_cumulative.extend(make_range(81, 162));
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 4,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-k01".to_owned(),
                thread_id: "thr-k01".to_owned(),
                items: p1_cumulative,
                latest_seq: Some(162),
                thread: Some(remote_summary_162.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
            },
        })],
        4,
    );
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(active.thread.earliest_loaded_seq, Some(81));
        assert!(active.thread.has_older_history);
    }
    let p2_cursors: Vec<Option<i64>> = sent_cmds
        .borrow()
        .iter()
        .filter_map(|c| match c {
            UiCommand::LoadRemoteTranscriptPage { before_seq, .. } => Some(*before_seq),
            _ => None,
        })
        .collect();
    assert_eq!(p2_cursors, vec![Some(81)]);

    // 7. Real P2 (`41..=80` in cumulative `1..=162`) arrives -> seq=60 hits, 210 revalidates ONCE,
    //    208 dispatches `SendRemoteAnnotatedPrompt` ONCE, and 207/Rail settle cleanly!
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 5,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-k01".to_owned(),
                thread_id: "thr-k01".to_owned(),
                items: make_range(1, 162),
                latest_seq: Some(162),
                thread: Some(remote_summary_162.clone()),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
            },
        })],
        5,
    );
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(active.thread.earliest_loaded_seq, Some(41));
        assert!(active.thread.has_older_history);
    }
    assert_eq!(revalidate_notices.borrow().len(), 1);
    assert_eq!(revalidate_notices.borrow()[0].request_id, submit_req_id);
    assert!(extras_ctrl.pending_preflights.borrow().is_empty());
    assert!(transcript_ctrl.pagination.borrow().pending_older.is_none());
    assert!(
        extras_ctrl
            .prompt_rail
            .borrow()
            .pending_jump_item_id
            .is_none()
    );
    let remote_send_count = sent_cmds
        .borrow()
        .iter()
        .filter(|c| matches!(c, UiCommand::SendRemoteAnnotatedPrompt { .. }))
        .count();
    assert_eq!(
        remote_send_count, 1,
        "K01: 208 must dispatch SendRemoteAnnotatedPrompt EXACTLY once"
    );

    // 8. P2-4: Directly verify a non-paginated `Reconnected` bridging an UNFILLED gap (`41..=120`)
    //    on a fresh isolated window (`earliest_loaded_seq == Some(121)`, `1..=40` still isolated):
    //    receiving `1..=162` contiguously unblocks `1..=40`, jumps `earliest_loaded_seq` from
    //    `Some(121)` -> `Some(1)`, reaches `items_by_seq.len() == 162`, and empties the shield!
    ui.model.borrow_mut().active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
        "peer-k01".to_owned(),
        "Peer K01".to_owned(),
        remote_summary.clone(),
        make_remote_tail(),
        3,
    ));
    ui.page_coordinator
        .borrow_mut()
        .record_isolated_remote_history_seqs(
            "peer-k01",
            "thr-k01",
            &(1..=40).collect::<Vec<i64>>(),
        );
    {
        let model = ui.model.borrow();
        let active = model
            .active_remote_thread
            .as_ref()
            .expect("active remote thread present");
        assert_eq!(active.thread.earliest_loaded_seq, Some(121));
        assert_eq!(active.items_by_seq.len(), 40);
    }
    assert_eq!(
        ui.page_coordinator
            .borrow()
            .isolated_remote_history_seqs_for("peer-k01", "thr-k01")
            .len(),
        40
    );
    let _ = drv.process_frames(
        &ui,
        vec![SubscriberFrame::Event(SequencedEvent {
            seq: 6,
            event: CoreEvent::RemoteThreadResynced {
                host_id: "peer-k01".to_owned(),
                thread_id: "thr-k01".to_owned(),
                items: make_range(1, 162),
                latest_seq: Some(162),
                thread: Some(remote_summary_162),
                pending_interactions: Vec::new(),
                reason: RemoteResyncReason::Reconnected,
            },
        })],
        6,
    );
    let model = ui.model.borrow();
    let active = model
        .active_remote_thread
        .as_ref()
        .expect("active remote thread present");
    assert_eq!(
        active.thread.earliest_loaded_seq,
        Some(1),
        "K01(P2-4): non-paginated Reconnected filling gap 41..=120 must jump earliest from 121 -> 1"
    );
    assert_eq!(
        active.items_by_seq.len(),
        162,
        "K01(P2-4): all 162 items must be present after gap-bridging Reconnected"
    );
    assert!(
        ui.page_coordinator
            .borrow()
            .isolated_remote_history_seqs_for("peer-k01", "thr-k01")
            .is_empty(),
        "K01(P2-4): isolated shield must be emptied once gap 41..=120 is contiguously bridged"
    );
}

#[test]
fn m01_non_paginated_reconnected_and_lagged_prefill_allows_real_p2_to_settle_and_reach_seq20() {
    let _prefs_guard = LocalPrefsTestGuard::acquire();
    use crate::contracts::{DraftSubmitSource, SendDraftPayload};
    use crate::features::composer::preflight::{ComposerSubmitDecision, submit_with_preflight};
    use crate::features::composer::state::runtime_for_store as composer_runtime_for_store;
    use workbench_core::command::{SendDisposition, SequencedEvent};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::model::ThinkingLevel;

    let rt = Runtime::default();
    let _entered = rt.enter();

    let pump_frames = |drv: &mut crate::bridge::pump::PumpDriver,
                       ui: &UiStore,
                       frames: Vec<SubscriberFrame<SequencedEvent>>,
                       now_ms: u64| {
        let out = drv.process_frames(ui, frames, now_ms);
        for cmd in out.commands {
            let _ = crate::bridge::dispatch::dispatch_core_command(ui, cmd);
        }
    };

    for with_207_reveal in [true, false] {
        for use_lagged in [false, true] {
            let make_seq_item = |s: i64| -> SequencedTranscriptItem {
                let item = match s {
                    19 => TranscriptItem::assistant("tool-20", "深层工具目标 20", "09:19", false),
                    20 => TranscriptItem::assistant("m-20", "深层目标批注正文 20", "09:20", false),
                    21 => TranscriptItem::user("u-20", "深层远端提问 20", "09:20"),
                    161 => {
                        TranscriptItem::assistant("r-161", "断流补快照尾消息 161", "10:01", false)
                    }
                    162 => {
                        TranscriptItem::assistant("r-162", "断流补快照尾消息 162", "10:02", false)
                    }
                    _ => TranscriptItem::assistant(
                        format!("r-{s}"),
                        format!("远端历史 {s}"),
                        "09:00",
                        false,
                    ),
                };
                SequencedTranscriptItem { item_seq: s, item }
            };
            let make_range = |start: i64, end: i64| -> Vec<SequencedTranscriptItem> {
                (start..=end).map(make_seq_item).collect()
            };

            let make_summary = |total: usize| RemoteThreadSummary {
                host_id: "peer-m01".to_owned(),
                shared_workspace_id: "sw-m01".to_owned(),
                thread_id: "thr-m01".to_owned(),
                title: "Remote M01".to_owned(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                state: ThreadRunState::Idle,
                updated_label: "刚刚".to_owned(),
                updated_at_ms: 1_700_000_000_000,
                total_transcript_items: total,
                parent_thread_id: None,
                delegation_request_id: None,
                delegation_phase: None,
                pending_interaction_count: 0,
            };
            let total_after_non_page = if use_lagged { 162usize } else { 160usize };
            let max_seq_after_non_page = if use_lagged { 162i64 } else { 160i64 };
            let summary_160 = make_summary(160);
            let summary_after = make_summary(total_after_non_page);
            let make_remote_tail = || TranscriptPage {
                thread_id: "thr-m01".to_owned(),
                items: make_range(121, 160),
                earliest_seq: Some(121),
                latest_seq: Some(160),
                total_items: 160,
                has_more: true,
                has_newer: false,
                payload_blobs: Vec::new(),
            };

            let mut model = WorkbenchStore::empty_state();
            model.active_remote_thread = Some(ActiveRemoteThreadState::from_opened(
                "peer-m01".to_owned(),
                "Peer M01".to_owned(),
                summary_160.clone(),
                make_remote_tail(),
                1,
            ));
            let remote_draft_key = WorkbenchStore::remote_draft_key("peer-m01", "thr-m01");
            let ann = DraftAnnotation::new(
                "ann-m01",
                "m-20",
                0.."深层目标批注正文 20".len(),
                "深层目标批注正文 20",
                "核对 M01 20",
            );
            let _ = model.upsert_draft_annotation(Some(&remote_draft_key), ann.clone());
            let draft_version = model.draft_version_for(Some(&remote_draft_key));

            let cx = make_real_dispatch_ctx(model);
            crate::features::composer::install(&cx);
            let ui = Rc::clone(&cx.store);
            let extras_ctrl = ensure_controller(&ui);
            let transcript_ctrl = crate::features::transcript::stream::ensure_controller(&cx);
            let composer_rt = composer_runtime_for_store(&ui);

            let sent_cmds: Rc<RefCell<Vec<UiCommand>>> = Rc::new(RefCell::new(Vec::new()));
            {
                let cmds_c = Rc::clone(&sent_cmds);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    cmds_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }));
            }

            let revalidate_notices: Rc<RefCell<Vec<PreflightRevalidateNotice>>> =
                Rc::new(RefCell::new(Vec::new()));
            {
                let rn_c = Rc::clone(&revalidate_notices);
                cx.register_preflight_revalidate_listener("test_m01_revalidate", move |_, n| {
                    rn_c.borrow_mut().push(n.clone());
                });
            }

            // 1. Old view requests `before_seq = 81` and closes (`abandoned_remote_count == 1`),
            //    then reopens same H/T with tail `121..=160`.
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::LoadRemoteTranscriptPage {
                    host_id: "peer-m01".to_owned(),
                    shared_workspace_id: Some("sw-m01".to_owned()),
                    thread_id: "thr-m01".to_owned(),
                    before_seq: Some(81),
                    after_seq: None,
                    limit: 40,
                },
            )));
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::CloseRemoteThread,
            )));
            ui.model.borrow_mut().active_remote_thread =
                Some(ActiveRemoteThreadState::from_opened(
                    "peer-m01".to_owned(),
                    "Peer M01".to_owned(),
                    summary_160.clone(),
                    make_remote_tail(),
                    2,
                ));
            sent_cmds.borrow_mut().clear();

            // 2. Arm 208+210 preflight (target `m-20` -> dispatches `P1(before=121)`), Rail
            //    (`u-20`), and optionally 207 (`tool-20`) to cover both pre-queued single-flight
            //    promotion (`with_207_reveal = true`) and pure 210 continuation (`false`).
            let payload = SendDraftPayload {
                workspace_id: "sw-m01".to_owned(),
                thread_id: Some("thr-m01".to_owned()),
                remote_host_id: Some("peer-m01".to_owned()),
                remote_shared_workspace_id: Some("sw-m01".to_owned()),
                content: "M01 核对 seq=20".to_owned(),
                harness: HarnessKind::Codex,
                model_id: Some("gpt-5.3-codex".to_owned()),
                thinking_level: Some(ThinkingLevel::High),
                references: Vec::new(),
                annotations: vec![ann],
                images: Vec::new(),
                files: Vec::new(),
                request_next_prompts: false,
                draft_key: remote_draft_key,
                draft_version,
                submit_source: DraftSubmitSource::Direct,
            };
            let submit_req_id = match submit_with_preflight(&ui, &composer_rt, payload, None) {
                ComposerSubmitDecision::AwaitingPage { request_id, .. } => request_id,
                other => panic!(
                    "M01(207={with_207_reveal}, lagged={use_lagged}): expected AwaitingPage, got {other:?}"
                ),
            };
            let unloaded_anchor = ThreadPromptAnchor {
                item_seq: 21,
                item_id: "u-20".to_owned(),
                turn_index: 1,
                prompt_preview: "深层远端提问 20".to_owned(),
                reply_preview: None,
                timestamp: "09:20".to_owned(),
            };
            let rail_host = PromptRailHostContext {
                viewport_width: 1440.0,
                main_width: 960.0,
                scroll_to_anchor: Rc::new(|_, _| {}),
            };
            assert!(dispatch_prompt_anchor_jump(
                &cx,
                &extras_ctrl,
                &rail_host,
                CardTargetContext::remote("peer-m01", Some("sw-m01".to_owned()), "thr-m01"),
                &unloaded_anchor,
                false,
            ));
            if with_207_reveal {
                assert!(transcript_ctrl.handle_jump_tool_item(&cx, &ui, Some("thr-m01|tool-20")));
            }
            sent_cmds.borrow_mut().clear();

            let mut drv = crate::bridge::pump::PumpDriver::new();

            // 3. Old `41..=80` arrives late in cumulative `[41..=80, 121..=160]` -> isolated into
            //    `isolated_remote_history_seqs`, `P1(121)` remains in flight.
            let mut old_41_80 = make_range(41, 80);
            old_41_80.extend(make_range(121, 160));
            pump_frames(
                &mut drv,
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-m01".to_owned(),
                        thread_id: "thr-m01".to_owned(),
                        items: old_41_80,
                        latest_seq: Some(160),
                        thread: Some(summary_160.clone()),
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                1,
            );
            assert!(ui.page_coordinator.borrow().last_page_event_isolated);
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .peek_remote_in_flight("peer-m01", "thr-m01")
                    .map(|(r, _)| r.cursor_seq),
                Some(121)
            );

            // 4. Real `P1(121)` returns `81..=120` in cumulative `41..=160` -> lands `81..=160`,
            //    keeps `41..=80` shielded for now, and auto-dispatches `P2(before=81)` ONCE!
            pump_frames(
                &mut drv,
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-m01".to_owned(),
                        thread_id: "thr-m01".to_owned(),
                        items: make_range(41, 160),
                        latest_seq: Some(160),
                        thread: Some(summary_160.clone()),
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                2,
            );
            {
                let model = ui.model.borrow();
                let active = model
                    .active_remote_thread
                    .as_ref()
                    .expect("active remote thread present");
                assert_eq!(active.thread.earliest_loaded_seq, Some(81));
                assert!(active.thread.has_older_history);
            }
            let p2_cursors: Vec<Option<i64>> = sent_cmds
                .borrow()
                .iter()
                .filter_map(|c| match c {
                    UiCommand::LoadRemoteTranscriptPage { before_seq, .. } => Some(*before_seq),
                    _ => None,
                })
                .collect();
            assert_eq!(p2_cursors, vec![Some(81)]);
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .peek_remote_in_flight("peer-m01", "thr-m01")
                    .map(|(r, _)| r.cursor_seq),
                Some(81)
            );
            sent_cmds.borrow_mut().clear();

            // 5. While `P2(81)` is in flight, non-paginated `Reconnected` or `Lagged` arrives with
            //    Core's cumulative `41..=160` (or `41..=162`), contiguously unblocking `41..=80`
            //    into `ui.model` while `P2(81)` still occupies the single-flight slot!
            let non_page_reason = if use_lagged {
                RemoteResyncReason::Lagged {
                    missed_from_seq: 161,
                }
            } else {
                RemoteResyncReason::Reconnected
            };
            pump_frames(
                &mut drv,
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-m01".to_owned(),
                        thread_id: "thr-m01".to_owned(),
                        items: make_range(41, max_seq_after_non_page),
                        latest_seq: Some(max_seq_after_non_page),
                        thread: Some(summary_after.clone()),
                        pending_interactions: Vec::new(),
                        reason: non_page_reason,
                    },
                })],
                3,
            );
            {
                let model = ui.model.borrow();
                let active = model
                    .active_remote_thread
                    .as_ref()
                    .expect("active remote thread present");
                assert_eq!(active.thread.earliest_loaded_seq, Some(41));
                assert!(active.thread.has_older_history);
            }
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .peek_remote_in_flight("peer-m01", "thr-m01")
                    .map(|(r, _)| r.cursor_seq),
                Some(81),
                "M01(207={with_207_reveal}, lagged={use_lagged}): P2(81) remains in-flight after non-paginated prefill"
            );
            assert!(sent_cmds.borrow().is_empty());

            // 6. Real `P2(81)` returns `41..=160` (or `41..=162`) with `has_more = true`:
            //    MUST NOT be misclassified as `duplicate_noop`; MUST pop `P2(81)` slot, emit
            //    `PageOutcomeKind::Landed`, and dispatch `P3(before=41)` strictly ONCE (either
            //    via queued 207 promotion in `out.commands` or direct 210 continuation)!
            pump_frames(
                &mut drv,
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-m01".to_owned(),
                        thread_id: "thr-m01".to_owned(),
                        items: make_range(41, max_seq_after_non_page),
                        latest_seq: Some(max_seq_after_non_page),
                        thread: Some(summary_after.clone()),
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                4,
            );
            assert!(
                !ui.page_coordinator.borrow().last_page_event_isolated,
                "M01(207={with_207_reveal}, lagged={use_lagged}): real P2(81) must NOT be isolated as duplicate_noop"
            );
            let p3_cursors: Vec<Option<i64>> = sent_cmds
                .borrow()
                .iter()
                .filter_map(|c| match c {
                    UiCommand::LoadRemoteTranscriptPage { before_seq, .. } => Some(*before_seq),
                    _ => None,
                })
                .collect();
            assert_eq!(
                p3_cursors,
                vec![Some(41)],
                "M01(207={with_207_reveal}, lagged={use_lagged}): P2(81) must advance cleanly and dispatch P3(41) ONCE"
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .peek_remote_in_flight("peer-m01", "thr-m01")
                    .map(|(r, _)| r.cursor_seq),
                Some(41)
            );
            assert!(revalidate_notices.borrow().is_empty());

            // 6b. A genuine duplicate `41..=160` arriving AFTER `P2(81)` settled (while `P3(41)` is
            //     now in flight) MUST STILL be 100% isolated without disturbing `P3(41)`!
            pump_frames(
                &mut drv,
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-m01".to_owned(),
                        thread_id: "thr-m01".to_owned(),
                        items: make_range(41, max_seq_after_non_page),
                        latest_seq: Some(max_seq_after_non_page),
                        thread: Some(summary_after.clone()),
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: true },
                    },
                })],
                5,
            );
            assert!(
                ui.page_coordinator.borrow().last_page_event_isolated,
                "M01(207={with_207_reveal}, lagged={use_lagged}): subsequent genuine duplicate 41..=160 must remain isolated"
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .peek_remote_in_flight("peer-m01", "thr-m01")
                    .map(|(r, _)| r.cursor_seq),
                Some(41)
            );

            // 7. Real `P3(41)` returns `1..=40` in cumulative `1..=160` (`has_more = false`) ->
            //    earliest reaches `Some(1)`, target `seq=20` hits, 210 revalidates ONCE, and 208
            //    dispatches `SendRemoteAnnotatedPrompt` strictly ONCE!
            pump_frames(
                &mut drv,
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 6,
                    event: CoreEvent::RemoteThreadResynced {
                        host_id: "peer-m01".to_owned(),
                        thread_id: "thr-m01".to_owned(),
                        items: make_range(1, max_seq_after_non_page),
                        latest_seq: Some(max_seq_after_non_page),
                        thread: Some(summary_after),
                        pending_interactions: Vec::new(),
                        reason: RemoteResyncReason::OlderHistoryPage { has_more: false },
                    },
                })],
                6,
            );
            {
                let model = ui.model.borrow();
                let active = model
                    .active_remote_thread
                    .as_ref()
                    .expect("active remote thread present");
                assert_eq!(active.thread.earliest_loaded_seq, Some(1));
                assert!(!active.thread.has_older_history);
                assert!(active.items_by_seq.contains_key(&20));
            }
            assert!(
                ui.page_coordinator
                    .borrow()
                    .peek_remote_in_flight("peer-m01", "thr-m01")
                    .is_none()
            );
            assert_eq!(revalidate_notices.borrow().len(), 1);
            assert_eq!(revalidate_notices.borrow()[0].request_id, submit_req_id);
            assert!(extras_ctrl.pending_preflights.borrow().is_empty());
            assert!(transcript_ctrl.pagination.borrow().pending_older.is_none());
            assert!(
                extras_ctrl
                    .prompt_rail
                    .borrow()
                    .pending_jump_item_id
                    .is_none()
            );
            let remote_send_count = sent_cmds
                .borrow()
                .iter()
                .filter(|c| matches!(c, UiCommand::SendRemoteAnnotatedPrompt { .. }))
                .count();
            assert_eq!(
                remote_send_count, 1,
                "M01(207={with_207_reveal}, lagged={use_lagged}): 208 must dispatch SendRemoteAnnotatedPrompt EXACTLY once"
            );
        }
    }
}
