//! Suggestions are per editor owner, independent of the persisted draft and undo buffer.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use workbench_core::command::CoreEvent;

pub(crate) const TAIL_DELAY: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(crate) struct ComposerPredictions {
    by_thread: HashMap<String, PredictionCache>,
}

#[derive(Default)]
struct PredictionCache {
    round: Option<(i64, String)>,
    model_candidates: Vec<String>,
    local_candidates: Vec<String>,
    // Filtered indices are transient. Remember positions in the original ranked lists.
    preferred_model: usize,
    current_model: usize,
    current_local: usize,
    dismissed_text: Option<String>,
    tail_since: Option<Instant>,
}

impl PredictionCache {
    fn clear_model(&mut self) {
        self.model_candidates.clear();
        self.current_model = 0;
        self.preferred_model = 0;
    }
}

#[derive(Clone)]
pub(crate) struct Suggestion {
    pub suffix: String,
    pub index: usize,
    pub total: usize,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct PredictionInput {
    pub focused: bool,
    pub owner_matches: bool,
    pub composing: bool,
    pub popup: bool,
    pub mention: bool,
    pub slash: bool,
    pub single_caret: bool,
    pub at_end: bool,
}

impl PredictionInput {
    pub fn can_show(self) -> bool {
        self.owner_matches
            && self.single_caret
            && self.at_end
            && !self.composing
            && !self.popup
            && !self.mention
            && !self.slash
    }

    pub fn single_caret(selections: &[(std::ops::Range<usize>, bool)]) -> bool {
        matches!(selections, [(range, _)] if range.is_empty())
    }

    pub fn can_accept(self, suffix: &str, painted: bool) -> bool {
        self.focused && self.can_show() && painted && !suffix.is_empty()
    }
}

pub(crate) fn alt_cycle_step(key: &str) -> Option<isize> {
    match key {
        "]" => Some(1),
        "[" => Some(-1),
        _ => None,
    }
}

impl ComposerPredictions {
    // Only a committed user item advances the watermark. Queue edits, dispatch attempts,
    // timeouts and errors have no authority to retire suggestions.
    pub fn observe_lifecycle(&mut self, event: &CoreEvent) {
        match event {
            CoreEvent::PromptSubmitted {
                thread, user_item, ..
            } => {
                self.submitted(&thread.id, user_item.item.id(), user_item.item_seq);
            }
            CoreEvent::ThreadStateUpdated {
                thread_id, state, ..
            } if !state.is_running() => {
                self.set_tail(thread_id, false, Instant::now());
            }
            CoreEvent::TurnStopped { updated_thread, .. } => {
                self.set_tail(&updated_thread.id, false, Instant::now());
            }
            CoreEvent::ThreadArchived {
                archived_thread_ids,
                ..
            } => {
                for id in archived_thread_ids {
                    self.remove(id);
                }
            }
            _ => {}
        }
    }

    fn submitted(&mut self, key: &str, id: &str, seq: i64) -> &mut PredictionCache {
        let cache = self.by_thread.entry(key.into()).or_default();
        if cache.round.as_ref().is_none_or(|(last, _)| seq > *last) {
            cache.round = Some((seq, id.into()));
            cache.clear_model();
            cache.tail_since = None;
        }
        cache
    }

    pub fn ready(&mut self, key: &str, id: &str, seq: i64, candidates: Vec<String>) {
        let cache = self.submitted(key, id, seq);
        if cache
            .round
            .as_ref()
            .is_some_and(|(last, item)| seq == *last && id == item)
        {
            cache.model_candidates = candidates;
        }
    }

    pub fn clear_model_candidates(&mut self) {
        for cache in self.by_thread.values_mut() {
            cache.clear_model();
        }
    }

    pub fn rekey(&mut self, from: &str, to: &str) {
        if let Some(cache) = self.by_thread.remove(from) {
            // The real thread can already have a receipt, while the provisional
            // editor owns the user's newer local selection and Esc snapshot.
            if let Some(real) = self.by_thread.get_mut(to) {
                real.local_candidates = cache.local_candidates;
                real.current_local = cache.current_local;
                real.dismissed_text = cache.dismissed_text;
            } else {
                self.by_thread.insert(to.into(), cache);
            }
        }
    }

    pub fn remove(&mut self, key: &str) {
        self.by_thread.remove(key);
    }

    pub fn clear_remote_host(&mut self, host: &str) {
        let thread = format!("remote::{}::", host.trim());
        let draft = format!("remote_new::{}::", host.trim());
        self.by_thread
            .retain(|key, _| !key.starts_with(&thread) && !key.starts_with(&draft));
    }

