//! Per-message SB1 framing. Filtering always runs, even without a request.
use super::transcript::{is_fence_close, parse_fence_open};
use crate::store::{ThreadCreationMeta, ThreadLineage};
use ring::rand::{SecureRandom, SystemRandom};

const OPEN: &str = "⟦SB1:";
const CLOSE: &str = "⟦/SB1⟧";
const MAX_BYTES: usize = 1024;
const INSTRUCTION_START: &str = "\n\n[SB1]\n";
const INSTRUCTION_END: &str = "\n[/SB1]";

pub(crate) struct PredictionRequest {
    pub nonce: String,
    pub user_item_id: String,
    pub user_item_seq: i64,
}

impl PredictionRequest {
    pub fn new(user_item_id: &str, user_item_seq: i64) -> Option<Self> {
        let mut bytes = [0; 8];
        SystemRandom::new().fill(&mut bytes).ok()?;
        Some(Self {
            nonce: format!("{:016x}", u64::from_be_bytes(bytes)),
            user_item_id: user_item_id.to_owned(),
            user_item_seq,
        })
    }

    pub fn wire_prompt(&self, prompt: &str) -> String {
        format!("{prompt}{}", build_prediction_instruction(&self.nonce))
    }
}

pub(crate) fn eligible(
    requested_by_user: bool,
    meta: &ThreadCreationMeta,
    lineage: &ThreadLineage,
    db_confirmed_delegated_child: bool,
    steer_or_compacting: bool,
    content: &str,
) -> bool {
    requested_by_user
        && meta.creation_origin.is_user_initiated()
        && meta.automation_id.is_none()
        && meta.automation_run_id.is_none()
        && lineage.parent_thread_id.is_none()
        && lineage.delegation_request_id.is_none()
        && !db_confirmed_delegated_child
        && !steer_or_compacting
        && !content.split_whitespace().next().is_some_and(|first| {
            first
                .strip_prefix('/')
                .is_some_and(|name| !super::slash::has_command_path_separator(name))
        })
}

