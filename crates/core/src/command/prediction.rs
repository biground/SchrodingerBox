//! In-memory prediction state belongs to the active harness turn, never the session.
use super::*;
use crate::model::next_prompts::{FilterResult, eligible};

pub(super) fn clean_harness_text(text: &str) -> String {
    if !text.contains('⟦') {
        return text.to_owned();
    }
    sanitize_complete(&strip_prediction_instruction(text), None).visible_text
}

#[derive(Default)]
pub(super) struct FilteredText {
    filter: PredictionFilter,
    pub visible: String,
    pub final_answer: bool,
}

impl FilteredText {
    pub fn push(&mut self, delta: &str) -> String {
        let visible = self.filter.push(delta);
        // A whitespace-only prefix must not create an empty streaming assistant row.
        let waiting_for_body = self.visible.trim_start().is_empty();
        self.visible.push_str(&visible);
        if waiting_for_body && !visible.is_empty() {
            if visible.trim().is_empty() {
                return String::new();
            }
            return self.visible.clone();
        }
        visible
    }

    pub fn take_unfinished_frame(&mut self) -> Option<PredictionFilter> {
        self.filter
            .has_unfinished_frame()
            .then(|| std::mem::take(&mut self.filter))
    }

    pub fn finish(mut self, nonce: Option<&str>) -> FilterResult {
        let mut result = self.filter.finish(nonce);
        self.visible.push_str(&result.visible_text);
        result.visible_text = self.visible;
        result
    }
}

#[derive(Default)]
pub(super) struct TurnPrediction {
    request: Option<PredictionRequest>,
    candidates: Vec<String>,
    latest: Option<String>,
    pub messages: HashMap<String, FilteredText>,
}

impl TurnPrediction {
    pub fn new(request: Option<PredictionRequest>) -> Self {
        Self {
            request,
            ..Self::default()
        }
    }

    pub fn disable(&mut self) {
        self.request = None;
        self.invalidate();
    }

    pub fn invalidate(&mut self) {
        self.candidates.clear();
        self.latest = None;
    }

    pub fn start(&mut self, id: &str, final_answer: bool) {
        self.invalidate();
        self.latest = Some(id.to_owned());
        self.messages.entry(id.to_owned()).or_default().final_answer = final_answer;
    }

    pub fn push(&mut self, id: &str, text: &str) -> (String, bool) {
        if !self.messages.contains_key(id) {
            self.start(id, false);
        }
        let message = self.messages.get_mut(id).expect("started message");
        let delta = message.push(text);
        let pending = self.latest.as_deref() == Some(id) && message.filter.tail_pending();
        (delta, pending)
    }

    /// TextEnd can replace the deltas and still be superseded by MessageEnd.
    pub fn replace(&mut self, id: &str, text: &str) -> bool {
        self.messages.remove(id);
        self.push(id, text).1
    }

    pub fn complete(&mut self, id: &str, full: Option<&str>, accept: bool) -> String {
        let message = self.messages.remove(id);
        let current = self.latest.as_deref() == Some(id) || message.is_none();
        let nonce = self.request.as_ref().map(|req| req.nonce.as_str());
        let result = if let Some(full) = full.filter(|s| !s.is_empty()) {
            sanitize_complete(full, nonce)
        } else {
            message.unwrap_or_default().finish(nonce)
        };
        if current {
            self.invalidate();
            if accept {
                self.candidates = result.candidates;
            }
        }
        result.visible_text
    }
}

impl CoreWorker {
    pub(super) fn prediction_request(
        &self,
        requested_by_user: bool,
        thread: &ThreadSummary,
        content: &str,
        user_item: &SequencedTranscriptItem,
    ) -> Option<PredictionRequest> {
        if !requested_by_user {
            return None;
        }
        let id = &thread.id;
        let meta = self.db.get_thread_creation_meta(id).ok()??;
        let lineage = self.db.get_thread_lineage(id).ok()??;
        let delegated = self.db.is_thread_delegated_child(id).ok()?;
        let busy = self.active_turns.contains_key(id)
            || self.active_pi_turns.contains_key(id)
            || self.active_agy_turns.contains_key(id)
            || self.pending_turn_launches.has_pending(id)
            || self.compacting_threads.contains(id)
            || self.pi_compacting_threads.contains(id)
            || thread.has_pending_interactions();
        if !eligible(requested_by_user, &meta, &lineage, delegated, busy, content) {
            return None;
        }
        PredictionRequest::new(user_item.item.id(), user_item.item_seq)
    }

    pub(super) fn cancel_prediction(&mut self, id: &str) {
        // Keep the filters: an old frame can still arrive after steer or opt-out.
        for prediction in [
            self.active_turns.get_mut(id).map(|t| &mut t.prediction),
            self.active_pi_turns.get_mut(id).map(|t| &mut t.prediction),
            self.active_agy_turns.get_mut(id).map(|t| &mut t.prediction),
        ]
        .into_iter()
        .flatten()
        {
            prediction.disable();
        }
        self.set_prediction_tail(id, false);
    }

    pub(super) fn set_prediction_tail(&mut self, id: &str, pending: bool) {
        let changed = if pending {
            self.prediction_tails.insert(id.to_owned())
        } else {
            self.prediction_tails.remove(id)
        };
        if changed {
            self.emit(CoreEvent::PredictionTailPending {
                thread_id: id.to_owned(),
                pending,
            });
        }
    }

    pub(super) fn prediction_is_current(&self, id: &str, req: &PredictionRequest) -> bool {
        self.db
            .is_latest_user_message(id, &req.user_item_id, req.user_item_seq)
            .unwrap_or(false)
    }

    pub(super) fn publish_prediction(&self, thread_id: &str, prediction: TurnPrediction) {
        if let Some(req) = prediction.request
            && !prediction.candidates.is_empty()
            && self.prediction_is_current(thread_id, &req)
        {
            self.emit(CoreEvent::NextPromptsReady {
                thread_id: thread_id.to_owned(),
                user_item_id: req.user_item_id,
                user_item_seq: req.user_item_seq,
                candidates: prediction.candidates,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_frame_cannot_create_a_streaming_row() {
        let mut turn = TurnPrediction::default();
        assert!(turn.push("a", "  \n\n").0.is_empty());
        assert!(
            turn.push("a", "⟦SB1:17d4f30ac8ab0123⟧[]⟦/SB1⟧")
                .0
                .is_empty()
        );
        assert!(turn.complete("a", None, true).trim().is_empty());
    }

    #[test]
    fn full_message_wins_and_following_tool_invalidates_candidates() {
        let request = PredictionRequest::new("u", 3).unwrap();
        let frame = format!("答复\n⟦SB1:{}⟧[\"再看日志\"]⟦/SB1⟧", request.nonce);
        let mut turn = TurnPrediction::new(Some(request));
        turn.start("comment", false);
        assert_eq!(turn.push("comment", &frame), ("答复".into(), true));
        assert_eq!(turn.complete("comment", None, false), "答复");
        assert!(turn.candidates.is_empty());
        turn.replace("a", &frame);
        assert_eq!(turn.complete("a", Some("修正后"), true), "修正后");
        assert!(turn.candidates.is_empty());
        turn.start("b", true);
        assert_eq!(turn.complete("b", Some(&frame), true), "答复");
        assert_eq!(turn.candidates, ["再看日志"]);
        turn.invalidate();
        assert!(turn.candidates.is_empty());
    }
}