    pub fn set_tail(&mut self, key: &str, pending: bool, now: Instant) {
        if pending {
            self.by_thread
                .entry(key.into())
                .or_default()
                .tail_since
                .get_or_insert(now);
        } else if let Some(cache) = self.by_thread.get_mut(key) {
            cache.tail_since = None;
        }
    }

    pub fn show_tail(&self, key: &str, now: Instant) -> bool {
        self.by_thread
            .get(key)
            .and_then(|c| c.tail_since)
            .is_some_and(|since| now.duration_since(since) >= TAIL_DELAY)
    }

    pub fn dismiss(&mut self, key: &str, draft: &str) {
        if let Some(cache) = self.by_thread.get_mut(key) {
            cache.dismissed_text = Some(draft.into());
        }
    }

    pub fn draft_changed(&mut self, key: &str, draft: &str) {
        if let Some(cache) = self.by_thread.get_mut(key) {
            if cache.dismissed_text.as_deref() != Some(draft) {
                cache.dismissed_text = None;
            }
            if draft.is_empty() {
                cache.current_model = cache.preferred_model;
                cache.current_local = 0;
            }
        }
    }

    /// History is newest first, so a stable frequency sort breaks ties by recency.
    pub fn refresh_local<'a>(
        &mut self,
        key: &str,
        history: impl IntoIterator<Item = &'a str>,
        paths: impl IntoIterator<Item = &'a str>,
    ) {
        let mut phrases: Vec<(&str, usize)> = Vec::new();
        for text in history.into_iter().take(24) {
            if text.len() > 256 {
                continue;
            }
            let text = text.trim();
            if text.is_empty() || text.chars().count() > 64 || text.chars().any(char::is_control) {
                continue;
            }
            if let Some((_, count)) = phrases.iter_mut().find(|(s, _)| *s == text) {
                *count += 1;
            } else {
                phrases.push((text, 1));
            }
        }
        phrases.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let mut local: Vec<_> = phrases.into_iter().map(|(s, _)| s).collect();
        for path in paths.into_iter().take(32) {
            if path.len() > 512 || path.chars().any(char::is_control) {
                continue;
            }
            for value in [path, path.rsplit(['/', '\\']).next().unwrap_or(path)] {
                if !value.is_empty() && !local.contains(&value) {
                    local.push(value);
                }
            }
        }
        let cache = self.by_thread.entry(key.into()).or_default();
        if !cache
            .local_candidates
            .iter()
            .map(String::as_str)
            .eq(local.iter().copied())
        {
            cache.current_local = 0;
            cache.local_candidates = local.into_iter().map(str::to_owned).collect();
        }
    }

