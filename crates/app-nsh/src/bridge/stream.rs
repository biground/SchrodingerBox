//! 60 tok/s 16ms local & remote streaming delta coalescers (`WO-200 §6.2`).
//!
//! Coalesces only adjacent deltas sharing identical `(origin, thread, item, kind)`:
//! - Local prose uses `StreamDeltaBatcher::new(16, 256)`.
//! - Local reasoning (`is_summary` preserved) and tool output stay strictly isolated from prose.
//! - Remote streaming uses 16 ms / 4096 B scoped to `(host_id, thread_id, kind)` with lazy
//!   scope binding so same-batch `RemoteThreadOpened + Delta` never drops tokens (`P1-2`).
//! - Any non-matching event (`Upsert`, `TurnStopped`, switch, lag, quit) flushes all buffers first.

use std::time::Instant;

use workbench_core::model::{StreamBatchFlush, StreamDeltaBatcher};
use workbench_core::peer::RemoteThreadViewUpdate;

/// Local 60 Hz frame-paced flush interval (`WO-200 §6.2`).
pub const LOCAL_STREAM_FLUSH_INTERVAL_MS: u64 = 16;
/// Local early-flush byte threshold (`WO-200 §6.2`).
pub const LOCAL_STREAM_MAX_BUFFERED_BYTES: usize = 256;
/// Remote 60 Hz frame-paced flush interval (`WO-200 §6.2`).
pub const REMOTE_STREAM_FLUSH_INTERVAL_MS: u64 = 16;
/// Remote early-flush byte threshold (`WO-200 §6.2`).
pub const REMOTE_STREAM_MAX_BUFFERED_BYTES: usize = 4 * 1024;

/// Distinct streaming channels that must never be concatenated together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamDeltaKind {
    AssistantText,
    ReasoningSummary,
    ReasoningDetail,
    ToolOutput,
}

/// Coalesced local streaming flush unit ready to commit to `WorkbenchStore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStreamFlush {
    pub thread_id: String,
    pub item_id: String,
    pub kind: StreamDeltaKind,
    pub delta: String,
    pub merged_chunks: usize,
    pub min_seq: u64,
    pub max_seq: u64,
    /// Exact receive timestamp of the earliest frame in THIS coalesced segment (`R2-07`).
    pub first_received_at: Option<Instant>,
}

impl LocalStreamFlush {
    pub fn as_stream_batch(&self) -> StreamBatchFlush {
        StreamBatchFlush {
            thread_id: self.thread_id.clone(),
            item_id: self.item_id.clone(),
            delta: self.delta.clone(),
            merged_chunks: self.merged_chunks,
        }
    }
}

/// Coalesced remote streaming flush unit scoped to `(host_id, thread_id, item_id, kind)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteStreamFlush {
    pub host_id: String,
    pub thread_id: String,
    pub item_id: String,
    pub kind: StreamDeltaKind,
    pub delta: String,
    pub merged_chunks: usize,
    pub min_seq: u64,
    pub max_seq: u64,
    /// Exact receive timestamp of the earliest frame in THIS coalesced segment (`R2-07`).
    pub first_received_at: Option<Instant>,
}

impl RemoteStreamFlush {
    pub fn to_view_update(&self) -> RemoteThreadViewUpdate {
        match self.kind {
            StreamDeltaKind::AssistantText => RemoteThreadViewUpdate::StreamTextDelta {
                item_id: self.item_id.clone(),
                delta: self.delta.clone(),
            },
            StreamDeltaKind::ReasoningSummary => RemoteThreadViewUpdate::ReasoningDelta {
                item_id: self.item_id.clone(),
                delta: self.delta.clone(),
                is_summary: true,
            },
            StreamDeltaKind::ReasoningDetail => RemoteThreadViewUpdate::ReasoningDelta {
                item_id: self.item_id.clone(),
                delta: self.delta.clone(),
                is_summary: false,
            },
            StreamDeltaKind::ToolOutput => RemoteThreadViewUpdate::ToolOutputDelta {
                item_id: self.item_id.clone(),
                delta: self.delta.clone(),
            },
        }
    }
}