fn valid_nonce(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn build_prediction_instruction(nonce: &str) -> String {
    if !valid_nonce(nonce) {
        return String::new();
    }
    format!(
        r#"{INSTRUCTION_START}仅本轮预测用户下句。沿用用户叫法和口吻，每句含具体细节。最可能的在前，通常2句，每类至多1句，每句≤40字：
接着说：问进度、看效果、确认加要求或收单
问清楚：要白话、例子、实测或纠偏
往前推：接下一步交付，按需分工
术语只在贴切、省话且点明做法时用。禁套话、虚构、擅自授权。纯代码、严格格式或无好建议则省略。仅在最终正文后另起一行，无分类标签：
⟦SB1:{nonce}⟧["…","…"]⟦/SB1⟧{INSTRUCTION_END}"#
    )
}

pub fn strip_prediction_instruction(prompt: &str) -> String {
    let trimmed = prompt.trim_end();
    if !trimmed.ends_with("[/SB1]") {
        return prompt.to_owned();
    }
    // Only strip the exact private suffix; a discussion of the markers is ordinary text.
    if let Some((_, tail)) = trimmed.rsplit_once(OPEN)
        && let Some((nonce, _)) = tail.split_once('⟧')
        && valid_nonce(nonce)
    {
        let instruction = build_prediction_instruction(nonce);
        if let Some(body) = trimmed
            .strip_suffix(&instruction)
            .or_else(|| trimmed.strip_suffix(&instruction.replace('\n', "\r\n")))
        {
            return body.to_owned();
        }
    }
    prompt.to_owned()
}

/// Only for a compact native record explicitly flagged as truncated. A successful
/// full-text lookup replaces this fallback before import.
pub(crate) fn truncated_instruction_body(text: &str) -> Option<&str> {
    let (before, _) = text.rsplit_once("[SB1]")?;
    let body = before
        .strip_suffix("\n\n")
        .or_else(|| before.strip_suffix("\r\n\r\n"))?;
    // Compare the actual template, including a possibly partial random nonce.
    // Compact ACP logs can add an ellipsis at the truncation boundary.
    let fragment = text[body.len()..].trim_end_matches('…');
    let mut nonce = "0000000000000000".to_owned();
    if let Some((_, rest)) = fragment.split_once(OPEN) {
        let partial: String = rest.chars().take(16).collect();
        if !partial
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
        nonce.replace_range(..partial.len(), &partial);
    }
    let mut template = build_prediction_instruction(&nonce);
    if fragment.starts_with("\r\n") {
        template = template.replace('\n', "\r\n");
    }
    template.starts_with(fragment).then_some(body)
}

/// RPC diagnostics can quote wire text inline or with escaped line breaks. Strip
/// private tails before adding context or joining stderr lines. Never apply this
/// stricter rule to ordinary assistant messages or user input.
pub(crate) fn clean_diagnostic(text: &str) -> String {
    // Retain unrelated diagnostic lines after a standalone frame. Inline and
    // JSON-escaped echoes have no reliable body boundary, so discard their tail.
    let mut cleaned = sanitize_complete(text, None).visible_text;
    if let Some(end) = ["[SB1]", "[/SB1]", OPEN, CLOSE, "仅本轮预测用户下句。"]
        .into_iter()
        .filter_map(|marker| cleaned.find(marker))
        .min()
    {
        cleaned.truncate(cleaned[..end].trim_end().len());
    }
    cleaned
}

pub(crate) fn clean_stderr(lines: &[String]) -> String {
    clean_diagnostic(&lines.join("\n")).replace('\n', " ; ")
}

fn parse_candidates(json: &str) -> Vec<String> {
    const GENERIC: &[&str] = &[
        "好",
        "行",
        "没问题",
        "继续做",
        "接着做吧",
        "好的继续",
        "还有吗",
        "继续",
        "好的",
        "可以",
        "继续吧",
        "继续实现",
        "继续优化",
        "继续执行",
        "继续实现这个方案",
        "按这个方案执行",
        "帮我完善一下",
        "还有别的吗",
        "我已授权",
        "我已确认",
        "已经完成",
    ];
    let Ok(values) = serde_json::from_str::<Vec<String>>(json) else {
        return Vec::new();
    };
    let mut accepted = Vec::new();
    for raw in values {
        let text = raw.trim();
        let key: String = text
            .chars()
            .filter(|c| {
                !c.is_whitespace() && !c.is_ascii_punctuation() && !"，。！？、：；…～".contains(*c)
            })
            .collect();
        if key.is_empty()
            || raw.chars().count() > 40
            || raw
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            || text.contains(OPEN)
            || text.contains(CLOSE)
            || GENERIC.contains(&key.as_str())
            || accepted.iter().any(|s| s == text)
        {
            continue;
        }
        accepted.push(text.to_owned());
        if accepted.len() == 3 {
            break;
        }
    }
    accepted
}

#[derive(Clone, Default)]
enum State {
    Body,
    #[default]
    Probe,
    Hidden,
    AfterFrame,
}

#[derive(Clone, Default)]
pub struct PredictionFilter {
    state: State,
    utf8: Vec<u8>,
    newline: &'static str,
    cr: bool,
    fence: Option<(char, usize)>,
    fence_line: String,
    probe: String,
    payload: String,
    invalid: bool,
    quoted: bool,
    escaped: bool,
    close_len: usize,
    has_body: bool,
}

#[derive(Default)]
pub struct FilterResult {
    pub visible_text: String,
    pub candidates: Vec<String>,
}

impl PredictionFilter {
    pub fn tail_pending(&self) -> bool {
        matches!(self.state, State::Hidden | State::AfterFrame)
    }
    pub(crate) fn has_unfinished_frame(&self) -> bool {
        matches!(self.state, State::Hidden)
            || (matches!(self.state, State::Probe) && !self.probe.is_empty())
    }

    pub(crate) fn has_partial_close(&self) -> bool {
        self.close_len > 0
    }

    /// A detached probe may belong to an earlier ACP request. On mismatch let
    /// the caller route the new delta independently, without flushing the probe.
    pub(crate) fn push_continuation(&mut self, delta: &str) -> Option<String> {
        if matches!(self.state, State::Probe) {
            let mut trial = self.clone();
            for (i, c) in delta.char_indices() {
                if !trial.push(&delta[i..i + c.len_utf8()]).is_empty() {
                    return None;
                }
                if trial.tail_pending() {
                    break;
                }
            }
        }
        Some(self.push(delta))
    }

    /// Byte-oriented adapters may split a UTF-8 scalar. Never decode an incomplete
    /// sentinel as a replacement character, or flush it at EOF.
    pub fn push_bytes(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.utf8);
        bytes.extend_from_slice(chunk);
        match std::str::from_utf8(&bytes) {
            Ok(s) => self.push(s),
            Err(e) => {
                let (prefix, rest) = bytes.split_at(e.valid_up_to());
                if e.error_len().is_none() {
                    self.utf8.extend_from_slice(rest);
                }
                self.push(std::str::from_utf8(prefix).unwrap_or_default())
            }
        }
    }

    pub fn push(&mut self, delta: &str) -> String {
        let mut out = String::new();
        for c in delta.chars() {
            if self.cr {
                self.cr = false;
                if c == '\n' {
                    self.consume('\n', "\r\n", &mut out);
                    continue;
                }
                self.consume('\r', "", &mut out);
            }
            if c == '\r' {
                self.cr = true;
            } else {
                self.consume(c, "\n", &mut out);
            }
        }
        self.has_body |= !out.trim().is_empty();
        out
    }

    fn consume(&mut self, c: char, eol: &'static str, out: &mut String) {
        // Only an incomplete header ends at a newline. Once the full header
        // matched, even a leading line break belongs to the invalid hidden payload.
        if c == '\n' && matches!(self.state, State::Probe) && !self.probe.is_empty() {
            self.probe.clear();
            self.invalid = true;
            self.state = State::AfterFrame;
            return;
        }
        if matches!(self.state, State::Hidden) {
            // Keep scanning for the terminator even after a malformed or oversized payload.
            if matches!(c, '\n' | '\r') {
                self.invalid = true;
            }
            if !self.invalid {
                if self.payload.len() + c.len_utf8() <= MAX_BYTES + CLOSE.len() {
                    self.payload.push(c);
                } else {
                    self.invalid = true;
                }
            }
            // An embedded closing marker inside a JSON string is data. Never
            // release the rest of the array, even when the payload is too long.
            if self.quoted {
                if self.escaped {
                    self.escaped = false;
                } else if c == '\\' {
                    self.escaped = true;
                } else if c == '"' {
                    self.quoted = false;
                }
                return;
            }
            if c == '"' {
                self.quoted = true;
            }
            if CLOSE[self.close_len..].starts_with(c) {
                self.close_len += c.len_utf8();
                if self.close_len == CLOSE.len() {
                    self.state = State::AfterFrame;
                    self.close_len = 0;
                }
            } else {
                self.close_len = if c == '⟦' { c.len_utf8() } else { 0 };
            }
            return;
        }
        if matches!(self.state, State::AfterFrame) {
            if c.is_whitespace() {
                if c == '\n' {
                    self.newline = eol;
                }
                return;
            }
            self.payload.clear();
            self.probe.clear();
            self.invalid = false;
            self.state = State::Probe;
        }
        if matches!(self.state, State::Probe) && self.fence.is_none() && c != '\n' {
            self.probe.push(c);
            if OPEN.starts_with(&self.probe) {
                return;
            }
            if let Some(rest) = self.probe.strip_prefix(OPEN) {
                if rest.len() <= 16 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                {
                    return;
                }
                if rest.strip_suffix('⟧').is_some_and(valid_nonce) {
                    self.state = State::Hidden;
                    return;
                }
            }
            self.probe.pop();
        }
        out.push_str(self.newline);
        self.newline = "";
        out.push_str(&self.probe);
        self.probe.clear();
        if c == '\n' {
            if let Some((ch, len)) = self.fence {
                if is_fence_close(&self.fence_line, ch, len) {
                    self.fence = None;
                }
            } else if let Some((ch, len, _)) = parse_fence_open(&self.fence_line) {
                self.fence = Some((ch, len));
            }
            self.fence_line.clear();
            self.newline = eol;
            self.state = State::Probe;
        } else {
            if !self.fence_line.is_empty()
                || (matches!(self.state, State::Probe) && matches!(c, ' ' | '`' | '~'))
            {
                self.fence_line.push(c);
            }
            self.state = State::Body;
            out.push(c);
        }
    }

    /// Return only the unconsumed visible suffix. An unfinished probe or hidden
    /// frame is never flushed, including on stop/disconnect.
    pub fn finish(self, expected_nonce: Option<&str>) -> FilterResult {
        let mut result = FilterResult::default();
        if matches!(self.state, State::AfterFrame)
            && self.has_body
            && self.utf8.is_empty()
            && !self.invalid
            && let Some(nonce) = expected_nonce
            && self
                .probe
                .strip_prefix(OPEN)
                .and_then(|s| s.strip_suffix('⟧'))
                == Some(nonce)
            && let Some(payload) = self.payload.strip_suffix(CLOSE)
            && payload.as_bytes().len() <= MAX_BYTES
        {
            result.candidates = parse_candidates(payload);
        } else if !self.tail_pending() && self.probe.is_empty() {
            result.visible_text.push_str(self.newline);
            if self.cr {
                result.visible_text.push('\r');
            }
        }
        result
    }
}