    /// A zero step projects the current choice. Only explicit cycling changes the preference.
    pub fn suggestion(&mut self, key: &str, draft: &str, step: isize) -> Option<Suggestion> {
        self.draft_changed(key, draft);
        let cache = self.by_thread.get_mut(key)?;
        if cache.dismissed_text.as_deref() == Some(draft) {
            return None;
        }
        let matches =
            |candidate: &String| candidate.len() > draft.len() && candidate.starts_with(draft);
        let model = cache.model_candidates.iter().any(matches);
        let (candidates, current) = if model {
            (&cache.model_candidates, &mut cache.current_model)
        } else if !draft.is_empty() {
            (&cache.local_candidates, &mut cache.current_local)
        } else {
            return None;
        };
        let filtered: Vec<_> = candidates
            .iter()
            .enumerate()
            .filter(|(_, value)| matches(value))
            .map(|(index, _)| index)
            .collect();
        let total = filtered.len();
        if total == 0 {
            return None;
        }
        let position = filtered.iter().position(|i| *i == *current).unwrap_or(0);
        let index = (position as isize + step).rem_euclid(total as isize) as usize;
        *current = filtered[index];
        if model && step != 0 && total > 1 {
            cache.preferred_model = *current;
        }
        Some(Suggestion {
            suffix: candidates[*current][draft.len()..].into(),
            index,
            total,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn populated() -> ComposerPredictions {
        let mut predictions = ComposerPredictions::default();
        predictions.ready(
            "a",
            "u1",
            10,
            vec![
                "先补回归测试".into(),
                "先看性能数据".into(),
                "再查断线重连".into(),
            ],
        );
        predictions
    }

    fn suffix(p: &mut ComposerPredictions, key: &str, draft: &str) -> Option<String> {
        p.suggestion(key, draft, 0).map(|s| s.suffix)
    }

    #[test]
    fn prefix_filter_hides_without_eviction_and_delete_restores_first() {
        let mut p = populated();
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("先补回归测试"));
        let first = p.suggestion("a", "先", 0).unwrap();
        assert_eq!(first.suffix, "补回归测试");
        assert_eq!((first.index, first.total), (0, 2));
        assert_eq!(suffix(&mut p, "a", "先看").as_deref(), Some("性能数据"));
        // Backspacing to a common prefix must not make the current suggestion jump.
        assert_eq!(suffix(&mut p, "a", "先").as_deref(), Some("看性能数据"));
        assert_eq!(suffix(&mut p, "a", "完全不匹配"), None);
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("先补回归测试"));
        assert_eq!(suffix(&mut p, "a", "先补回归测试"), None);
        assert_eq!(suffix(&mut p, "a", "先补").as_deref(), Some("回归测试"));
    }

    #[test]
    fn cycle_both_directions_and_restore_manual_choice_after_filtering() {
        let mut p = populated();
        for (step, expected) in [(0, 0), (1, 1), (1, 2), (1, 0), (-1, 2), (-1, 1)] {
            let s = p.suggestion("a", "", step).unwrap();
            assert_eq!((s.index, s.total), (expected, 3));
        }
        let only = p.suggestion("a", "再", 0).unwrap();
        assert_eq!((only.index, only.total), (0, 1));
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("先看性能数据"));
        assert_eq!(p.suggestion("a", "先", 1).unwrap().suffix, "补回归测试");
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("先补回归测试"));
    }

    #[test]
    fn escape_snapshot_survives_switch_but_expires_on_real_edit() {
        let mut p = populated();
        p.dismiss("a", "");
        p.ready("b", "b1", 1, vec!["另一个会话".into()]);
        assert_eq!(suffix(&mut p, "b", "").as_deref(), Some("另一个会话"));
        assert_eq!(suffix(&mut p, "a", ""), None);
        assert_eq!(suffix(&mut p, "a", "先").as_deref(), Some("补回归测试"));
        p.dismiss("a", "先");
        assert_eq!(suffix(&mut p, "a", "先"), None);
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("先补回归测试"));
        assert_eq!(suffix(&mut p, "a", "先").as_deref(), Some("补回归测试"));
    }

    #[test]
    fn successful_receipt_invalidates_older_rounds_and_rejects_stale_events() {
        use workbench_core::model::{
            SequencedTranscriptItem, SubmitOrigin, TranscriptItem, WorkbenchStore,
        };

        let mut p = populated();
        let mut thread = WorkbenchStore::with_demo_data().threads.remove(0);
        thread.id = "a".into();
        p.ready("a", "old", 8, vec!["过期".into()]);
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("先补回归测试"));
        p.observe_lifecycle(&CoreEvent::PromptSubmitted {
            thread,
            user_item: SequencedTranscriptItem {
                item_seq: 14,
                item: TranscriptItem::user("u2", "下一条消息", "刚刚"),
            },
            created_new_thread: false,
            origin: SubmitOrigin::user(Some("a"), 2),
        });
        assert_eq!(suffix(&mut p, "a", ""), None);
        p.ready("a", "u1", 10, vec!["迟到".into()]);
        p.ready("a", "other", 14, vec!["同序号错误消息".into()]);
        assert_eq!(suffix(&mut p, "a", ""), None);
        p.ready("a", "u2", 14, vec!["下一轮建议".into()]);
        p.submitted("a", "u1", 10);
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("下一轮建议"));
    }

    #[test]
    fn failed_submit_and_queue_draft_clear_keep_last_prediction() {
        let mut p = populated();
        p.observe_lifecycle(&CoreEvent::Error {
            operation: "SubmitPrompt".into(),
            message: "failed".into(),
        });
        assert_eq!(suffix(&mut p, "a", "先看").as_deref(), Some("性能数据"));
        // Enqueuing only clears the draft. No PromptSubmitted receipt yet.
        assert_eq!(suffix(&mut p, "a", "").as_deref(), Some("先补回归测试"));
    }

    #[test]
    fn rekey_and_remove_isolate_drafts() {
        let mut p = populated();
        assert_eq!(p.suggestion("a", "", 1).unwrap().index, 1);
        p.rekey("a", "real");
        assert_eq!(suffix(&mut p, "a", ""), None);
        assert_eq!(suffix(&mut p, "real", "").as_deref(), Some("先看性能数据"));
        p.observe_lifecycle(&CoreEvent::ThreadArchived {
            root_thread_id: "real".into(),
            archived_thread_ids: vec!["real".into()],
            archived_threads: vec![],
            native_archive_synced_count: 0,
        });
        assert_eq!(suffix(&mut p, "real", ""), None);
    }

    #[test]
    fn optimistic_confirmation_preserves_local_and_esc_without_losing_real_watermark() {
        let mut p = ComposerPredictions::default();
        p.refresh_local("temp", ["检查输入框"], ["src/main.rs"]);
        p.dismiss("temp", "检");
        p.submitted("real", "real-user", 7);
        p.rekey("temp", "real");
        p.ready("real", "old", 4, vec!["错误候选".into()]);
        assert_eq!(suffix(&mut p, "real", "检"), None);
        assert_eq!(suffix(&mut p, "real", "检查").as_deref(), Some("输入框"));
        assert_eq!(suffix(&mut p, "real", ""), None);
        assert_eq!(suffix(&mut p, "temp", "main"), None);
        p.ready("real", "real-user", 7, vec!["正确候选".into()]);
        assert_eq!(suffix(&mut p, "real", "").as_deref(), Some("正确候选"));
    }

    #[test]
    fn alt_brackets_cycle_without_claiming_arrow_keys() {
        assert_eq!(alt_cycle_step("["), Some(-1));
        assert_eq!(alt_cycle_step("]"), Some(1));
        assert_eq!(alt_cycle_step("up"), None);
        assert_eq!(alt_cycle_step("down"), None);
    }

    #[test]
    fn local_history_and_changed_paths_only_complete_nonempty_prefixes() {
        let mut p = ComposerPredictions::default();
        p.refresh_local(
            "a",
            ["先看日志", "先跑测试", "先跑测试", "多行\n内容"],
            ["crates/app/src/lib.rs", r"src\main.rs"],
        );
        assert_eq!(suffix(&mut p, "a", ""), None);
        assert_eq!(suffix(&mut p, "a", "先").as_deref(), Some("跑测试"));
        assert_eq!(suffix(&mut p, "a", "多行"), None);
        assert_eq!(suffix(&mut p, "a", "lib").as_deref(), Some(".rs"));
        assert_eq!(suffix(&mut p, "a", "main").as_deref(), Some(".rs"));
        assert_eq!(
            suffix(&mut p, "a", "crates/").as_deref(),
            Some("app/src/lib.rs")
        );
        assert_eq!(suffix(&mut p, "b", "先"), None);
    }

    #[test]
    fn model_wins_and_opt_out_clears_all_threads_but_preserves_local() {
        let mut p = populated();
        p.refresh_local("a", ["先看本地日志"], ["src/example.rs"]);
        p.ready("b", "b1", 1, vec!["其他模型建议".into()]);
        assert_eq!(suffix(&mut p, "a", "先").as_deref(), Some("补回归测试"));
        assert_eq!(suffix(&mut p, "a", "example").as_deref(), Some(".rs"));
        p.clear_model_candidates();
        assert_eq!(suffix(&mut p, "a", ""), None);
        assert_eq!(suffix(&mut p, "b", ""), None);
        assert_eq!(suffix(&mut p, "a", "先").as_deref(), Some("看本地日志"));
    }

    #[test]
    fn tail_delay_resets_on_end_and_does_not_cross_threads() {
        let mut p = populated();
        let now = Instant::now();
        p.set_tail("a", true, now);
        assert!(!p.show_tail("a", now + Duration::from_millis(399)));
        assert!(p.show_tail("a", now + TAIL_DELAY));
        assert!(!p.show_tail("b", now + TAIL_DELAY));
        p.set_tail("a", false, now);
        assert!(!p.show_tail("a", now + TAIL_DELAY));
        p.set_tail("a", true, now);
        p.observe_lifecycle(&CoreEvent::ThreadStateUpdated {
            thread_id: "a".into(),
            state: workbench_core::model::ThreadRunState::Completed,
            turn_metrics: Default::default(),
        });
        assert!(!p.show_tail("a", now + TAIL_DELAY));
    }

    #[test]
    fn tab_requires_visible_suffix_focused_owner_and_unobstructed_single_end_caret() {
        let ok = PredictionInput {
            focused: true,
            owner_matches: true,
            single_caret: true,
            at_end: true,
            ..Default::default()
        };
        assert!(ok.can_accept("剩余后缀", true));
        assert!(!ok.can_accept("剩余后缀", false));
        assert!(!ok.can_accept("", true));
        assert!(PredictionInput::single_caret(&[(3..3, false)]));
        assert!(!PredictionInput::single_caret(&[(0..3, false)]));
        assert!(!PredictionInput::single_caret(&[(0..3, true)]));
        assert!(!PredictionInput::single_caret(&[
            (0..0, false),
            (3..3, false)
        ]));
        for blocked in [
            PredictionInput {
                focused: false,
                ..ok
            },
            PredictionInput {
                owner_matches: false,
                ..ok
            },
            PredictionInput {
                composing: true,
                ..ok
            },
            PredictionInput { popup: true, ..ok },
            PredictionInput {
                mention: true,
                ..ok
            },
            PredictionInput { slash: true, ..ok },
            PredictionInput {
                single_caret: false,
                ..ok
            },
            PredictionInput {
                at_end: false,
                ..ok
            },
        ] {
            assert!(!blocked.can_accept("剩余后缀", true));
        }
    }
}