/// Local stream batcher wrapping `StreamDeltaBatcher::new(16, 256)` with channel isolation
/// (`AssistantText` / `ReasoningSummary` / `ReasoningDetail` / `ToolOutput`) and seq tracking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStreamCoalescer {
    batcher: StreamDeltaBatcher,
    pending_kind: Option<StreamDeltaKind>,
    pending_min_seq: Option<u64>,
    pending_max_seq: Option<u64>,
    pending_first_received_at: Option<Instant>,
}

impl Default for LocalStreamCoalescer {
    fn default() -> Self {
        Self::new(
            LOCAL_STREAM_FLUSH_INTERVAL_MS,
            LOCAL_STREAM_MAX_BUFFERED_BYTES,
        )
    }
}

impl LocalStreamCoalescer {
    pub fn new(flush_interval_ms: u64, max_buffered_bytes: usize) -> Self {
        Self {
            batcher: StreamDeltaBatcher::new(flush_interval_ms, max_buffered_bytes),
            pending_kind: None,
            pending_min_seq: None,
            pending_max_seq: None,
            pending_first_received_at: None,
        }
    }

    pub fn has_pending(&self) -> bool {
        self.batcher.has_pending()
    }

    pub fn pending_bytes(&self) -> usize {
        self.batcher.buffered_bytes()
    }

    pub fn pending_seq_range(&self) -> Option<(u64, u64)> {
        self.pending_min_seq.zip(self.pending_max_seq)
    }

    pub fn remaining_flush_ms(&self, now_ms: u64) -> Option<u64> {
        self.batcher.remaining_flush_ms(now_ms)
    }

    /// Buffers a local streaming delta, flushing any prior mismatched `(thread, item, kind)` first.
    pub fn push_delta(
        &mut self,
        seq: u64,
        thread_id: &str,
        item_id: &str,
        kind: StreamDeltaKind,
        delta: &str,
        now_ms: u64,
    ) -> Vec<LocalStreamFlush> {
        self.push_delta_at(seq, thread_id, item_id, kind, delta, now_ms, Instant::now())
    }

