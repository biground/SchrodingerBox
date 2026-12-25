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

use crate::contracts::{
    CardTargetContext, FeatureCtx, LightboxOpenRequest, LightboxTargetKind, MessageHostContext,
    OverlayDismissTarget, PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
    PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort, PreflightReviewRequest,
    PromptRailHostContext, RevealAnnotationRequest, UiIntent, WindowScope,
    wrap_table_scroll_with_viewport_hook,
};
use crate::features::build_feature_ports;
use crate::features::transcript::coords::format_user_message_markdown;
use crate::store::{RowKey, UiStore};
use crate::theme::{FontConfig, NshTheme, UiPreferences};
use crate::window::Backdrop;

use super::annotations::{
    DisplayProjection, MAX_SOURCEMAP_RESYNC_ATTEMPTS, PRIORITY_DRAFT, PRIORITY_FOCUSED,
    PRIORITY_SEARCH, PRIORITY_SUBMITTED, build_item_range_highlights,
    build_item_range_highlights_detailed, plain_range_to_raw_ranges, raw_range_to_plain_ranges,
    render_message_annotation_extras, resolve_reveal_plain_range, sync_message_annotations_host,
};
use super::lightbox::{
    LightboxContent, clamp_image_pan, close_lightbox, image_wheel, is_allowed_inline_image_uri,
    open_lightbox, resolve_image_lightbox_state, table_lightbox_shift_wheel_target,
};
use super::preflight::{notify_preflight_page_loaded, source_slice_matches_quote};
use super::prompt_rail::{
    MAX_VISIBLE_TICKS, PROMPT_RAIL_PREVIEW_MARGIN, PromptAnchorTickState, RAIL_RIGHT_EDGE,
    RAIL_RIGHT_MIN, TICK_PITCH_DEFAULT, TICK_WIDTH_ACTIVE_REST, TICK_WIDTH_REST, TICK_WIDTH_WAVE_0,
    clamp_preview_card_top, compute_active_prompt_anchor_id, compute_compact_rail_layout,
    compute_wave_tick_metrics, dispatch_prompt_anchor_jump, first_loaded_anchor_index,
    is_prompt_anchor_loaded, mix_hsla, rail_right, resolve_prompt_anchor_tick_state,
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
        notify_preflight_page_loaded(&cx.store, &ctrl, None, "thr-pf"),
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

    // 1. Selection `Annotate` action opens popover -> `annotations_rev` invalidates reactive memo.
    let opened = cx.store.intent_handlers.dispatch(
        &cx.store,
        &UiIntent::Custom {
            domain: "message_extras",
            action: "open_annotation_popover".to_owned(),
            payload: Some("a-react|关键结论".to_owned()),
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
            payload: Some("a-react|关键结论".to_owned()),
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