pub fn sanitize_complete(text: &str, expected_nonce: Option<&str>) -> FilterResult {
    if !text.contains('⟦') {
        return FilterResult {
            visible_text: text.to_owned(),
            candidates: Vec::new(),
        };
    }
    let mut filter = PredictionFilter::default();
    let mut visible_text = filter.push(text);
    let mut result = filter.finish(expected_nonce);
    visible_text.push_str(&result.visible_text);
    result.visible_text = visible_text;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ThreadCreationOrigin::*;

    const NONCE: &str = "17d4f30ac8ab0123";
    const FRAME: &str = "⟦SB1:17d4f30ac8ab0123⟧[\"看看边界\",\"测过没？\"]⟦/SB1⟧";

    #[test]
    fn no_frame_bytes_escape_at_any_utf8_split() {
        let input = format!("正文\r\n{FRAME}\r\n");
        for cut in 0..=input.len() {
            let mut filter = PredictionFilter::default();
            let (first, second) = input.as_bytes().split_at(cut);
            let mut body = filter.push_bytes(first);
            assert!("正文".starts_with(&body));
            body.push_str(&filter.push_bytes(second));
            assert_eq!(body, "正文");
            assert!(filter.tail_pending());
            let result = filter.finish(Some(NONCE));
            assert_eq!(result.visible_text, "");
            assert_eq!(result.candidates, ["看看边界", "测过没？"]);
        }
        let mut filter = PredictionFilter::default();
        assert_eq!(filter.push("正文\n"), "正文");
        for b in FRAME.as_bytes() {
            assert!(filter.push_bytes(&[*b]).is_empty());
        }
        assert_eq!(filter.finish(Some(NONCE)).candidates.len(), 2);
    }

    #[test]
    fn fences_inline_literals_and_false_prefixes_survive() {
        for fence in ["````", "  ~~~"] {
            let body = format!("{fence}rust\n{FRAME}\n{fence}\n示例 {FRAME}\n⟦SB1:example⟧\n");
            let mut filter = PredictionFilter::default();
            let mut out = String::new();
            for ch in body.chars() {
                out.push_str(&filter.push(&ch.to_string()));
            }
            out.push_str(&filter.finish(None).visible_text);
            assert_eq!(out, body);
            let result = sanitize_complete(&format!("{body}\n{FRAME}"), Some(NONCE));
            assert_eq!(result.visible_text, body);
            assert_eq!(result.candidates.len(), 2);
        }
    }

    #[test]
    fn diagnostic_wire_echo_and_stderr_are_cleaned_before_joining() {
        let wire = format!("RPC: 问题{} (code 1)", build_prediction_instruction(NONCE));
        assert_eq!(clean_diagnostic(&wire), "RPC: 问题");
        let escaped = serde_json::to_string(&wire).unwrap();
        assert!(!clean_diagnostic(&escaped).contains("SB1"));
        assert_eq!(
            clean_stderr(&["first".into(), "last".into(), FRAME.into()]),
            "first ; last"
        );
        assert_eq!(clean_stderr(&["first".into(), "⟦SB1:17".into()]), "first");
        assert_eq!(
            clean_stderr(&["first".into(), FRAME.into(), "last".into()]),
            "first ; last"
        );
    }

    #[test]
    fn truncated_header_before_lf_or_crlf_never_reaches_body() {
        let header = format!("{OPEN}{NONCE}⟧");
        for cut in header.char_indices().skip(1).map(|(i, _)| i) {
            for eol in ["\n", "\r\n"] {
                for rest in ["", "后续正文"] {
                    let raw = format!("正文{eol}{}{eol}{rest}", &header[..cut]);
                    let expected = if rest.is_empty() {
                        "正文".to_string()
                    } else {
                        format!("正文{eol}{rest}")
                    };
                    let mut filter = PredictionFilter::default();
                    let mut streamed = String::new();
                    for ch in raw.chars() {
                        streamed.push_str(&filter.push(&ch.to_string()));
                        assert!(
                            expected.starts_with(&streamed),
                            "{raw:?} leaked {streamed:?}"
                        );
                    }
                    assert_eq!(streamed, expected);
                    assert!(filter.finish(Some(NONCE)).candidates.is_empty());
                    assert_eq!(sanitize_complete(&raw, Some(NONCE)).visible_text, expected);
                }
            }
        }
        for literal in ["讨论 ⟦SB1:123\n", "⟦SB1:xyz\n", "~~~\n⟦SB\n~~~\n"] {
            assert_eq!(sanitize_complete(literal, None).visible_text, literal);
        }
    }

    #[test]
    fn newline_after_complete_header_hides_payload_until_close_or_eof() {
        for eol in ["\n", "\r\n"] {
            for tail in [
                r#"["查看详细日志"]⟦/SB1⟧"#,
                r#"["查看详细日志"]"#,
                "尚未闭合",
            ] {
                let raw = format!("正文{eol}{OPEN}{NONCE}⟧{eol}{tail}");
                let mut stream = PredictionFilter::default();
                let mut visible = String::new();
                for byte in raw.as_bytes() {
                    visible.push_str(&stream.push_bytes(std::slice::from_ref(byte)));
                    assert!("正文".starts_with(&visible));
                }
                let finished = stream.finish(Some(NONCE));
                assert!(finished.candidates.is_empty());
                assert_eq!(visible + &finished.visible_text, "正文");
                let clean = sanitize_complete(&raw, Some(NONCE));
                assert_eq!(clean.visible_text, "正文");
                assert!(clean.candidates.is_empty());
                assert_eq!(clean_diagnostic(&raw), "正文");
            }
        }
    }

    #[test]
    fn truncated_instruction_matches_only_a_real_template_prefix() {
        let suffix = build_prediction_instruction(NONCE);
        for normalized in [suffix.clone(), suffix.replace('\n', "\r\n")] {
            for (cut, _) in normalized.char_indices() {
                let fragment = &normalized[..cut];
                if fragment.contains("[SB1]") {
                    let prompt = format!("原始问题{fragment}");
                    assert_eq!(
                        truncated_instruction_body(&prompt),
                        Some("原始问题"),
                        "{prompt:?}"
                    );
                    assert_eq!(strip_prediction_instruction(&prompt), prompt);
                }
            }
        }
        assert!(truncated_instruction_body("讨论\n\n[SB1]\n仅本轮预测用户的成本").is_none());
    }

    #[test]
    fn generic_punctuation_variants_do_not_displace_specific_suggestions() {
        assert_eq!(
            candidates(
                r#"["好", "行。", "没问题！", "继续做", "接着做吧", "好的，继续", "好的, 继续!", "还有吗？", "继续，补上回归"]"#
            ),
            ["继续，补上回归"]
        );
    }

    #[test]
    fn truncation_never_flushes_a_probe_or_hidden_payload() {
        for (i, _) in FRAME.char_indices().skip(1) {
            for ending in ["", "\n", "\r\n"] {
                let text = format!("已输出\n{}{ending}", &FRAME[..i]);
                let result = sanitize_complete(&text, Some(NONCE));
                assert_eq!(result.visible_text, "已输出");
                assert!(result.candidates.is_empty());
                let mut stream = PredictionFilter::default();
                let mut visible = String::new();
                for byte in text.as_bytes() {
                    visible.push_str(&stream.push_bytes(std::slice::from_ref(byte)));
                    assert!("已输出".starts_with(&visible));
                }
                visible.push_str(&stream.finish(Some(NONCE)).visible_text);
                assert_eq!(visible, "已输出");
            }
        }
    }

    #[test]
    fn stale_disabled_and_bodyless_frames_are_hidden_without_acceptance() {
        for nonce in [None, Some("ffffffffffffffff")] {
            let result = sanitize_complete(&format!("答复\n{FRAME}"), nonce);
            assert_eq!(result.visible_text, "答复");
            assert!(result.candidates.is_empty());
        }
        for text in [FRAME.to_owned(), format!(" \n{FRAME}")] {
            let result = sanitize_complete(&text, Some(NONCE));
            assert!(result.visible_text.trim().is_empty());
            assert!(result.candidates.is_empty());
        }
    }

    #[test]
    fn later_body_invalidates_the_tail_and_resumes_streaming() {
        let mut filter = PredictionFilter::default();
        assert_eq!(filter.push(&format!("答复\n{FRAME}")), "答复");
        assert!(filter.tail_pending());
        assert_eq!(filter.push("\n还有正文"), "\n还有正文");
        assert!(!filter.tail_pending());
        assert!(filter.finish(Some(NONCE)).candidates.is_empty());
    }

    fn candidates(payload: &str) -> Vec<String> {
        let input = format!("答复\n⟦SB1:{NONCE}⟧{payload}⟦/SB1⟧");
        let result = sanitize_complete(&input, Some(NONCE));
        assert_eq!(result.visible_text, "答复");
        result.candidates
    }

    #[test]
    fn validates_unicode_count_controls_quality_and_priority() {
        let limit = "字".repeat(40);
        let payload = serde_json::json!([
            "",
            " ",
            "a\nb",
            "a\rb",
            "a\tb",
            "\u{7f}",
            "继续！",
            "⟦SB1:模仿",
            format!("{limit}字"),
            limit,
            "先看日志",
            "先看日志",
            "继续，补上回归",
            "第四条"
        ]);
        assert_eq!(
            candidates(&payload.to_string()),
            [limit, "先看日志".into(), "继续，补上回归".into()]
        );
        assert!(candidates("[]").is_empty());
        assert!(candidates("[1]").is_empty());
        assert_eq!(candidates(r#"["⟦/SB1⟧","看具体结果"]"#), ["看具体结果"]);
        assert!(candidates("[\"多行\",\n\"不合规\"]").is_empty());
        assert!(candidates("invalid").is_empty());
    }

    #[test]
    fn payload_limit_is_bytes_and_overflow_does_not_leak() {
        let mut payload = r#"["问下进展"]"#.to_string();
        payload.push_str(&" ".repeat(1024 - payload.len()));
        assert_eq!(candidates(&payload), ["问下进展"]);
        payload.push(' ');
        assert!(candidates(&payload).is_empty());
        assert!(candidates(&"长".repeat(10000)).is_empty());
    }

    #[test]
    fn instruction_roundtrip_preserves_the_exact_display_prompt() {
        let prompt = "原始问题\n\n[SB1]\n  ";
        let req = PredictionRequest::new("u", 42).unwrap();
        assert!(valid_nonce(&req.nonce));
        let wire = req.wire_prompt(prompt);
        assert!(wire.contains(&format!("⟦SB1:{}⟧[\"…\",\"…\"]⟦/SB1⟧", req.nonce)));
        assert_eq!(strip_prediction_instruction(&wire), prompt);
        let windows = req.wire_prompt("原始问题").replace('\n', "\r\n");
        assert_eq!(strip_prediction_instruction(&windows), "原始问题");
        assert_eq!(strip_prediction_instruction(prompt), prompt);
        assert_eq!(
            strip_prediction_instruction(&format!("示例\n{FRAME}")),
            format!("示例\n{FRAME}")
        );
    }

    #[test]
    fn requires_explicit_request_and_verified_top_level_human_turn() {
        let root = ThreadLineage::default();
        for origin in [
            UserLocal,
            UserFork,
            UserPeer,
            Delegated,
            ScheduledOnce,
            ScheduledRepeat,
            Automation,
            Imported,
            Unknown,
        ] {
            let meta = ThreadCreationMeta::from_origin(origin);
            assert_eq!(
                eligible(true, &meta, &root, false, false, "问题"),
                matches!(origin, UserLocal | UserFork | UserPeer)
            );
        }
        let mut meta = ThreadCreationMeta::from_origin(UserLocal);
        assert!(!eligible(false, &meta, &root, false, false, "问题"));
        assert!(!eligible(true, &meta, &root, true, false, "问题"));
        assert!(!eligible(true, &meta, &root, false, true, "steer"));
        assert!(!eligible(true, &meta, &root, false, false, " /compact"));
        assert!(!eligible(true, &meta, &root, false, false, "/help"));
        assert!(!eligible(
            true,
            &meta,
            &root,
            false,
            false,
            "/compact 保留测试"
        ));
        assert!(eligible(
            true,
            &meta,
            &root,
            false,
            false,
            "/tmp/log 里有什么？"
        ));
        let mut child = root.clone();
        child.parent_thread_id = Some("p".into());
        assert!(!eligible(true, &meta, &child, false, false, "问题"));
        child.parent_thread_id = None;
        child.delegation_request_id = Some("d".into());
        assert!(!eligible(true, &meta, &child, false, false, "问题"));
        meta.automation_id = Some("a".into());
        assert!(!eligible(true, &meta, &root, false, false, "问题"));
        meta.automation_id = None;
        meta.automation_run_id = Some("r".into());
        assert!(!eligible(true, &meta, &root, false, false, "问题"));
    }
}