    /// Buffers a local streaming delta carrying its exact dequeue `received_at` (`R2-07`).
    /// When switching segments (e.g., A flushes and B starts a new pending segment), the new
    /// segment ALWAYS records B's own `received_at` and never inherits A's earlier timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn push_delta_at(
        &mut self,
        seq: u64,
        thread_id: &str,
        item_id: &str,
        kind: StreamDeltaKind,
        delta: &str,
        now_ms: u64,
        received_at: Instant,
    ) -> Vec<LocalStreamFlush> {
        if delta.is_empty() {
            return Vec::new();
        }
        let mut emitted = Vec::new();
        if self.batcher.has_pending()
            && self.pending_kind != Some(kind)
            && let Some(prev) = self.flush_now()
        {
            emitted.push(prev);
        }

        let prev_min = self.pending_min_seq;
        let prev_max = self.pending_max_seq;
        let prev_kind = self.pending_kind.unwrap_or(kind);
        let prev_received_at = self.pending_first_received_at;
        let flushes = self.batcher.push_delta(thread_id, item_id, delta, now_ms);

        match flushes.len() {
            0 => {
                self.pending_kind = Some(kind);
                self.pending_min_seq = Some(prev_min.unwrap_or(seq));
                self.pending_max_seq = Some(seq);
                self.pending_first_received_at = Some(prev_received_at.unwrap_or(received_at));
            }
            1 => {
                let f = flushes.into_iter().next().expect("1 flush");
                if self.batcher.has_pending() {
                    // Segment switch: `f` is the flushed prior segment A, while the new delta B
                    // starts a fresh pending segment carrying B's own `received_at` (`R2-07`).
                    emitted.push(LocalStreamFlush {
                        thread_id: f.thread_id,
                        item_id: f.item_id,
                        kind: prev_kind,
                        delta: f.delta,
                        merged_chunks: f.merged_chunks,
                        min_seq: prev_min.unwrap_or(seq),
                        max_seq: prev_max.unwrap_or(seq),
                        first_received_at: prev_received_at.or(Some(received_at)),
                    });
                    self.pending_kind = Some(kind);
                    self.pending_min_seq = Some(seq);
                    self.pending_max_seq = Some(seq);
                    self.pending_first_received_at = Some(received_at);
                } else {
                    emitted.push(LocalStreamFlush {
                        thread_id: f.thread_id,
                        item_id: f.item_id,
                        kind,
                        delta: f.delta,
                        merged_chunks: f.merged_chunks,
                        min_seq: prev_min.unwrap_or(seq),
                        max_seq: seq,
                        first_received_at: prev_received_at.or(Some(received_at)),
                    });
                    self.pending_kind = None;
                    self.pending_min_seq = None;
                    self.pending_max_seq = None;
                    self.pending_first_received_at = None;
                }
            }
            _ => {
                let mut iter = flushes.into_iter();
                if let Some(first) = iter.next() {
                    emitted.push(LocalStreamFlush {
                        thread_id: first.thread_id,
                        item_id: first.item_id,
                        kind: prev_kind,
                        delta: first.delta,
                        merged_chunks: first.merged_chunks,
                        min_seq: prev_min.unwrap_or(seq),
                        max_seq: prev_max.unwrap_or(seq),
                        first_received_at: prev_received_at.or(Some(received_at)),
                    });
                }
                for rest in iter {
                    emitted.push(LocalStreamFlush {
                        thread_id: rest.thread_id,
                        item_id: rest.item_id,
                        kind,
                        delta: rest.delta,
                        merged_chunks: rest.merged_chunks,
                        min_seq: seq,
                        max_seq: seq,
                        first_received_at: Some(received_at),
                    });
                }
                self.pending_kind = None;
                self.pending_min_seq = None;
                self.pending_max_seq = None;
                self.pending_first_received_at = None;
            }
        }
        emitted
    }

    /// Flushes if the 16 ms window has elapsed since the first buffered delta.
    pub fn poll_flush(&mut self, now_ms: u64) -> Option<LocalStreamFlush> {
        let flush = self.batcher.poll_flush(now_ms)?;
        let kind = self.pending_kind.take()?;
        let min_seq = self.pending_min_seq.take().unwrap_or(0);
        let max_seq = self.pending_max_seq.take().unwrap_or(min_seq);
        let first_received_at = self.pending_first_received_at.take();
        Some(LocalStreamFlush {
            thread_id: flush.thread_id,
            item_id: flush.item_id,
            kind,
            delta: flush.delta,
            merged_chunks: flush.merged_chunks,
            min_seq,
            max_seq,
            first_received_at,
        })
    }

    /// Forces immediate emission of any pending buffered delta.
    pub fn flush_now(&mut self) -> Option<LocalStreamFlush> {
        let flush = self.batcher.flush_now()?;
        let kind = self.pending_kind.take()?;
        let min_seq = self.pending_min_seq.take().unwrap_or(0);
        let max_seq = self.pending_max_seq.take().unwrap_or(min_seq);
        let first_received_at = self.pending_first_received_at.take();
        Some(LocalStreamFlush {
            thread_id: flush.thread_id,
            item_id: flush.item_id,
            kind,
            delta: flush.delta,
            merged_chunks: flush.merged_chunks,
            min_seq,
            max_seq,
            first_received_at,
        })
    }
}

/// Independent remote streaming delta batcher scoped to `(host_id, thread_id)`.
///
/// Never silently discards buffered text when switching scopes: [`Self::bind_scope`],
/// [`Self::clear`], and [`Self::ensure_scope`] all return any flushed previous-scope text (`P1-2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteStreamBatchState {
    batcher: StreamDeltaBatcher,
    scope: Option<(String, String)>,
    pending_kind: Option<StreamDeltaKind>,
    pending_min_seq: Option<u64>,
    pending_max_seq: Option<u64>,
    pending_first_received_at: Option<Instant>,
}

impl Default for RemoteStreamBatchState {
    fn default() -> Self {
        Self {
            batcher: StreamDeltaBatcher::new(
                REMOTE_STREAM_FLUSH_INTERVAL_MS,
                REMOTE_STREAM_MAX_BUFFERED_BYTES,
            ),
            scope: None,
            pending_kind: None,
            pending_min_seq: None,
            pending_max_seq: None,
            pending_first_received_at: None,
        }
    }
}

impl RemoteStreamBatchState {
    /// Binds to `(host_id, thread_id)`, returning any pending flush from the previous scope.
    pub fn bind_scope(
        &mut self,
        host_id: impl Into<String>,
        thread_id: impl Into<String>,
    ) -> Option<RemoteStreamFlush> {
        let flushed = self.flush_now();
        self.scope = Some((host_id.into(), thread_id.into()));
        flushed
    }

    /// Ensures the active scope matches `(host_id, thread_id)`, lazily binding or switching
    /// scopes while returning any buffered flush from the previous scope (`P1-2`).
    pub fn ensure_scope(&mut self, host_id: &str, thread_id: &str) -> Option<RemoteStreamFlush> {
        if self.matches_scope(host_id, thread_id) {
            return None;
        }
        self.bind_scope(host_id.to_owned(), thread_id.to_owned())
    }

    /// Clears the bound scope and returns any pending buffered flush so callers never drop text.
    pub fn clear(&mut self) -> Option<RemoteStreamFlush> {
        let flushed = self.flush_now();
        self.scope = None;
        flushed
    }

    pub fn matches_scope(&self, host_id: &str, thread_id: &str) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|(h, t)| h == host_id && t == thread_id)
    }

    pub fn has_pending(&self) -> bool {
        self.batcher.has_pending()
    }

    pub fn pending_bytes(&self) -> usize {
        self.batcher.buffered_bytes()
    }

    pub fn remaining_flush_ms(&self, now_ms: u64) -> Option<u64> {
        self.batcher.remaining_flush_ms(now_ms)
    }

    /// Lazily binds/switches `(host_id, thread_id)` and buffers `delta`, emitting any prior
    /// mismatched scope/kind/item flush first (`P1-2`: zero silent drops on same-batch Open+Delta).
    #[allow(clippy::too_many_arguments)]
    pub fn push_delta(
        &mut self,
        seq: u64,
        host_id: &str,
        thread_id: &str,
        item_id: &str,
        kind: StreamDeltaKind,
        delta: &str,
        now_ms: u64,
    ) -> Vec<RemoteStreamFlush> {
        self.push_delta_at(
            seq,
            host_id,
            thread_id,
            item_id,
            kind,
            delta,
            now_ms,
            Instant::now(),
        )
    }

    /// Lazily binds/switches `(host_id, thread_id)` and buffers `delta` with its exact dequeue
    /// `received_at`, resetting segment timestamps on every segment switch (`R2-07`).
    #[allow(clippy::too_many_arguments)]
    pub fn push_delta_at(
        &mut self,
        seq: u64,
        host_id: &str,
        thread_id: &str,
        item_id: &str,
        kind: StreamDeltaKind,
        delta: &str,
        now_ms: u64,
        received_at: Instant,
    ) -> Vec<RemoteStreamFlush> {
        if delta.is_empty() {
            return Vec::new();
        }
        let mut emitted = Vec::new();
        if let Some(prev_scope_flush) = self.ensure_scope(host_id, thread_id) {
            emitted.push(prev_scope_flush);
        }
        if self.batcher.has_pending()
            && self.pending_kind != Some(kind)
            && let Some(prev) = self.flush_now()
        {
            emitted.push(prev);
        }

        let prev_min = self.pending_min_seq;
        let prev_max = self.pending_max_seq;
        let prev_kind = self.pending_kind.unwrap_or(kind);
        let prev_received_at = self.pending_first_received_at;
        let flushes = self.batcher.push_delta(thread_id, item_id, delta, now_ms);

        match flushes.len() {
            0 => {
                self.pending_kind = Some(kind);
                self.pending_min_seq = Some(prev_min.unwrap_or(seq));
                self.pending_max_seq = Some(seq);
                self.pending_first_received_at = Some(prev_received_at.unwrap_or(received_at));
            }
            1 => {
                let f = flushes.into_iter().next().expect("1 flush");
                if self.batcher.has_pending() {
                    emitted.push(RemoteStreamFlush {
                        host_id: host_id.to_owned(),
                        thread_id: f.thread_id,
                        item_id: f.item_id,
                        kind: prev_kind,
                        delta: f.delta,
                        merged_chunks: f.merged_chunks,
                        min_seq: prev_min.unwrap_or(seq),
                        max_seq: prev_max.unwrap_or(seq),
                        first_received_at: prev_received_at.or(Some(received_at)),
                    });
                    self.pending_kind = Some(kind);
                    self.pending_min_seq = Some(seq);
                    self.pending_max_seq = Some(seq);
                    self.pending_first_received_at = Some(received_at);
                } else {
                    emitted.push(RemoteStreamFlush {
                        host_id: host_id.to_owned(),
                        thread_id: f.thread_id,
                        item_id: f.item_id,
                        kind,
                        delta: f.delta,
                        merged_chunks: f.merged_chunks,
                        min_seq: prev_min.unwrap_or(seq),
                        max_seq: seq,
                        first_received_at: prev_received_at.or(Some(received_at)),
                    });
                    self.pending_kind = None;
                    self.pending_min_seq = None;
                    self.pending_max_seq = None;
                    self.pending_first_received_at = None;
                }
            }
            _ => {
                let mut iter = flushes.into_iter();
                if let Some(first) = iter.next() {
                    emitted.push(RemoteStreamFlush {
                        host_id: host_id.to_owned(),
                        thread_id: first.thread_id,
                        item_id: first.item_id,
                        kind: prev_kind,
                        delta: first.delta,
                        merged_chunks: first.merged_chunks,
                        min_seq: prev_min.unwrap_or(seq),
                        max_seq: prev_max.unwrap_or(seq),
                        first_received_at: prev_received_at.or(Some(received_at)),
                    });
                }
                for rest in iter {
                    emitted.push(RemoteStreamFlush {
                        host_id: host_id.to_owned(),
                        thread_id: rest.thread_id,
                        item_id: rest.item_id,
                        kind,
                        delta: rest.delta,
                        merged_chunks: rest.merged_chunks,
                        min_seq: seq,
                        max_seq: seq,
                        first_received_at: Some(received_at),
                    });
                }
                self.pending_kind = None;
                self.pending_min_seq = None;
                self.pending_max_seq = None;
                self.pending_first_received_at = None;
            }
        }
        emitted
    }

    pub fn poll_flush(&mut self, now_ms: u64) -> Option<RemoteStreamFlush> {
        let flush = self.batcher.poll_flush(now_ms)?;
        let kind = self.pending_kind.take()?;
        let min_seq = self.pending_min_seq.take().unwrap_or(0);
        let max_seq = self.pending_max_seq.take().unwrap_or(min_seq);
        let first_received_at = self.pending_first_received_at.take();
        let (host_id, _) = self.scope.as_ref()?.clone();
        Some(RemoteStreamFlush {
            host_id,
            thread_id: flush.thread_id,
            item_id: flush.item_id,
            kind,
            delta: flush.delta,
            merged_chunks: flush.merged_chunks,
            min_seq,
            max_seq,
            first_received_at,
        })
    }

    pub fn flush_now(&mut self) -> Option<RemoteStreamFlush> {
        let flush = self.batcher.flush_now()?;
        let kind = self.pending_kind.take()?;
        let min_seq = self.pending_min_seq.take().unwrap_or(0);
        let max_seq = self.pending_max_seq.take().unwrap_or(min_seq);
        let first_received_at = self.pending_first_received_at.take();
        let (host_id, _) = self.scope.as_ref()?.clone();
        Some(RemoteStreamFlush {
            host_id,
            thread_id: flush.thread_id,
            item_id: flush.item_id,
            kind,
            delta: flush.delta,
            merged_chunks: flush.merged_chunks,
            min_seq,
            max_seq,
            first_received_at,
        })
    }
}
