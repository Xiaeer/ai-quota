use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use chrono::DateTime;
use regex::Regex;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    collect_with_retry, digest_to_hex, file_identity, file_mtime_ms, normalize_prefix_path,
    normalize_scope_path, sha256_hex, AppendCache, FileRecheck, LogFilePlan, ProviderScanOutput,
    QuotaProvider, ScanBatch, ScanPolicy,
};
use crate::config::CodexConfig;
use crate::ledger::{Ledger, ScanScope};
use crate::model::{
    ProviderId, QuotaBucketKind, QuotaSnapshot, QuotaSourceKind, ScanCheckpoint, ServiceTier,
    UsageEvent, WindowKind,
};

pub const JSONL_SOFT_LINE_BYTES: usize = 1024 * 1024;
pub use super::JSONL_HARD_LINE_BYTES;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const MAX_TIMING_ITEMS: usize = 256;
pub const FIVE_HOUR_WINDOW_MINS: i64 = 300;
pub const WEEKLY_WINDOW_MINS: i64 = 10_080;

// ============================================================================
// Bucket Association Rules
// ============================================================================

fn canonical_identity(value: &str) -> String {
    static DATE_SUFFIX_RE: OnceLock<Regex> = OnceLock::new();
    let re = DATE_SUFFIX_RE.get_or_init(|| Regex::new(r"-\d{4}-\d{2}-\d{2}$").unwrap());
    let mut out = String::with_capacity(value.len());
    let mut prev_dash = false;
    for ch in value.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower == '_' || lower.is_whitespace() || lower == '-' {
            if !prev_dash && !out.is_empty() {
                out.push('-');
                prev_dash = true;
            }
        } else {
            out.push(lower);
            prev_dash = false;
        }
    }
    let trimmed = out.trim_end_matches('-');
    re.replace(trimmed, "").into_owned()
}

pub fn quota_bucket_kind(
    limit_id: &str,
    limit_name: Option<&str>,
    is_account_primary: bool,
) -> QuotaBucketKind {
    let lower = limit_id.to_ascii_lowercase();
    if lower.starts_with("imagegen_") {
        return QuotaBucketKind::Other;
    }
    if is_account_primary || lower == "codex" || lower == "premium" {
        return QuotaBucketKind::Account;
    }
    if lower == "codex_bengalfox" {
        return QuotaBucketKind::Model;
    }
    let canon_name = limit_name.map(canonical_identity).unwrap_or_default();
    if canon_name.starts_with("gpt-") || canon_name.contains("codex-spark") {
        QuotaBucketKind::Model
    } else {
        QuotaBucketKind::Other
    }
}

pub fn model_matches_quota_bucket(
    model: &str,
    limit_id: &str,
    limit_name: Option<&str>,
    bucket_kind: QuotaBucketKind,
) -> bool {
    if bucket_kind != QuotaBucketKind::Model {
        return false;
    }
    let candidate = canonical_identity(model);
    let lower_id = limit_id.to_ascii_lowercase();
    if lower_id == "codex_bengalfox"
        && ["gpt-5.3-codex-spark", "codex-spark", "codex_bengalfox"]
            .iter()
            .any(|alias| canonical_identity(alias) == candidate)
    {
        return true;
    }
    if canonical_identity(limit_id) == candidate {
        return true;
    }
    limit_name.is_some_and(|n| canonical_identity(n) == candidate)
}

pub fn attributable_limit_ids(model: &str, snapshots: &[QuotaSnapshot]) -> Vec<String> {
    if snapshots.is_empty() {
        return vec!["codex".to_string()];
    }
    let mut seen = BTreeSet::new();
    for snap in snapshots {
        if snap.bucket_kind == QuotaBucketKind::Account
            || (snap.bucket_kind == QuotaBucketKind::Model
                && model_matches_quota_bucket(
                    model,
                    &snap.bucket_id,
                    snap.bucket_label.as_deref(),
                    snap.bucket_kind,
                ))
        {
            seen.insert(snap.bucket_id.clone());
        }
    }
    seen.into_iter().collect()
}

// ============================================================================
// Streaming JSONL Line Buffer with 1 MiB Soft / 16 MiB Hard Memory Guard
// ============================================================================

pub fn is_potentially_relevant_rollout_line(prefix: &str) -> bool {
    static ALLOWED_EVENT_RE: OnceLock<Regex> = OnceLock::new();
    static ASSISTANT_ROLE_RE: OnceLock<Regex> = OnceLock::new();
    let allowed = ALLOWED_EVENT_RE.get_or_init(|| {
        Regex::new(
            r#""type"\s*:\s*"(?:session_meta|inter_agent_communication_metadata|turn_context|thread_settings_applied|token_count|token_usage_record|task_started|task_complete|turn_aborted|compacted|compaction|response_item|item_completed|function_call|custom_tool_call|function_call_output|custom_tool_call_output|reasoning)""#,
        )
        .unwrap()
    });
    let assistant =
        ASSISTANT_ROLE_RE.get_or_init(|| Regex::new(r#""role"\s*:\s*"assistant""#).unwrap());
    allowed.is_match(prefix) || assistant.is_match(prefix)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscardReason {
    Irrelevant,
    Oversized,
}

pub struct JsonlLineBuffer {
    soft_limit: usize,
    hard_limit: usize,
    buf: Vec<u8>,
    discard: Option<DiscardReason>,
    retained_past_soft: bool,
}

impl Default for JsonlLineBuffer {
    fn default() -> Self {
        Self::new(JSONL_SOFT_LINE_BYTES, JSONL_HARD_LINE_BYTES)
    }
}

impl JsonlLineBuffer {
    pub fn new(soft_limit: usize, hard_limit: usize) -> Self {
        Self {
            soft_limit,
            hard_limit,
            buf: Vec::new(),
            discard: None,
            retained_past_soft: false,
        }
    }

    pub fn push<F>(&mut self, chunk: &[u8], absolute_start_offset: u64, mut consume: F)
    where
        F: FnMut(Option<String>, u64),
    {
        self.push_borrowed(chunk, absolute_start_offset, |line, end| {
            consume(line.map(str::to_owned), end)
        });
    }

    fn push_borrowed<F>(&mut self, chunk: &[u8], absolute_start_offset: u64, mut consume: F)
    where
        F: FnMut(Option<&str>, u64),
    {
        let mut start = 0usize;
        while let Some(rel_nl) = chunk[start..].iter().position(|&b| b == b'\n') {
            let nl = start + rel_nl;
            let seg = &chunk[start..nl];
            let end_offset = absolute_start_offset + (nl as u64) + 1;
            self.finish_line(seg, end_offset, &mut consume);
            start = nl + 1;
        }
        if start < chunk.len() {
            self.append_incomplete(&chunk[start..]);
        }
    }

    fn finish_line<F>(&mut self, seg: &[u8], end_offset: u64, consume: &mut F)
    where
        F: FnMut(Option<&str>, u64),
    {
        if let Some(reason) = self.discard.take() {
            self.buf.clear();
            self.retained_past_soft = false;
            match reason {
                DiscardReason::Oversized => consume(None, end_offset),
                DiscardReason::Irrelevant => consume(Some(""), end_offset),
            }
            return;
        }
        let total = self.buf.len() + seg.len();
        if total > self.hard_limit {
            self.buf.clear();
            self.retained_past_soft = false;
            consume(None, end_offset);
            return;
        }
        if !self.retained_past_soft && total > self.soft_limit && !self.check_retain(seg) {
            self.buf.clear();
            self.retained_past_soft = false;
            consume(Some(""), end_offset);
            return;
        }
        let line_bytes = if self.buf.is_empty() {
            seg
        } else {
            self.buf.extend_from_slice(seg);
            &self.buf
        };
        self.retained_past_soft = false;
        let trimmed = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
        consume(Some(&String::from_utf8_lossy(trimmed)), end_offset);
        self.buf.clear();
    }

    fn append_incomplete(&mut self, seg: &[u8]) {
        if self.discard.is_some() {
            return;
        }
        let total = self.buf.len() + seg.len();
        if total > self.hard_limit {
            self.buf.clear();
            self.discard = Some(DiscardReason::Oversized);
            return;
        }
        if !self.retained_past_soft && total > self.soft_limit {
            if !self.check_retain(seg) {
                self.buf.clear();
                self.discard = Some(DiscardReason::Irrelevant);
                return;
            }
            self.retained_past_soft = true;
        }
        self.buf.extend_from_slice(seg);
    }

    fn check_retain(&mut self, seg: &[u8]) -> bool {
        let prefix_len = self.soft_limit.min(self.buf.len() + seg.len());
        let mut prefix_bytes = Vec::with_capacity(prefix_len);
        let from_buf = self.buf.len().min(prefix_len);
        prefix_bytes.extend_from_slice(&self.buf[..from_buf]);
        if from_buf < prefix_len {
            let need = prefix_len - from_buf;
            prefix_bytes.extend_from_slice(&seg[..need.min(seg.len())]);
        }
        let prefix = String::from_utf8_lossy(&prefix_bytes);
        let retain = is_potentially_relevant_rollout_line(&prefix);
        if retain {
            self.retained_past_soft = true;
        }
        retain
    }
}

// ============================================================================
// OutputItemTiming & RequestTiming
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OutputInterval {
    id: Option<String>,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutputItemTimingState {
    lower_bound_ms: Option<f64>,
    turn_id: Option<String>,
    invalid: bool,
    completed: bool,
    items: Vec<OutputInterval>,
    lifecycles: Vec<OutputInterval>,
}

impl OutputItemTimingState {
    fn reset(&mut self, lower_bound_ms: Option<f64>, turn_id: Option<String>) {
        self.lower_bound_ms = lower_bound_ms;
        self.turn_id = turn_id;
        self.invalid = false;
        self.completed = false;
        self.items.clear();
        self.lifecycles.clear();
    }

    fn invalidate(&mut self) {
        self.invalid = true;
    }

    fn boundary(&mut self, timestamp_ms: Option<f64>) {
        if self.items.is_empty() && !self.completed {
            if let Some(ts) = timestamp_ms {
                self.lower_bound_ms = Some(match self.lower_bound_ms {
                    Some(prev) => prev.max(ts),
                    None => ts,
                });
            }
        }
    }

    fn generated(
        &mut self,
        id: Option<String>,
        create_time_secs: Option<f64>,
        end_ms: Option<f64>,
        turn_id: Option<String>,
    ) {
        if self.completed
            || (turn_id.is_some() && self.turn_id.is_some() && turn_id != self.turn_id)
        {
            self.invalidate();
        }
        let start_ms = create_time_secs.map(|s| s * 1_000.0);
        if let Some(ref item_id) = id {
            if let Some(prev) = self
                .items
                .iter()
                .find(|c| c.id.as_deref() == Some(item_id.as_str()))
            {
                if prev.start_ms != start_ms || prev.end_ms != end_ms {
                    self.invalidate();
                }
                return;
            }
        }
        if self.items.len() >= MAX_TIMING_ITEMS
            || id.as_ref().is_some_and(|s| s.is_empty() || s.len() > 256)
            || turn_id
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 256)
        {
            self.invalidate();
            return;
        }
        if self.turn_id.is_none() && turn_id.is_some() {
            self.turn_id = turn_id;
        }
        self.items.push(OutputInterval {
            id,
            start_ms,
            end_ms,
        });
    }

    fn lifecycle(
        &mut self,
        id: String,
        start_ms: Option<f64>,
        end_ms: Option<f64>,
        observed_at_ms: Option<f64>,
    ) {
        let (Some(s), Some(e), Some(obs)) = (start_ms, end_ms, observed_at_ms) else {
            return;
        };
        if id.is_empty() || id.len() > 256 || !s.is_finite() || !e.is_finite() || s >= e || e > obs
        {
            return;
        }
        if let Some(prev) = self
            .lifecycles
            .iter()
            .find(|c| c.id.as_deref() == Some(id.as_str()))
        {
            if prev.start_ms != Some(s) || prev.end_ms != Some(e) {
                self.invalidate();
            }
        } else if self.lifecycles.len() < MAX_TIMING_ITEMS {
            self.lifecycles.push(OutputInterval {
                id: Some(id),
                start_ms: Some(s),
                end_ms: Some(e),
            });
        } else {
            self.invalidate();
        }
    }

    fn completed(&mut self, turn_id: Option<String>) {
        if turn_id.is_some() && self.turn_id.is_some() && turn_id != self.turn_id {
            self.invalidate();
        }
        self.completed = true;
    }

    fn duration(&self, timestamp_ms: f64) -> Option<f64> {
        let lower = self.lower_bound_ms?;
        if self.invalid || self.items.is_empty() {
            return None;
        }
        let valid = |cand: &OutputInterval| -> Option<(f64, f64)> {
            let (s, e) = (cand.start_ms?, cand.end_ms?);
            if s.is_finite() && e.is_finite() && s >= lower && s < e && e <= timestamp_ms {
                Some((s, e))
            } else {
                None
            }
        };
        let mut intervals: Vec<(f64, f64)> = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let lifecycle = item
                .id
                .as_deref()
                .and_then(|id| self.lifecycles.iter().find(|c| c.id.as_deref() == Some(id)));
            let chosen = lifecycle.and_then(valid).or_else(|| valid(item))?;
            intervals.push(chosen);
        }
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut total = 0.0;
        let (mut cur_s, mut cur_e) = intervals[0];
        for (ns, ne) in intervals.into_iter().skip(1) {
            if ns <= cur_e {
                cur_e = cur_e.max(ne);
            } else {
                total += cur_e - cur_s;
                cur_s = ns;
                cur_e = ne;
            }
        }
        total += cur_e - cur_s;
        if total.is_finite() && total > 0.0 {
            Some(total)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RequestTimingState {
    next_start_ms: Option<f64>,
    request_start_ms: Option<f64>,
    response_end_ms: Option<f64>,
    response_usage_signature: Option<String>,
    pending_tool_call_ids: Vec<String>,
    output_timing: OutputItemTimingState,
}

impl RequestTimingState {
    fn reset(&mut self, start_ms: Option<f64>, turn_id: Option<String>) {
        self.next_start_ms = start_ms;
        self.request_start_ms = None;
        self.response_end_ms = None;
        self.response_usage_signature = None;
        self.pending_tool_call_ids.clear();
        self.output_timing.reset(start_ms, turn_id);
    }

    fn generated(&mut self, timestamp_ms: Option<f64>, call_id: Option<String>) {
        if self.request_start_ms.is_none() {
            self.request_start_ms = self.next_start_ms;
            self.next_start_ms = None;
        }
        self.response_end_ms = timestamp_ms;
        if let Some(cid) = call_id {
            if !self.pending_tool_call_ids.contains(&cid) {
                self.pending_tool_call_ids.push(cid);
            }
        }
    }

    fn usage_completed(&mut self, timestamp_ms: Option<f64>, signature: String) {
        if self.response_end_ms.is_none() {
            self.generated(timestamp_ms, None);
        }
        self.response_usage_signature = Some(signature);
    }

    fn tool_completed(&mut self, timestamp_ms: Option<f64>, call_id: Option<String>) {
        let known = call_id
            .as_ref()
            .is_some_and(|cid| self.pending_tool_call_ids.contains(cid));
        if let Some(ref cid) = call_id {
            self.pending_tool_call_ids.retain(|id| id != cid);
        }
        self.next_start_ms = if known && self.pending_tool_call_ids.is_empty() {
            timestamp_ms
        } else {
            None
        };
        if self.next_start_ms.is_some() {
            self.output_timing.boundary(self.next_start_ms);
        }
    }

    fn consume(&mut self, timestamp_ms: f64, signature: &str) -> (Option<f64>, Option<i64>) {
        if self.response_end_ms.is_none() {
            self.next_start_ms = None;
        }
        let resp_end = self.response_end_ms;
        let duration_ms = match (self.request_start_ms, self.response_end_ms) {
            (Some(s), Some(e))
                if e <= timestamp_ms
                    && (self.response_usage_signature.is_none()
                        || self.response_usage_signature.as_deref() == Some(signature)) =>
            {
                let d = e - s;
                if d.is_finite() && d > 0.0 {
                    Some(d)
                } else {
                    None
                }
            }
            _ => None,
        };
        let turn_id = self.output_timing.turn_id.clone();
        self.request_start_ms = None;
        self.response_end_ms = None;
        self.response_usage_signature = None;
        self.output_timing.reset(Some(timestamp_ms), turn_id);
        let recorded_end = if duration_ms.is_some() {
            resp_end.map(|v| v.round() as i64)
        } else {
            None
        };
        (duration_ms, recorded_end)
    }
}

// ============================================================================
// Stateful RolloutLineParser
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutStreamPhase {
    #[default]
    AwaitingSessionMeta,
    SuppressingReplay,
    Live,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexParserState {
    pub current_model: String,
    pub current_service_tier: ServiceTier,
    pub previous_total_usage_signature: Option<String>,
    pub stream_phase: RolloutStreamPhase,
    pub request_timing: RequestTimingState,
    /// Preserves occurrence ordinals for identical same-ms token fingerprints (prevents ID collision).
    #[serde(default)]
    pub seen_identity_counts: HashMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_identity_ms: Option<i64>,
    /// Content anchor hash over `[0..byte_offset]` to detect in-place rewrites that grow the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_len: Option<u64>,
}

impl Default for CodexParserState {
    fn default() -> Self {
        Self {
            current_model: "unknown".to_string(),
            current_service_tier: ServiceTier::Unknown,
            previous_total_usage_signature: None,
            stream_phase: RolloutStreamPhase::AwaitingSessionMeta,
            request_timing: RequestTimingState::default(),
            seen_identity_counts: HashMap::new(),
            anchor_hash: None,
            last_identity_ms: None,
            partial_len: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct ParsedRolloutLine {
    pub events: Vec<UsageEvent>,
    pub snapshots: Vec<QuotaSnapshot>,
    pub malformed: bool,
    pub invalid_record: bool,
}

#[derive(Debug, Clone, Copy)]
struct RawCodexUsage {
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
    reasoning_output_tokens: u64,
    total_tokens: u64,
}

impl RawCodexUsage {
    fn signature(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}:{}",
            self.input_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens
        )
    }
}

// Large response items can contain megabytes of code, tool output or
// reasoning. Deserialize just the timing fields for well-known shapes.
// Unknown schema variants still go through the compatibility parser.
#[derive(Deserialize, Serialize)]
struct ResponseTimingRow {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, alias = "created_at", alias = "createdAt")]
    timestamp: Value,
    payload: ResponseTimingPayload,
}

#[derive(Deserialize, Serialize)]
struct ResponseTimingPayload {
    #[serde(rename = "type")]
    kind: String,
    role: Option<String>,
    id: Option<String>,
    #[serde(alias = "callId")]
    call_id: Option<String>,
    internal_chat_message_metadata_passthrough: Option<Value>,
}

fn parse_rollout_row(line: &str) -> serde_json::Result<Value> {
    if line.len() > 4096 && line.contains("\"response_item\"") {
        if let Ok(row) = serde_json::from_str::<ResponseTimingRow>(line) {
            if row.kind == "response_item"
                && matches!(
                    row.payload.kind.as_str(),
                    "message"
                        | "reasoning"
                        | "function_call"
                        | "custom_tool_call"
                        | "function_call_output"
                        | "custom_tool_call_output"
                )
            {
                return serde_json::to_value(row);
            }
        }
    }
    serde_json::from_str(line)
}

impl CodexParserState {
    // Only equal timestamps can share a fingerprint. Older timestamps in a
    // later batch require a complete group replay, including archived copies.
    fn compact_ordinals(&mut self, events: &[UsageEvent]) -> bool {
        let Some(latest) = events.iter().map(|ev| ev.timestamp_ms).max() else {
            return true;
        };
        if let Some(previous) = self.last_identity_ms {
            if events.iter().any(|ev| ev.timestamp_ms < previous) {
                return false;
            }
        }
        if self.last_identity_ms != Some(latest) {
            let mut tail = HashMap::new();
            for event in events.iter().filter(|ev| ev.timestamp_ms == latest) {
                // IDs use cdx:<scope>:<fingerprint>[#ordinal].
                let id = event.id.rsplit(':').next().unwrap_or_default();
                let base = id.split_once('#').map_or(id, |(hash, _)| hash);
                if let Some(count) = self.seen_identity_counts.remove(base) {
                    tail.insert(base.to_owned(), count);
                }
            }
            self.seen_identity_counts = tail;
        }
        self.last_identity_ms = Some(latest);
        true
    }

    pub fn parse_line(
        &mut self,
        line: &str,
        source_path: &str,
        source_line: u64,
    ) -> ParsedRolloutLine {
        self.parse_line_scoped("default", line, source_path, source_line)
    }

    pub fn parse_line_scoped(
        &mut self,
        scope_key: &str,
        line: &str,
        source_path: &str,
        source_line: u64,
    ) -> ParsedRolloutLine {
        if line.is_empty() || !is_potentially_relevant_rollout_line(line) {
            return ParsedRolloutLine::default();
        }

        let parsed: Value = match parse_rollout_row(line) {
            Ok(v) if v.is_object() => v,
            _ => {
                if self.stream_phase == RolloutStreamPhase::AwaitingSessionMeta
                    && looks_like_subagent_session_meta(line)
                {
                    self.stream_phase = RolloutStreamPhase::SuppressingReplay;
                }
                return ParsedRolloutLine {
                    malformed: true,
                    ..Default::default()
                };
            }
        };

        let row = parsed.as_object().unwrap();
        let payload = row.get("payload").and_then(Value::as_object);
        let row_type = str_at(row, &["type"]);

        if row_type.as_deref() == Some("session_meta") {
            if self.stream_phase != RolloutStreamPhase::AwaitingSessionMeta {
                return ParsedRolloutLine::default();
            }
            let Some(p) = payload else {
                if looks_like_subagent_session_meta(line) {
                    self.stream_phase = RolloutStreamPhase::SuppressingReplay;
                }
                return ParsedRolloutLine {
                    malformed: true,
                    ..Default::default()
                };
            };
            let (phase, malformed) = initial_phase_from_session_meta(p);
            self.stream_phase = phase;
            return ParsedRolloutLine {
                malformed,
                ..Default::default()
            };
        }

        if row_type.as_deref() == Some("inter_agent_communication_metadata") {
            if self.stream_phase != RolloutStreamPhase::SuppressingReplay {
                return ParsedRolloutLine::default();
            }
            let Some(p) = payload else {
                return ParsedRolloutLine {
                    malformed: true,
                    ..Default::default()
                };
            };
            let Some(trigger) = p.get("trigger_turn").and_then(Value::as_bool) else {
                return ParsedRolloutLine {
                    malformed: true,
                    ..Default::default()
                };
            };
            if trigger {
                self.stream_phase = RolloutStreamPhase::Live;
                self.request_timing.reset(None, None);
            }
            return ParsedRolloutLine::default();
        }

        let event_type = payload
            .and_then(|p| str_at(p, &["type"]))
            .or_else(|| row_type.clone());
        let timestamp_ms =
            parse_timestamp_ms(val_at(row, &["timestamp", "created_at", "createdAt"]));
        let ts_f64 = timestamp_ms.map(|v| v as f64);

        if self.stream_phase != RolloutStreamPhase::SuppressingReplay {
            match event_type.as_deref() {
                Some("task_started") | Some("turn_context") => {
                    let turn_id = payload.and_then(|p| str_at(p, &["turn_id", "turnId"]));
                    self.request_timing.reset(ts_f64, turn_id);
                }
                Some("task_complete")
                | Some("turn_aborted")
                | Some("compacted")
                | Some("compaction") => {
                    self.request_timing.reset(None, None);
                }
                _ if row_type.as_deref() == Some("response_item") => {
                    if let Some(p) = payload {
                        match event_type.as_deref() {
                            Some("function_call_output") | Some("custom_tool_call_output") => {
                                let cid = str_at(p, &["call_id", "callId"]);
                                self.request_timing.tool_completed(ts_f64, cid);
                            }
                            Some("function_call")
                            | Some("custom_tool_call")
                            | Some("reasoning") => {
                                let is_call = matches!(
                                    event_type.as_deref(),
                                    Some("function_call") | Some("custom_tool_call")
                                );
                                let cid = if is_call {
                                    str_at(p, &["call_id", "callId"])
                                } else {
                                    None
                                };
                                self.request_timing.generated(ts_f64, cid);
                                if event_type.as_deref() != Some("reasoning") {
                                    let meta = p
                                        .get("internal_chat_message_metadata_passthrough")
                                        .and_then(Value::as_object);
                                    self.request_timing.output_timing.generated(
                                        str_at(p, &["id"]),
                                        meta.and_then(|m| f64_at(m, &["create_time"])),
                                        ts_f64,
                                        meta.and_then(|m| str_at(m, &["turn_id", "turnId"])),
                                    );
                                }
                            }
                            Some("message")
                                if str_at(p, &["role"]).as_deref() == Some("assistant") =>
                            {
                                self.request_timing.generated(ts_f64, None);
                                let meta = p
                                    .get("internal_chat_message_metadata_passthrough")
                                    .and_then(Value::as_object);
                                self.request_timing.output_timing.generated(
                                    str_at(p, &["id"]),
                                    meta.and_then(|m| f64_at(m, &["create_time"])),
                                    ts_f64,
                                    meta.and_then(|m| str_at(m, &["turn_id", "turnId"])),
                                );
                            }
                            Some("message") => {}
                            _ => {
                                self.request_timing.output_timing.invalidate();
                            }
                        }
                    }
                }
                Some("item_completed") => {
                    if let Some(p) = payload {
                        if let Some(item) = p.get("item").and_then(Value::as_object) {
                            let item_type = str_at(item, &["type"]);
                            if matches!(
                                item_type.as_deref(),
                                Some("AgentMessage") | Some("agentMessage")
                            ) {
                                if let Some(id) = str_at(item, &["id"]) {
                                    self.request_timing.output_timing.lifecycle(
                                        id,
                                        f64_at(p, &["started_at_ms"]),
                                        f64_at(p, &["completed_at_ms"]),
                                        ts_f64,
                                    );
                                }
                            }
                        }
                    }
                }
                _ if row_type.as_deref() == Some("token_usage_record") => {
                    if let Some(p) = payload {
                        if let Some(u) = p.get("usage").and_then(parse_codex_usage) {
                            self.request_timing.usage_completed(ts_f64, u.signature());
                            self.request_timing
                                .output_timing
                                .completed(str_at(p, &["turn_id", "turnId"]));
                        }
                    }
                }
                _ => {}
            }
        }

        if matches!(
            event_type.as_deref(),
            Some("turn_context") | Some("thread_settings_applied")
        ) {
            if self.stream_phase == RolloutStreamPhase::AwaitingSessionMeta {
                self.stream_phase = RolloutStreamPhase::Live;
            }
            if let Some(p) = payload {
                let nested_info = p.get("info").and_then(Value::as_object);
                let thread_settings =
                    val_at(p, &["thread_settings", "threadSettings"]).and_then(Value::as_object);
                let model = str_at(p, &["model"])
                    .or_else(|| thread_settings.and_then(|o| str_at(o, &["model"])))
                    .or_else(|| nested_info.and_then(|o| str_at(o, &["model"])))
                    .or_else(|| str_at(row, &["model"]));
                if let Some(m) = model {
                    self.current_model = m;
                }
                let raw_tier = str_at(p, &["service_tier", "serviceTier"])
                    .or_else(|| {
                        thread_settings.and_then(|o| str_at(o, &["service_tier", "serviceTier"]))
                    })
                    .or_else(|| {
                        nested_info.and_then(|o| str_at(o, &["service_tier", "serviceTier"]))
                    })
                    .or_else(|| str_at(row, &["service_tier", "serviceTier"]));
                if let Some(t) = raw_tier {
                    self.current_service_tier = ServiceTier::parse_loose(&t);
                }
            }
            return ParsedRolloutLine::default();
        }

        if event_type.as_deref() != Some("token_count") {
            return ParsedRolloutLine::default();
        }
        let Some(p) = payload else {
            return ParsedRolloutLine::default();
        };

        if self.stream_phase == RolloutStreamPhase::AwaitingSessionMeta {
            self.stream_phase = RolloutStreamPhase::Live;
        }

        let info = p.get("info").and_then(Value::as_object);
        let total_usage = info
            .and_then(|i| val_at(i, &["total_token_usage", "totalTokenUsage"]))
            .and_then(parse_codex_usage);
        let total_sig = total_usage.map(|u| u.signature());
        let repeated_total =
            total_sig.is_some() && total_sig == self.previous_total_usage_signature;
        if total_sig.is_some() {
            self.previous_total_usage_signature = total_sig;
        }

        if self.stream_phase == RolloutStreamPhase::SuppressingReplay {
            return ParsedRolloutLine::default();
        }

        let Some(ts_ms) = timestamp_ms else {
            return ParsedRolloutLine {
                malformed: true,
                ..Default::default()
            };
        };

        let mut snapshots = parse_rollout_snapshots(scope_key, p, ts_ms);
        for s in &mut snapshots {
            s.source_path = Some(source_path.to_string());
        }
        let last_usage = info
            .and_then(|i| val_at(i, &["last_token_usage", "lastTokenUsage"]))
            .and_then(parse_codex_usage);

        let Some(usage) = last_usage else {
            return ParsedRolloutLine {
                snapshots,
                malformed: info.is_some(),
                ..Default::default()
            };
        };
        if repeated_total {
            return ParsedRolloutLine {
                snapshots,
                ..Default::default()
            };
        }

        // Always consume request timing BEFORE checking token validity so an invalid
        // token record can never leak its timing into the next valid request!
        let sig = usage.signature();
        let sig_ok = self.request_timing.response_usage_signature.is_none()
            || self.request_timing.response_usage_signature.as_deref() == Some(sig.as_str());
        let output_duration_ms = if sig_ok && usage.output_tokens > usage.reasoning_output_tokens {
            self.request_timing.output_timing.duration(ts_ms as f64)
        } else {
            None
        };
        let (duration_ms, response_end_ms) = self.request_timing.consume(ts_ms as f64, &sig);

        let cache_total = usage
            .cached_input_tokens
            .saturating_add(usage.cache_write_input_tokens);
        if cache_total > usage.input_tokens || usage.reasoning_output_tokens > usage.output_tokens {
            return ParsedRolloutLine {
                snapshots,
                invalid_record: true,
                ..Default::default()
            };
        }
        let uncached_input_tokens = usage.input_tokens - cache_total;

        let model = str_at(p, &["model"])
            .or_else(|| info.and_then(|i| str_at(i, &["model"])))
            .unwrap_or_else(|| self.current_model.clone());
        let service_tier = str_at(p, &["service_tier", "serviceTier"])
            .or_else(|| info.and_then(|i| str_at(i, &["service_tier", "serviceTier"])))
            .map(|s| ServiceTier::parse_loose(&s))
            .unwrap_or(self.current_service_tier);

        let basename = Path::new(source_path)
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_else(|| source_path.to_ascii_lowercase());
        let identity_base = sha256_hex(&format!(
            "{basename}:{ts_ms}:{}:{}:{}:{}:{}:{}",
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.cache_write_input_tokens,
            usage.output_tokens,
            usage.reasoning_output_tokens,
            usage.total_tokens
        ));
        let ordinal = {
            let entry = self
                .seen_identity_counts
                .entry(identity_base.clone())
                .or_insert(0);
            *entry += 1;
            *entry
        };
        let id = if ordinal == 1 {
            format!("cdx:{scope_key}:{identity_base}")
        } else {
            format!("cdx:{scope_key}:{identity_base}#{ordinal}")
        };
        let session_id = thread_id_from_path(source_path).unwrap_or_else(|| basename.clone());
        let limit_ids = attributable_limit_ids(&model, &snapshots);

        let ev = UsageEvent {
            id,
            provider: ProviderId::Codex,
            source: "rollout".to_string(),
            session_id,
            session_title: None,
            timestamp_ms: ts_ms,
            model,
            service_tier,
            uncached_input_tokens,
            cache_read_tokens: usage.cached_input_tokens,
            cache_write_tokens: usage.cache_write_input_tokens,
            output_tokens: usage.output_tokens,
            reasoning_tokens: usage.reasoning_output_tokens,
            duration_ms,
            output_duration_ms,
            response_end_ms,
            response_received_at_ms: None,
            limit_ids,
            source_path: source_path.to_string(),
            source_line,
        };

        ParsedRolloutLine {
            events: vec![ev],
            snapshots,
            malformed: false,
            invalid_record: false,
        }
    }
}

/// The reference parser triggers replay suppression for truncated subagent headers.
/// A regular `"thread_source":"cli"` header follows normal processing.
fn looks_like_subagent_session_meta(line: &str) -> bool {
    static SESSION_META_RE: OnceLock<Regex> = OnceLock::new();
    static SUBAGENT_THREAD_RE: OnceLock<Regex> = OnceLock::new();
    static SUBAGENT_KEY_RE: OnceLock<Regex> = OnceLock::new();
    let sm = SESSION_META_RE.get_or_init(|| Regex::new(r#""type"\s*:\s*"session_meta""#).unwrap());
    let st = SUBAGENT_THREAD_RE
        .get_or_init(|| Regex::new(r#""thread_source"\s*:\s*"subagent""#).unwrap());
    let sk = SUBAGENT_KEY_RE.get_or_init(|| Regex::new(r#""subagent"\s*:"#).unwrap());
    sm.is_match(line) && (st.is_match(line) || sk.is_match(line))
}

fn initial_phase_from_session_meta(
    payload: &serde_json::Map<String, Value>,
) -> (RolloutStreamPhase, bool) {
    let source = payload.get("source").and_then(Value::as_object);
    let has_subagent = source.is_some_and(|s| s.contains_key("subagent"));
    let subagent = source
        .and_then(|s| s.get("subagent"))
        .and_then(Value::as_object);
    let thread_source = str_at(payload, &["thread_source", "threadSource"]);
    let is_subagent = thread_source.as_deref() == Some("subagent") || has_subagent;
    if !is_subagent {
        return (RolloutStreamPhase::Live, false);
    }
    if has_subagent && subagent.is_none() {
        return (RolloutStreamPhase::SuppressingReplay, true);
    }
    if let Some(sa) = subagent {
        if sa.contains_key("thread_spawn") || sa.contains_key("threadSpawn") {
            let spawn = val_at(sa, &["thread_spawn", "threadSpawn"]).and_then(Value::as_object);
            return (RolloutStreamPhase::SuppressingReplay, spawn.is_none());
        }
        if sa.contains_key("other") {
            let other = sa.get("other");
            if other.is_some_and(|v| !v.is_null()) {
                return (RolloutStreamPhase::Live, false);
            }
            return (RolloutStreamPhase::SuppressingReplay, true);
        }
    }
    (RolloutStreamPhase::SuppressingReplay, false)
}

fn parse_codex_usage(val: &Value) -> Option<RawCodexUsage> {
    let obj = val.as_object()?;
    let input_tokens = u64_at(obj, &["input_tokens", "inputTokens"])?;
    let output_tokens = u64_at(obj, &["output_tokens", "outputTokens"])?;
    let cached_input_tokens =
        u64_at(obj, &["cached_input_tokens", "cachedInputTokens"]).unwrap_or(0);
    let cache_write_input_tokens = u64_at(
        obj,
        &[
            "cache_write_input_tokens",
            "cacheWriteInputTokens",
            "cache_creation_input_tokens",
            "cacheCreationInputTokens",
            "cache_write_tokens",
            "cacheWriteTokens",
        ],
    )
    .unwrap_or(0);
    let reasoning_output_tokens =
        u64_at(obj, &["reasoning_output_tokens", "reasoningOutputTokens"]).unwrap_or(0);
    let total_tokens = u64_at(obj, &["total_tokens", "totalTokens"])
        .unwrap_or_else(|| input_tokens.saturating_add(output_tokens));
    Some(RawCodexUsage {
        input_tokens,
        cached_input_tokens,
        cache_write_input_tokens,
        output_tokens,
        reasoning_output_tokens,
        total_tokens,
    })
}

fn parse_rollout_snapshots(
    scope_key: &str,
    payload: &serde_json::Map<String, Value>,
    observed_at_ms: i64,
) -> Vec<QuotaSnapshot> {
    let mut out = Vec::new();
    let direct = val_at(payload, &["rate_limits", "rateLimits"]);
    let mut seen_ids: HashSet<String> = HashSet::new();

    if let Some(d) = direct {
        let direct_snaps = extract_rate_limit_object(scope_key, d, "codex", observed_at_ms);
        for s in direct_snaps {
            if seen_ids.insert(s.id.clone()) {
                out.push(s);
            }
        }
    }

    let by_id = val_at(payload, &["rate_limits_by_limit_id", "rateLimitsByLimitId"])
        .and_then(Value::as_object)
        .or_else(|| {
            direct
                .and_then(Value::as_object)
                .and_then(|d| val_at(d, &["rate_limits_by_limit_id", "rateLimitsByLimitId"]))
                .and_then(Value::as_object)
        });

    if let Some(map) = by_id {
        for (limit_id, raw) in map {
            for s in extract_rate_limit_object(scope_key, raw, limit_id, observed_at_ms) {
                if seen_ids.insert(s.id.clone()) {
                    out.push(s);
                }
            }
        }
    } else if out.is_empty() {
        if let Some(d_obj) = direct.and_then(Value::as_object) {
            for (limit_id, raw) in d_obj {
                for s in extract_rate_limit_object(scope_key, raw, limit_id, observed_at_ms) {
                    if seen_ids.insert(s.id.clone()) {
                        out.push(s);
                    }
                }
            }
        }
    }

    out
}

fn extract_rate_limit_object(
    scope_key: &str,
    val: &Value,
    fallback_limit_id: &str,
    observed_at_ms: i64,
) -> Vec<QuotaSnapshot> {
    let Some(raw) = val.as_object() else {
        return Vec::new();
    };
    let limit_id =
        str_at(raw, &["limit_id", "limitId"]).unwrap_or_else(|| fallback_limit_id.to_string());
    let limit_name = str_at(raw, &["limit_name", "limitName"]);
    let plan_tier = str_at(raw, &["plan_type", "planType"]);
    let bucket_kind = quota_bucket_kind(&limit_id, limit_name.as_deref(), false);

    let mut snaps = Vec::new();
    for slot_keys in [
        &["primary", "primary_window", "primaryWindow"][..],
        &["secondary", "secondary_window", "secondaryWindow"][..],
    ] {
        if let Some(win_obj) = val_at(raw, slot_keys).and_then(Value::as_object) {
            if let Some(snap) = build_codex_window_snapshot(
                scope_key,
                &limit_id,
                limit_name.clone(),
                bucket_kind,
                QuotaSourceKind::Rollout,
                false,
                plan_tier.clone(),
                win_obj,
                observed_at_ms,
            ) {
                snaps.push(snap);
            }
        }
    }
    snaps
}

#[allow(clippy::too_many_arguments)]
fn build_codex_window_snapshot(
    scope_key: &str,
    limit_id: &str,
    limit_name: Option<String>,
    bucket_kind: QuotaBucketKind,
    source_kind: QuotaSourceKind,
    is_account_primary: bool,
    plan_tier: Option<String>,
    win_obj: &serde_json::Map<String, Value>,
    observed_at_ms: i64,
) -> Option<QuotaSnapshot> {
    let used_percent =
        f64_at(win_obj, &["used_percent", "usedPercent"]).filter(|v| (0.0..=100.0).contains(v));
    let window_duration_mins = f64_at(
        win_obj,
        &[
            "window_minutes",
            "window_duration_mins",
            "windowDurationMins",
        ],
    )
    .filter(|v| *v > 0.0)
    .map(|v| v.round() as i64);
    let reset_at_secs = f64_at(win_obj, &["resets_at", "resetsAt"]).filter(|v| *v > 0.0);
    if used_percent.is_none() && window_duration_mins.is_none() && reset_at_secs.is_none() {
        return None;
    }
    let reset_at_ms = reset_at_secs.map(|s| (s * 1_000.0).round() as i64);
    let window_kind = match window_duration_mins {
        Some(FIVE_HOUR_WINDOW_MINS) => WindowKind::FiveHour,
        Some(WEEKLY_WINDOW_MINS) => WindowKind::Weekly,
        _ => WindowKind::Other,
    };
    let id = make_codex_snapshot_id(
        scope_key,
        source_kind,
        observed_at_ms,
        limit_id,
        window_kind,
        window_duration_mins,
        used_percent,
        reset_at_ms,
        is_account_primary,
    );
    Some(QuotaSnapshot {
        id,
        provider: ProviderId::Codex,
        bucket_id: limit_id.to_string(),
        bucket_label: limit_name,
        bucket_kind,
        source_kind,
        is_account_primary,
        plan_tier,
        window_kind,
        window_duration_mins,
        used_percent,
        reset_at_ms,
        disabled: false,
        observed_at_ms,
        source_path: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn make_codex_snapshot_id(
    scope_key: &str,
    source_kind: QuotaSourceKind,
    observed_at_ms: i64,
    limit_id: &str,
    window_kind: WindowKind,
    window_duration_mins: Option<i64>,
    used_percent: Option<f64>,
    reset_at_ms: Option<i64>,
    is_account_primary: bool,
) -> String {
    format!(
        "cdx:{scope_key}:q:{}",
        sha256_hex(&format!(
            "{}:{observed_at_ms}:{limit_id}:{}:{window_duration_mins:?}:{used_percent:?}:{reset_at_ms:?}:{is_account_primary}",
            source_kind.as_str(),
            window_kind.as_str()
        ))
    )
}

// ============================================================================
// Read-only log views. Only rollback recovery needs a writable private copy.
// ============================================================================

mod log_copy_spool;
mod log_view;
use log_copy_spool::CopyDirectory;

pub(crate) use log_copy_spool::cleanup_abandoned_logs_copies;

pub struct TempLogsDb {
    conn: Option<Connection>,
    directory: CopyDirectory,
}

impl TempLogsDb {
    pub fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("TempLogsDb connection active")
    }

    pub fn temp_dir_path(&self) -> &Path {
        self.directory.path()
    }
}

impl Drop for TempLogsDb {
    fn drop(&mut self) {
        // Release SQLite's handles before the leased directory is dropped on Windows.
        if let Some(conn) = self.conn.take() {
            let _ = conn.close();
        }
    }
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

// Include the WAL epoch and the two wal-index headers. Length and mtime
// alone can stay the same when a WAL is reused by a long-lived Windows writer.
// Do not read the OS lock bytes at offset 120 or any log records.
fn logs2_fingerprint(db: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    for (suffix, header_len) in [("", 100), ("-wal", 32), ("-shm", 96), ("-journal", 28)] {
        let path = sidecar(db, suffix);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !suffix.is_empty() => {
                hash.update([0]);
                continue;
            }
            result => result?,
        };
        anyhow::ensure!(meta.is_file(), "日志文件类型异常 {suffix}");
        hash.update([1]);
        hash.update(meta.len().to_le_bytes());
        for stamp in [meta.created(), meta.modified()] {
            let ns = stamp
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            hash.update(ns.to_le_bytes());
        }
        let mut buf = [0; 100];
        let len = meta.len().min(header_len) as usize;
        File::open(&path)?.read_exact(&mut buf[..len])?;
        hash.update(&buf[..len]);
    }
    Ok(digest_to_hex(&hash.finalize()))
}

fn optional_log_file(path: &Path) -> Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(File::open(path)?)),
        Ok(_) => anyhow::bail!("日志旁路文件类型异常"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn check_log_integrity(conn: &Connection) -> Result<()> {
    let check: String = conn.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    anyhow::ensure!(check.eq_ignore_ascii_case("ok"), "日志数据库一致性校验失败");
    Ok(())
}

/// Only a non-empty rollback journal needs a writable recovery copy. Normal
/// WAL databases must never fall back to copying on contention or query errors.
pub fn open_logs_sqlite_isolated_copy(db_path: &Path) -> Result<Option<TempLogsDb>> {
    let Some(main) = optional_log_file(db_path)? else {
        return Ok(None);
    };
    let before = logs2_fingerprint(db_path)?;
    let files = [
        ("", Some(main)),
        ("-wal", optional_log_file(&sidecar(db_path, "-wal"))?),
        (
            "-journal",
            optional_log_file(&sidecar(db_path, "-journal"))?,
        ),
    ];
    let mut inputs = Vec::new();
    let mut total = 0u64;
    for (suffix, file) in files {
        if let Some(file) = file {
            let len = file.metadata()?.len();
            total = total.saturating_add(len);
            inputs.push((suffix, file, len));
        }
    }
    let directory = CopyDirectory::create_budgeted(total)?;
    let path = directory.path().join("logs_2.sqlite");
    for (suffix, file, len) in inputs {
        let mut dest = File::create_new(sidecar(&path, suffix))?;
        let copied = std::io::copy(&mut file.take(len), &mut dest)?;
        anyhow::ensure!(copied == len, "日志文件在复制期间被截断");
    }
    anyhow::ensure!(logs2_fingerprint(db_path)? == before, "复制期间日志已变化");
    let conn = Connection::open(path)?;
    conn.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF;")?;
    check_log_integrity(&conn)?;
    conn.execute_batch("PRAGMA query_only=ON;")?;
    Ok(Some(TempLogsDb {
        conn: Some(conn),
        directory,
    }))
}

fn query_stable_logs<T>(
    path: &Path,
    stamp: &str,
    full_check: bool,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let journal = optional_log_file(&sidecar(path, "-journal"))?;
    let recovery = journal
        .as_ref()
        .map(File::metadata)
        .transpose()?
        .is_some_and(|m| m.len() > 0);
    let result = if recovery {
        let copy = open_logs_sqlite_isolated_copy(path)?
            .ok_or_else(|| anyhow::anyhow!("回滚恢复期间日志库不可用"))?;
        read(copy.conn())?
    } else {
        let wal = optional_log_file(&sidecar(path, "-wal"))?;
        log_view::query(path, wal, |conn| {
            if full_check {
                check_log_integrity(conn)?;
            }
            read(conn)
        })?
    };
    anyhow::ensure!(
        logs2_fingerprint(path)? == stamp,
        "查询期间日志已变化，稍后重试"
    );
    Ok(result)
}

pub fn parse_structured_quota_headers(body: &str, observed_at_ms: i64) -> Vec<QuotaSnapshot> {
    parse_structured_quota_headers_scoped("default", body, observed_at_ms)
}

pub fn parse_structured_quota_headers_scoped(
    scope_key: &str,
    body: &str,
    observed_at_ms: i64,
) -> Vec<QuotaSnapshot> {
    static HEADER_RE: OnceLock<Regex> = OnceLock::new();
    static BUCKET_RE: OnceLock<Regex> = OnceLock::new();
    let header_re = HEADER_RE
        .get_or_init(|| Regex::new(r#"(?i)"(x-codex-[a-z0-9-]+)"\s*:\s*"([^"]*)""#).unwrap());
    let bucket_re =
        BUCKET_RE.get_or_init(|| Regex::new(r"^x-codex-(.+)-primary-window-minutes$").unwrap());

    let mut headers: HashMap<String, String> = HashMap::new();
    for caps in header_re.captures_iter(body) {
        if let (Some(k), Some(v)) = (caps.get(1), caps.get(2)) {
            headers.insert(k.as_str().to_ascii_lowercase(), v.as_str().to_string());
        }
    }

    let Some(active_limit) = headers
        .get("x-codex-active-limit")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };

    let plan_tier = headers
        .get("x-codex-plan-type")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut out = Vec::new();
    let active_limit_name = headers
        .get("x-codex-limit-name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let active_kind = quota_bucket_kind(&active_limit, active_limit_name.as_deref(), false);
    let active_is_primary = active_kind == QuotaBucketKind::Account;
    out.extend(snapshots_from_header_prefix(
        scope_key,
        &headers,
        &active_limit,
        active_limit_name,
        "",
        active_kind,
        active_is_primary,
        plan_tier.clone(),
        observed_at_ms,
    ));

    let mut extra_keys: BTreeSet<String> = BTreeSet::new();
    for name in headers.keys() {
        if let Some(caps) = bucket_re.captures(name) {
            if let Some(k) = caps.get(1).map(|m| m.as_str().trim()) {
                if !k.is_empty() && k != active_limit {
                    extra_keys.insert(k.to_string());
                }
            }
        }
    }

    for key in extra_keys {
        let bucket_id = if key.starts_with("codex_") {
            key.clone()
        } else {
            format!("codex_{key}")
        };
        let prefix = format!("{key}-");
        let name = headers
            .get(&format!("x-codex-{prefix}limit-name"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let kind = quota_bucket_kind(&bucket_id, name.as_deref(), false);
        out.extend(snapshots_from_header_prefix(
            scope_key,
            &headers,
            &bucket_id,
            name,
            &prefix,
            kind,
            false,
            plan_tier.clone(),
            observed_at_ms,
        ));
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn snapshots_from_header_prefix(
    scope_key: &str,
    headers: &HashMap<String, String>,
    limit_id: &str,
    limit_name: Option<String>,
    prefix: &str,
    bucket_kind: QuotaBucketKind,
    is_account_primary: bool,
    plan_tier: Option<String>,
    observed_at_ms: i64,
) -> Vec<QuotaSnapshot> {
    let mut out = Vec::new();
    for slot in ["primary", "secondary"] {
        let mins = finite_header(headers, &format!("x-codex-{prefix}{slot}-window-minutes"))
            .filter(|v| *v > 0.0)
            .map(|v| v.round() as i64);
        let Some(window_duration_mins) = mins else {
            continue;
        };
        let used_percent = finite_header(headers, &format!("x-codex-{prefix}{slot}-used-percent"))
            .filter(|v| (0.0..=100.0).contains(v));
        let reset_at_ms = finite_header(headers, &format!("x-codex-{prefix}{slot}-reset-at"))
            .filter(|v| *v > 0.0)
            .map(|s| (s * 1_000.0).round() as i64);
        let window_kind = match window_duration_mins {
            FIVE_HOUR_WINDOW_MINS => WindowKind::FiveHour,
            WEEKLY_WINDOW_MINS => WindowKind::Weekly,
            _ => WindowKind::Other,
        };
        let id = make_codex_snapshot_id(
            scope_key,
            QuotaSourceKind::StructuredLog,
            observed_at_ms,
            limit_id,
            window_kind,
            Some(window_duration_mins),
            used_percent,
            reset_at_ms,
            is_account_primary,
        );
        out.push(QuotaSnapshot {
            id,
            provider: ProviderId::Codex,
            bucket_id: limit_id.to_string(),
            bucket_label: limit_name.clone(),
            bucket_kind,
            source_kind: QuotaSourceKind::StructuredLog,
            is_account_primary,
            plan_tier: plan_tier.clone(),
            window_kind,
            window_duration_mins: Some(window_duration_mins),
            used_percent,
            reset_at_ms,
            disabled: false,
            observed_at_ms,
            source_path: None,
        });
    }
    out
}

fn finite_header(headers: &HashMap<String, String>, key: &str) -> Option<f64> {
    let raw = headers.get(key)?.trim();
    if raw.is_empty() {
        return None;
    }
    raw.parse::<f64>().ok().filter(|v| v.is_finite())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LogsDbCursor {
    max_id: i64,
    #[serde(default)]
    fingerprint: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pending_threads: BTreeSet<String>,
    #[serde(default)]
    checked_at_ms: i64,
}

#[allow(clippy::too_many_arguments)]
fn read_structured_quota_from_conn(
    conn: &Connection,
    scope_key: &str,
    cp_key: &str,
    identity: &str,
    fingerprint: &str,
    mtime_ms: i64,
    prev_cursor: Option<&LogsDbCursor>,
    now_ms: i64,
    checked_at_ms: i64,
) -> Result<(Vec<QuotaSnapshot>, ScanCheckpoint)> {
    let max_id: i64 = conn
        .query_row("SELECT COALESCE(MAX(id), 0) FROM logs", [], |r| r.get(0))
        .context("无法读取 logs_2.sqlite 表结构")?;

    let make_cp = |id: i64| ScanCheckpoint {
        key: cp_key.to_string(),
        provider: ProviderId::Codex,
        file_identity: identity.to_string(),
        mtime_ms,
        byte_offset: 0,
        line_number: id.max(0) as u64,
        parser_state_json: serde_json::to_string(&LogsDbCursor {
            max_id: id,
            fingerprint: fingerprint.to_string(),
            pending_threads: BTreeSet::new(),
            checked_at_ms,
        })
        .ok(),
        updated_at_ms: now_ms,
    };

    // The range query below also handles an empty range of matching rows.
    // Avoid reading it twice to probe for quota headers first.
    let (need_full_scan, since_id) = match prev_cursor {
        Some(c) if max_id == c.max_id => return Ok((Vec::new(), make_cp(max_id))),
        Some(c) if max_id > c.max_id => (false, c.max_id),
        _ => (true, 0),
    };

    let mut snapshots = Vec::new();
    let cutoff_secs = (now_ms - 14 * 86_400_000) / 1_000;

    let read_res: Result<(), rusqlite::Error> = (|| {
        if need_full_scan {
            let mut stmt = conn.prepare(
                "SELECT id, ts, ts_nanos, feedback_log_body FROM logs
                 WHERE target = 'codex_http_client::client'
                   AND ts >= ?1
                   AND instr(feedback_log_body, '\"x-codex-active-limit\"') > 0
                 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![cutoff_secs], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row_res in rows {
                let (_, ts, nanos, body) = row_res?;
                let observed = ts * 1_000 + nanos / 1_000_000;
                snapshots.extend(parse_structured_quota_headers_scoped(
                    scope_key, &body, observed,
                ));
            }
            if !snapshots.iter().any(|s| s.is_account_primary) {
                let mut latest_stmt = conn.prepare(
                    "SELECT id, ts, ts_nanos, feedback_log_body FROM logs
                     WHERE target = 'codex_http_client::client'
                       AND instr(feedback_log_body, '\"x-codex-active-limit\"') > 0
                     ORDER BY id DESC LIMIT 200",
                )?;
                let rows = latest_stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                for row_res in rows {
                    let (_, ts, nanos, body) = row_res?;
                    let observed = ts * 1_000 + nanos / 1_000_000;
                    let parsed = parse_structured_quota_headers_scoped(scope_key, &body, observed);
                    let found_primary = parsed.iter().any(|s| s.is_account_primary);
                    snapshots.extend(parsed);
                    if found_primary {
                        break;
                    }
                }
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, ts, ts_nanos, feedback_log_body FROM logs
                 WHERE id > ?1 AND id <= ?2
                   AND target = 'codex_http_client::client'
                   AND instr(feedback_log_body, '\"x-codex-active-limit\"') > 0
                 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![since_id, max_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row_res in rows {
                let (_, ts, nanos, body) = row_res?;
                let observed = ts * 1_000 + nanos / 1_000_000;
                snapshots.extend(parse_structured_quota_headers_scoped(
                    scope_key, &body, observed,
                ));
            }
        }
        Ok(())
    })();

    read_res.context("查询 logs_2.sqlite 结构化额度失败")?;
    Ok((snapshots, make_cp(max_id)))
}

/// A missing cursor, rotation, or an in-place edit needs the conservative path.
/// For appends only HTTP rows above the last committed id can add matches.
fn changed_http_threads(
    conn: &Connection,
    previous: Option<&LogsDbCursor>,
    checkpoint: Option<&ScanCheckpoint>,
    unchanged: bool,
    new_threads: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    let previous = previous?;
    let max_id = checkpoint?.line_number as i64;
    if max_id < previous.max_id || (max_id == previous.max_id && !unchanged) {
        return None;
    }
    let mut threads = new_threads.clone();
    threads.extend(previous.pending_threads.iter().cloned());
    if max_id > previous.max_id {
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT thread_id FROM logs WHERE id > ?1 AND id <= ?2
             AND target = 'codex_http_client::client' AND thread_id IS NOT NULL",
            )
            .ok()?;
        let rows = stmt
            .query_map(params![previous.max_id, max_id], |row| {
                row.get::<_, String>(0)
            })
            .ok()?;
        for row in rows {
            threads.insert(row.ok()?);
        }
    }
    Some(threads)
}

fn match_http_response_timings(
    conn: &Connection,
    events: &[&UsageEvent],
    mut occupied: HashSet<(String, i64)>,
) -> Result<Vec<(usize, i64)>> {
    let mut thread_ranges: HashMap<String, (i64, i64)> = HashMap::new();
    for ev in events.iter() {
        if ev.response_received_at_ms.is_some() {
            continue;
        }
        let (Some(dur), Some(end_ms)) = (ev.duration_ms, ev.response_end_ms) else {
            continue;
        };
        if dur <= 0.0 || end_ms > ev.timestamp_ms {
            continue;
        }
        let Some(tid) = thread_id_from_path(&ev.source_path) else {
            continue;
        };
        let start_ms = end_ms - dur.round() as i64;
        thread_ranges
            .entry(tid)
            .and_modify(|(s, e)| {
                *s = (*s).min(start_ms);
                *e = (*e).max(end_ms);
            })
            .or_insert((start_ms, end_ms));
    }
    if thread_ranges.is_empty() {
        return Ok(Vec::new());
    }

    // Some external logs have no thread index. Query once for the affected
    // threads and discard out-of-range responses before parsing their bodies.
    let mut stmt = match conn.prepare(
        "SELECT thread_id, id, ts, ts_nanos, feedback_log_body FROM logs
         WHERE thread_id IN (SELECT value FROM json_each(?1)) AND ts >= ?2 AND ts <= ?3
           AND target = 'codex_http_client::client' AND feedback_log_body IS NOT NULL",
    ) {
        Ok(stmt) => stmt,
        Err(error) => {
            // Older logs may have quota headers but no per-thread timing data.
            // Do not treat an actual read failure as a successful empty match.
            let has_thread_id: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('logs') WHERE name = 'thread_id' COLLATE NOCASE)",
                [], |row| row.get(0),
            )?;
            if has_thread_id {
                return Err(error.into());
            }
            return Ok(Vec::new());
        }
    };

    let threads = serde_json::to_string(&thread_ranges.keys().collect::<Vec<_>>())?;
    let start = thread_ranges.values().map(|r| r.0).min().unwrap();
    let end = thread_ranges.values().map(|r| r.1).max().unwrap();
    let mut responses_by_thread: HashMap<&str, Vec<(i64, i64, String)>> = HashMap::new();
    let mut rows = stmt.query(params![
        threads,
        start.div_euclid(1000),
        end.div_euclid(1000)
    ])?;
    while let Some(row) = rows.next()? {
        let tid = row.get_ref(0)?.as_str()?;
        let Some((thread, &(from, until))) = thread_ranges.get_key_value(tid) else {
            continue;
        };
        let ts: i64 = row.get(2)?;
        let nanos: i64 = row.get(3)?;
        if !(0..1_000_000_000).contains(&nanos) {
            continue;
        }
        let received_ms = ts * 1000 + nanos / 1_000_000;
        if !(from..until).contains(&received_ms) {
            continue;
        }
        let body = row.get_ref(4)?.as_str()?;
        let prefix = body.split("headers=").next().unwrap_or("");
        if extract_kv_field(prefix, "api.path").as_deref() != Some("/responses")
            || extract_kv_field(prefix, "http.method").as_deref() != Some("POST")
            || extract_kv_field(prefix, "status").as_deref() != Some("200")
            || extract_kv_field(prefix, "transport").as_deref() != Some("responses_http")
            || extract_kv_field(prefix, "wire_api").as_deref() != Some("responses")
        {
            continue;
        }
        if let Some(model) = extract_kv_field(prefix, "model") {
            responses_by_thread
                .entry(thread)
                .or_default()
                .push((row.get(1)?, received_ms, model));
        }
    }
    for responses in responses_by_thread.values_mut() {
        responses.sort_unstable_by_key(|r| (r.1, r.0));
    }

    occupied.extend(events.iter().filter_map(|event| {
        event
            .response_received_at_ms
            .map(|ms| (event.session_id.clone(), ms))
    }));

    let mut match_counts: HashMap<i64, usize> = HashMap::new();
    let mut assigned: Vec<Option<(i64, i64)>> = vec![None; events.len()];
    for (idx, ev) in events.iter().enumerate() {
        if ev.response_received_at_ms.is_some() {
            continue;
        }
        let (Some(dur), Some(end_ms)) = (ev.duration_ms, ev.response_end_ms) else {
            continue;
        };
        if dur <= 0.0 || end_ms > ev.timestamp_ms {
            continue;
        }
        let Some(tid) = thread_id_from_path(&ev.source_path) else {
            continue;
        };
        let Some(candidates) = responses_by_thread.get(tid.as_str()) else {
            continue;
        };
        let start_ms = end_ms - dur.round() as i64;
        let first = candidates.partition_point(|(_, ms, _)| *ms < start_ms);
        let mut matching = candidates[first..]
            .iter()
            .take_while(|(_, ms, _)| *ms < end_ms)
            .filter(|(_, _, model)| model == &ev.model)
            .map(|(id, ms, _)| (*id, *ms));
        if let (Some((rid, rms)), None) = (matching.next(), matching.next()) {
            assigned[idx] = Some((rid, rms));
            let inc = if occupied.contains(&(tid, rms)) { 2 } else { 1 };
            *match_counts.entry(rid).or_insert(0) += inc;
        }
    }

    let mut matched = Vec::new();
    for (idx, opt) in assigned.into_iter().enumerate() {
        if let Some((rid, rms)) = opt {
            if match_counts.get(&rid).copied() == Some(1) {
                matched.push((idx, rms));
            }
        }
    }
    Ok(matched)
}

fn extract_kv_field(prefix: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let mut offset = 0;
    while let Some(pos) = prefix[offset..].find(&needle) {
        let abs = offset + pos;
        let valid_boundary = abs == 0
            || matches!(
                prefix.as_bytes()[abs - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'{'
            );
        if valid_boundary {
            let rest = &prefix[abs + needle.len()..];
            if let Some(after_q) = rest.strip_prefix('"') {
                let end = after_q.find('"')?;
                return Some(after_q[..end].to_string());
            } else {
                let end = rest
                    .find(|c: char| c.is_whitespace() || c == '{' || c == '}')
                    .unwrap_or(rest.len());
                if end > 0 {
                    return Some(rest[..end].to_string());
                }
            }
        }
        offset = abs + needle.len();
    }
    None
}

// ============================================================================
// CodexProvider Implementation
// ============================================================================

#[cfg(test)]
type PreScanHook = Box<dyn FnMut(&Path) + Send>;

const LOGS_SCAN_INTERVAL_MS: i64 = 30_000;
const LOGS_CHECK_INTERVAL_MS: i64 = 60 * 60_000;

struct LogRetry {
    after_ms: i64,
    delay_ms: i64,
    warning: String,
}

struct LogScan<'a> {
    path: &'a Path,
    scope: &'a str,
    key: &'a str,
    previous: Option<(&'a ScanCheckpoint, &'a LogsDbCursor)>,
    new_threads: &'a BTreeSet<String>,
    now_ms: i64,
}

impl LogScan<'_> {
    fn collect(
        &self,
        ledger: &Ledger,
        batch: &ScanBatch,
        automatic: bool,
        deferred_ms: &mut Option<i64>,
    ) -> Result<Option<LogChanges>> {
        let meta = fs::symlink_metadata(self.path)?;
        let identity = file_identity(self.path, &meta);
        let stamp = logs2_fingerprint(self.path)?;
        let previous = self.previous.filter(|(cp, _)| cp.file_identity == identity);
        let cursor = previous.map(|(_, cursor)| cursor);
        let unchanged = cursor.is_some_and(|c| c.fingerprint == stamp);
        if unchanged
            && self.new_threads.is_empty()
            && cursor.is_some_and(|c| c.pending_threads.is_empty())
        {
            return Ok(None);
        }
        if let Some((cp, _)) = previous {
            let deadline = cp.updated_at_ms.saturating_add(LOGS_SCAN_INTERVAL_MS);
            if automatic && cp.updated_at_ms <= self.now_ms && self.now_ms < deadline {
                *deferred_ms = Some(deadline);
                return Ok(None);
            }
        }

        // A full quick_check traverses the entire database. After establishing
        // a baseline, use SQLite's WAL checksums and bound full checks to hourly.
        let last_check = cursor.map_or(0, |c| c.checked_at_ms);
        let full_check = last_check == 0
            || !(0..LOGS_CHECK_INTERVAL_MS).contains(&self.now_ms.saturating_sub(last_check));
        query_stable_logs(self.path, &stamp, full_check, |conn| {
            let (snapshots, checkpoint) = read_structured_quota_from_conn(
                conn,
                self.scope,
                self.key,
                &identity,
                &stamp,
                file_mtime_ms(&meta),
                cursor,
                self.now_ms,
                if full_check { self.now_ms } else { last_check },
            )?;
            let affected =
                changed_http_threads(conn, cursor, Some(&checkpoint), unchanged, self.new_threads);
            let mut occupied = HashSet::new();
            let history = ledger.codex_timing_events(
                self.scope,
                affected.as_ref(),
                &batch.events.iter().map(|e| e.id.as_str()).collect(),
                &batch.replaced_paths.iter().map(String::as_str).collect(),
                &mut occupied,
            )?;
            let events: Vec<_> = history.iter().chain(&batch.events).collect();
            let timings = match_http_response_timings(conn, &events, occupied)?;
            Ok(Some(LogChanges {
                snapshots,
                checkpoint,
                history,
                timings,
            }))
        })
    }
}

struct LogChanges {
    snapshots: Vec<QuotaSnapshot>,
    checkpoint: ScanCheckpoint,
    history: Vec<UsageEvent>,
    timings: Vec<(usize, i64)>,
}

impl LogChanges {
    fn apply(mut self, batch: &mut ScanBatch) {
        let history_len = self.history.len();
        for (idx, received) in self.timings {
            let event = if idx < history_len {
                &mut self.history[idx]
            } else {
                &mut batch.events[idx - history_len]
            };
            event.response_received_at_ms = Some(received);
        }
        batch.events.extend(
            self.history
                .into_iter()
                .filter(|ev| ev.response_received_at_ms.is_some()),
        );
        batch.snapshots.extend(self.snapshots);
        batch.checkpoints.push(self.checkpoint);
    }
}

pub struct CodexProvider {
    pub(crate) deferred_logs_ms: Option<i64>,
    log_retry: Option<LogRetry>,
    codex_home: PathBuf,
    scope: String,
    file_recheck: FileRecheck,
    append_cache: AppendCache,
    // Only single-file groups can be scanned without rediscovering siblings.
    single_rollouts: HashSet<PathBuf>,
    discovery_ready: bool,
    #[cfg(test)]
    pre_scan_hook: Option<PreScanHook>,
    #[cfg(test)]
    post_scan_hook: Option<PreScanHook>,
    #[cfg(test)]
    before_commit_hook: Option<Box<dyn FnOnce() + Send>>,
}

impl CodexProvider {
    pub fn from_config(cfg: &CodexConfig) -> Self {
        Self::with_home(cfg.resolved_codex_home())
    }

    pub fn with_home(codex_home: PathBuf) -> Self {
        let norm = normalize_scope_path(&codex_home);
        let scope = format!("cdx-{}", &sha256_hex(&norm)[..16]);
        Self {
            codex_home,
            scope,
            file_recheck: FileRecheck::default(),
            append_cache: AppendCache::default(),
            single_rollouts: HashSet::new(),
            discovery_ready: false,
            deferred_logs_ms: None,
            log_retry: None,
            #[cfg(test)]
            pre_scan_hook: None,
            #[cfg(test)]
            post_scan_hook: None,
            #[cfg(test)]
            before_commit_hook: None,
        }
    }

    pub fn codex_home(&self) -> &Path {
        &self.codex_home
    }
}

impl QuotaProvider for CodexProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Codex
    }

    fn scope_key(&self) -> String {
        self.scope.clone()
    }

    fn watch_paths(&self) -> Vec<PathBuf> {
        // Watch the DB parent non-recursively via its exact inputs. Watching
        // the whole home recursively also picked up caches, tool output and
        // unrelated SQLite traffic, causing unnecessary discovery passes.
        let db = self.codex_home.join("logs_2.sqlite");
        vec![
            self.codex_home.join("sessions"),
            self.codex_home.join("archived_sessions"),
            sidecar(&db, "-wal"),
            sidecar(&db, "-shm"),
            sidecar(&db, "-journal"),
            db,
        ]
    }

    fn collect_incremental(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput> {
        collect_with_retry(|| self.collect_once(ledger, now_ms, false, false, None))
    }

    fn collect_automatic(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput> {
        collect_with_retry(|| self.collect_once(ledger, now_ms, false, true, None))
    }

    fn collect_changed(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
        paths: &[PathBuf],
    ) -> Result<ProviderScanOutput> {
        let roots = ["sessions", "archived_sessions"]
            .map(|sub| PathBuf::from(normalize_prefix_path(&self.codex_home.join(sub))));
        let mut files = Vec::new();
        for path in paths {
            if roots
                .iter()
                .any(|root| path.starts_with(root) || root.starts_with(path))
            {
                if !self.single_rollouts.contains(path) || !path.is_file() {
                    return self.collect_automatic(ledger, now_ms);
                }
                files.push(path.clone());
            }
        }
        collect_with_retry(|| {
            self.collect_once(
                ledger,
                now_ms,
                false,
                true,
                self.discovery_ready.then_some(files.as_slice()),
            )
        })
    }

    fn verify_and_collect(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput> {
        collect_with_retry(|| self.collect_once(ledger, now_ms, true, false, None))
    }
}

impl CodexProvider {
    fn collect_once(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
        verify_unchanged: bool,
        automatic: bool,
        changed_files: Option<&[PathBuf]>,
    ) -> Result<Option<ProviderScanOutput>> {
        let mut out = ProviderScanOutput::default();
        if !self.codex_home.exists() {
            self.deferred_logs_ms = None;
            self.log_retry = None;
            return Ok(Some(out));
        }

        // Upgrade legacy paths before looking up this scope's cursors.
        ledger.normalize_scope_paths_and_checkpoints(
            ProviderId::Codex,
            &self.scope,
            std::slice::from_ref(&self.codex_home),
        )?;
        let scope = ScanScope {
            provider: ProviderId::Codex,
            key: &self.scope,
        };
        let generation = ledger.scan_version(scope)?.generation;

        let mut discovery_warnings = Vec::new();
        let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let files = if let Some(changed) = changed_files {
            changed.to_vec()
        } else {
            self.discovery_ready = false;
            self.single_rollouts.clear();
            discover_codex_rollouts(&self.codex_home, &mut discovery_warnings)
        };
        for path in files {
            let key = thread_id_from_path(&path.to_string_lossy()).unwrap_or_else(|| {
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .to_ascii_lowercase()
            });
            groups.entry(key).or_default().push(path);
        }
        let discovery_complete = discovery_warnings.is_empty();
        out.diagnostics.warnings.extend(discovery_warnings);
        let mut groups: Vec<_> = groups.into_values().collect();
        groups.sort_unstable_by(|a, b| a[0].cmp(&b[0]));
        let recheck_path = if changed_files.is_none() {
            self.file_recheck.select(now_ms, groups.iter().flatten())
        } else {
            None
        };

        let mut batch = ScanBatch::default();
        for paths in groups {
            let mut group_complete = discovery_complete;
            let single = paths.len() == 1;
            let mut plans = Vec::with_capacity(paths.len());
            for path in paths {
                let recheck = verify_unchanged || recheck_path.as_ref() == Some(&path);
                match fs::metadata(&path) {
                    Ok(meta) if meta.is_file() => {
                        out.diagnostics.files_scanned += 1;
                        plans.push(LogFilePlan::new(
                            ledger,
                            scope,
                            path,
                            &meta,
                            |state: &CodexParserState| {
                                (state.anchor_hash.as_deref(), state.partial_len)
                            },
                            ScanPolicy {
                                now_ms,
                                recheck,
                                hot_append: !recheck && changed_files.is_some() && single,
                            },
                        )?);
                    }
                    Ok(_) => group_complete = false,
                    Err(error) => {
                        group_complete = false;
                        out.diagnostics.warnings.push(format!(
                            "读取 Codex 会话元数据 {} 失败: {error}",
                            path.display()
                        ));
                    }
                }
            }
            if changed_files.is_none() && single && plans.len() == 1 {
                self.single_rollouts
                    .insert(PathBuf::from(&plans[0].source_path));
            }
            let has_history = plans.iter().any(|plan| plan.has_history);
            let mut scan_full_group = plans.iter().any(|plan| {
                plan.requires_rebuild()
                    || plan.start.as_ref().is_some_and(|start| {
                        // Older checkpoints had all fingerprints, but no timestamp boundary.
                        start.state.last_identity_ms.is_none()
                            && !start.state.seen_identity_counts.is_empty()
                    })
            });

            for attempt in 0..2 {
                let mut staged = ScanBatch::default();
                let mut malformed_lines = 0;
                let mut oversized_lines = 0;
                let mut invalid_records = 0;
                let mut complete = group_complete;
                let mut retry = false;
                for plan in &plans {
                    let Some(mut start) = plan.start(scan_full_group) else {
                        continue;
                    };
                    #[cfg(test)]
                    if let Some(hook) = self.pre_scan_hook.as_mut() {
                        hook(&plan.path);
                    }
                    let res = match scan_codex_rollout_incremental(
                        &self.scope,
                        &plan.path,
                        start.offset,
                        &mut start.line,
                        &mut start.state,
                    ) {
                        Ok(res) => res,
                        Err(error) => {
                            complete = false;
                            out.diagnostics.warnings.push(format!(
                                "读取 Codex 会话 {} 失败: {error}",
                                plan.path.display()
                            ));
                            continue;
                        }
                    };
                    #[cfg(test)]
                    if let Some(hook) = self.post_scan_hook.as_mut() {
                        hook(&plan.path);
                    }
                    if !start.state.compact_ordinals(&res.events) {
                        retry = true;
                        break;
                    }
                    let Some(verified) = self.append_cache.verify(
                        &plan.path,
                        start.offset,
                        start.anchor.as_deref(),
                        res.end_offset,
                        &res.segment_hash,
                        plan.policy,
                    ) else {
                        if attempt == 0 {
                            retry = true;
                            break;
                        }
                        complete = false;
                        out.diagnostics.warnings.push(format!(
                            "Codex 会话 {} 在扫描期间发生并发改写，已跳过本次提交等待下次重扫",
                            plan.path.display()
                        ));
                        continue;
                    };

                    malformed_lines += res.malformed_lines;
                    oversized_lines += res.oversized_lines;
                    invalid_records += res.invalid_records;
                    if scan_full_group && plan.has_history {
                        staged.replaced_paths.push(plan.source_path.clone());
                    }
                    start.state.partial_len = res.partial_len;
                    start.state.anchor_hash = Some(verified.anchor_hash);
                    staged.events.extend(res.events);
                    staged.snapshots.extend(res.snapshots);
                    staged.checkpoints.push(ScanCheckpoint {
                        key: plan.key.clone(),
                        provider: ProviderId::Codex,
                        file_identity: verified.file_identity,
                        mtime_ms: verified.mtime_ms,
                        byte_offset: res.end_offset,
                        line_number: start.line,
                        parser_state_json: serde_json::to_string(&start.state).ok(),
                        updated_at_ms: now_ms,
                    });
                }
                if retry {
                    scan_full_group = true;
                    continue;
                }
                if batch.append_group(staged, scan_full_group && has_history, complete) {
                    out.diagnostics.parse_errors += malformed_lines;
                    out.diagnostics.oversized_lines += oversized_lines;
                    out.diagnostics.invalid_records += invalid_records;
                } else {
                    out.diagnostics.warnings.push(format!(
                        "Codex 同会话存在未完成扫描，已暂缓 {} 的全量替换",
                        plans[0].path.display()
                    ));
                }
                break;
            }
        }

        // Stage all log-derived changes until the final source check passes.
        // Rollouts can still commit while the optional log source is busy.
        let db_path = self.codex_home.join("logs_2.sqlite");
        let mut deferred_logs_ms = None;
        let missing = matches!(
            fs::symlink_metadata(&db_path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        );
        if missing {
            self.log_retry = None;
        } else if let Some(retry) = self
            .log_retry
            .as_ref()
            .filter(|r| automatic && now_ms < r.after_ms && now_ms >= r.after_ms - r.delay_ms)
        {
            deferred_logs_ms = Some(retry.after_ms);
            out.diagnostics.warnings.push(retry.warning.clone());
        }
        if !missing || !batch.events.is_empty() {
            let cp_key = format!(
                "cdx:{}:logs2:{}",
                self.scope,
                normalize_prefix_path(&db_path)
            );
            let prev_cp = ledger.get_checkpoint(&cp_key)?;
            let prev_cursor: Option<LogsDbCursor> = prev_cp
                .as_ref()
                .and_then(|cp| cp.parser_state_json.as_deref())
                .and_then(|s| serde_json::from_str(s).ok());
            let new_threads: BTreeSet<_> = batch
                .events
                .iter()
                .filter(|e| {
                    e.duration_ms.is_some()
                        && e.response_end_ms.is_some()
                        && e.response_received_at_ms.is_none()
                })
                .map(|e| e.session_id.clone())
                .collect();

            if !missing && deferred_logs_ms.is_none() {
                let scan = LogScan {
                    path: &db_path,
                    scope: &self.scope,
                    key: &cp_key,
                    previous: prev_cp.as_ref().zip(prev_cursor.as_ref()),
                    new_threads: &new_threads,
                    now_ms,
                };
                match scan.collect(ledger, &batch, automatic, &mut deferred_logs_ms) {
                    Ok(changes) => {
                        self.log_retry = None;
                        if let Some(changes) = changes {
                            changes.apply(&mut batch);
                        }
                    }
                    Err(error) => {
                        let delay_ms = self
                            .log_retry
                            .as_ref()
                            .map_or(5_000, |retry| (retry.delay_ms * 2).min(300_000));
                        let after_ms = now_ms.saturating_add(delay_ms);
                        let warning = format!("无法只读采集 logs_2.sqlite：{error:#}");
                        out.diagnostics.warnings.push(warning.clone());
                        self.log_retry = Some(LogRetry {
                            after_ms,
                            delay_ms,
                            warning,
                        });
                        deferred_logs_ms = Some(after_ms);
                    }
                }
            }
            // Commit pending thread ids with the rollout, without advancing
            // the log cursor. A restart must not lose a late timing match.
            if (missing || deferred_logs_ms.is_some()) && !new_threads.is_empty() {
                if let (Some(mut cp), Some(mut cursor)) = (prev_cp, prev_cursor) {
                    let old_len = cursor.pending_threads.len();
                    cursor.pending_threads.extend(new_threads);
                    if cursor.pending_threads.len() != old_len {
                        cp.parser_state_json = Some(serde_json::to_string(&cursor)?);
                        batch.checkpoints.push(cp);
                    }
                }
            }
        }

        #[cfg(test)]
        if let Some(hook) = self.before_commit_hook.take() {
            hook();
        }
        let Some((ev_changed, snap_changed)) = batch.commit(ledger, scope, generation)? else {
            return Ok(None);
        };
        self.discovery_ready = discovery_complete && out.diagnostics.warnings.is_empty();
        self.deferred_logs_ms = deferred_logs_ms;
        out.changed = ev_changed > 0 || snap_changed > 0;
        out.events = batch.events;
        out.snapshots = batch.snapshots;

        Ok(Some(out))
    }
}

struct RolloutScanOut {
    end_offset: u64,
    segment_hash: String,
    partial_len: Option<u64>,
    events: Vec<UsageEvent>,
    snapshots: Vec<QuotaSnapshot>,
    malformed_lines: usize,
    oversized_lines: usize,
    invalid_records: usize,
}

fn scan_codex_rollout_incremental(
    scope_key: &str,
    path: &Path,
    start_offset: u64,
    line_number: &mut u64,
    parser: &mut CodexParserState,
) -> Result<RolloutScanOut> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start_offset))?;
    let mut line_buf = JsonlLineBuffer::default();
    let mut chunk = vec![0u8; READ_BUFFER_BYTES];
    let mut abs_offset = start_offset;
    let mut end_offset = start_offset;
    // O(1)-memory exact SHA-256 over consumed bytes `[start_offset..end_offset]`
    let mut running_hasher = Sha256::new();
    let mut committed_hasher = running_hasher.clone();
    let source_path = normalize_prefix_path(path);

    let mut events = Vec::new();
    let mut snapshots = Vec::new();
    let mut malformed_lines = 0usize;
    let mut oversized_lines = 0usize;
    let mut invalid_records = 0usize;

    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let slice = &chunk[..n];
        if let Some(last_nl) = slice.iter().rposition(|&b| b == b'\n') {
            running_hasher.update(&slice[..=last_nl]);
            committed_hasher = running_hasher.clone();
            if last_nl + 1 < n {
                running_hasher.update(&slice[last_nl + 1..n]);
            }
        } else {
            running_hasher.update(slice);
        }
        line_buf.push_borrowed(slice, abs_offset, |line_opt, next_off| {
            end_offset = next_off;
            *line_number += 1;
            match line_opt {
                None => {
                    oversized_lines += 1;
                }
                Some(line) => {
                    if line.is_empty() {
                        return;
                    }
                    let parsed =
                        parser.parse_line_scoped(scope_key, line, &source_path, *line_number);
                    if parsed.malformed {
                        malformed_lines += 1;
                    }
                    if parsed.invalid_record {
                        invalid_records += 1;
                    }
                    events.extend(parsed.events);
                    snapshots.extend(parsed.snapshots);
                }
            }
        });
        abs_offset += n as u64;
    }

    Ok(RolloutScanOut {
        end_offset,
        partial_len: (abs_offset > end_offset).then_some(abs_offset),
        segment_hash: digest_to_hex(&committed_hasher.finalize()),
        events,
        snapshots,
        malformed_lines,
        oversized_lines,
        invalid_records,
    })
}

fn discover_codex_rollouts(codex_home: &Path, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for sub in ["sessions", "archived_sessions"] {
        collect_jsonl_recursive(&codex_home.join(sub), &mut files, warnings);
    }
    files.sort();
    files
}

fn collect_jsonl_recursive(dir: &Path, out: &mut Vec<PathBuf>, warnings: &mut Vec<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                warnings.push(format!(
                    "枚举 Codex 会话目录 {} 失败: {error}",
                    dir.display()
                ));
            }
            return;
        }
    };
    for entry in entries {
        match entry.and_then(|entry| Ok((entry.path(), entry.file_type()?))) {
            Ok((path, ty)) if ty.is_dir() || (ty.is_symlink() && path.is_dir()) => {
                collect_jsonl_recursive(&path, out, warnings);
            }
            Ok((path, _)) if path.extension().is_some_and(|e| e == "jsonl") => out.push(path),
            Ok(_) => {}
            Err(error) => warnings.push(format!(
                "读取 Codex 会话目录 {} 失败: {error}",
                dir.display()
            )),
        }
    }
}

pub fn thread_id_from_path(file_path: &str) -> Option<String> {
    static THREAD_RE: OnceLock<Regex> = OnceLock::new();
    let re = THREAD_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[\\/])rollout-.*-([a-f\d]{8}-[a-f\d]{4}-[a-f\d]{4}-[a-f\d]{4}-[a-f\d]{12})\.jsonl$")
            .unwrap()
    });
    re.captures(file_path)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

// ============================================================================
// JSON Helper Functions
// ============================================================================

fn val_at<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            return Some(v);
        }
    }
    None
}

fn str_at(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    let s = val_at(obj, keys)?.as_str()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn f64_at(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<f64> {
    val_at(obj, keys)?.as_f64().filter(|v| v.is_finite())
}

fn u64_at(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    let v = val_at(obj, keys)?;
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 {
        Some(f.floor() as u64)
    } else {
        None
    }
}

fn parse_timestamp_ms(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    if let Some(n) = v.as_f64().filter(|n| n.is_finite()) {
        return Some(if n > 10_000_000_000.0 {
            n.round() as i64
        } else {
            (n * 1_000.0).round() as i64
        });
    }
    let s = v.as_str()?;
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration as StdDuration, SystemTime};
    use tempfile::tempdir;

    #[test]
    fn batched_timings_keep_sessions_and_ambiguous_responses_separate() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE logs (id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER, thread_id TEXT, target TEXT, feedback_log_body TEXT)").unwrap();
        let mut events = Vec::new();
        for (thread, times) in [
            ("11111111-2222-3333-4444-555555555555", &[2, 4][..]),
            ("22222222-2222-3333-4444-555555555555", &[3][..]),
        ] {
            let path = format!("rollout-day-{thread}.jsonl");
            let mut parser = CodexParserState::default();
            parser.parse_line(r#"{"timestamp":1,"type":"turn_context","payload":{"turn_id":"t1","model":"gpt-6.2-sol"}}"#, &path, 1);
            let message = serde_json::json!({"timestamp":5,"type":"response_item",
                "payload":{"type":"message","role":"assistant","id":"m1","content":"x".repeat(8192)}});
            parser.parse_line(&message.to_string(), &path, 2);
            events.extend(parser.parse_line(r#"{"timestamp":6,"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"output_tokens":1}}}}"#, &path, 3).events);
            for ts in times {
                conn.execute("INSERT INTO logs VALUES (NULL, ?1, 0, ?2, 'codex_http_client::client', ?3)",
                    params![ts, thread, r#"api.path="/responses" http.method="POST" status=200 transport="responses_http" wire_api="responses" model="gpt-6.2-sol" headers={}"#]).unwrap();
            }
        }
        assert_eq!(events.len(), 2);
        let refs: Vec<_> = events.iter().collect();
        assert_eq!(
            match_http_response_timings(&conn, &refs, HashSet::new()).unwrap(),
            vec![(1, 3000)]
        );
    }

    #[test]
    fn log_change_mid_scan_discards_results_and_releases_view() {
        let temp = tempdir().unwrap();
        let db = temp.path().join("logs_2.sqlite");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE logs(id INTEGER PRIMARY KEY);")
            .unwrap();
        let stamp = logs2_fingerprint(&db).unwrap();
        let count = |conn: &Connection| -> Result<i64> {
            Ok(conn.query_row("SELECT COUNT(*) FROM logs", [], |row| row.get(0))?)
        };
        let result = query_stable_logs(&db, &stamp, false, |conn| {
            let rows = count(conn)?;
            writer.execute("INSERT INTO logs VALUES (1)", [])?;
            Ok(rows)
        });
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("查询期间日志已变化"));
        let stamp = logs2_fingerprint(&db).unwrap();
        assert_eq!(query_stable_logs(&db, &stamp, false, count).unwrap(), 1);
    }

    #[test]
    fn failed_log_reads_back_off_then_recover_without_another_notification() {
        let temp = tempdir().unwrap();
        let db = temp.path().join("logs_2.sqlite");
        let writer = Connection::open(db).unwrap();
        let mut provider = CodexProvider::with_home(temp.path().to_owned());
        let mut ledger = Ledger::open_in_memory().unwrap();
        let now = 1_796_025_800_000;
        for (offset, next) in [(0, 5_000), (5_000, 15_000)] {
            let out = provider
                .collect_automatic(&mut ledger, now + offset)
                .unwrap();
            assert!(!out.diagnostics.warnings.is_empty());
            assert_eq!(provider.deferred_logs_ms, Some(now + next));
        }
        writer
            .execute_batch(
                "CREATE TABLE logs(id INTEGER PRIMARY KEY, ts INTEGER, ts_nanos INTEGER,
             thread_id TEXT, target TEXT, feedback_log_body TEXT);",
            )
            .unwrap();
        provider
            .collect_automatic(&mut ledger, now + 14_999)
            .unwrap();
        assert_eq!(provider.deferred_logs_ms, Some(now + 15_000));
        let out = provider
            .collect_automatic(&mut ledger, now + 15_000)
            .unwrap();
        assert!(out.diagnostics.warnings.is_empty());
        assert_eq!(provider.deferred_logs_ms, None);
        assert!(provider.log_retry.is_none());
    }

    #[test]
    fn missing_home_cancels_deferred_log_scan() {
        let temp = tempdir().unwrap();
        let mut provider = CodexProvider::with_home(temp.path().join("missing"));
        provider.deferred_logs_ms = Some(30_000);
        let mut ledger = Ledger::open_in_memory().unwrap();
        let out = provider.collect_automatic(&mut ledger, 30_000).unwrap();
        assert!(!out.changed);
        assert_eq!(provider.deferred_logs_ms, None);
    }

    #[test]
    fn stale_replacement_cannot_overwrite_a_newer_commit_from_another_connection() {
        let temp = tempdir().unwrap();
        let home = temp.path().join("codex");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let filename = "rollout-2026-11-30-11111111-2222-3333-4444-555555555555.jsonl";
        let rollout = sessions.join(filename);
        let archive = home.join("archived_sessions").join(filename);
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        let ledger_path = temp.path().join("ledger.sqlite");
        let mut first = Ledger::open(&ledger_path).unwrap();
        let mut second = Ledger::open(&ledger_path).unwrap();
        let mut slow = CodexProvider::with_home(home.clone());
        let mut fast = CodexProvider::with_home(home);
        let now = 1_796_025_800_000;
        let record = |input| {
            let tokens = serde_json::json!({"input_tokens": input, "output_tokens": 100});
            format!(
                "{}\n",
                serde_json::json!({
                    "timestamp": "2026-11-30T08:00:00Z", "type": "event_msg",
                    "payload": {
                        "type": "token_count", "model": "gpt-6.2-sol",
                        "info": {"last_token_usage": tokens, "total_token_usage": tokens}
                    }
                })
            )
        };
        for path in [&rollout, &archive] {
            fs::write(path, record(10_000)).unwrap();
        }
        slow.verify_and_collect(&mut first, now).unwrap();
        for path in [&rollout, &archive] {
            fs::write(path, record(20_000)).unwrap();
        }
        let scope = slow.scope_key();
        let checkpoint = crate::providers::log_checkpoint_key(
            ProviderId::Codex,
            &scope,
            &normalize_prefix_path(&rollout),
        );
        slow.before_commit_hook = Some(Box::new(move || {
            fs::write(&rollout, record(30_000)).unwrap();
            fs::write(&archive, record(30_000)).unwrap();
            assert!(
                fast.verify_and_collect(&mut second, now + 2)
                    .unwrap()
                    .changed
            );
            for path in [&rollout, &archive] {
                fs::remove_file(path).unwrap();
            }
        }));
        assert!(
            !slow
                .verify_and_collect(&mut first, now + 1)
                .unwrap()
                .changed
        );
        assert_eq!(
            first
                .get_checkpoint(&checkpoint)
                .unwrap()
                .unwrap()
                .updated_at_ms,
            now + 2
        );
        let rows = first
            .load_usage_events_scoped(Some(ProviderId::Codex), Some(&scope), None)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].uncached_input_tokens, 30_000);
    }

    #[test]
    fn codex_concurrent_prefix_rewrite_during_incremental_scan_recovers_full_tokens() {
        let dir = tempdir().unwrap();
        let codex_home = dir.path().join(".codex");
        let sessions = codex_home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let rollout =
            sessions.join("rollout-2026-11-30-11111111-2222-3333-4444-555555555555.jsonl");

        let rec_1000 = "{\"timestamp\":\"2026-11-30T08:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
        let rec_9000 = "{\"timestamp\":\"2026-11-30T08:00:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":9000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":9000,\"cached_input_tokens\":0,\"output_tokens\":100}}}}\n";
        let rec_2000 = "{\"timestamp\":\"2026-11-30T08:01:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":2000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":11000,\"cached_input_tokens\":0,\"output_tokens\":200}}}}\n";
        let rec_3000 = "{\"timestamp\":\"2026-11-30T08:02:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":3000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":14000,\"cached_input_tokens\":0,\"output_tokens\":300}}}}\n";

        fs::write(&rollout, rec_1000).unwrap();
        let mut ledger = Ledger::open_in_memory().unwrap();
        let mut provider = CodexProvider::with_home(codex_home);
        let now_ms = 1_796_025_800_000i64;

        // Scan 1: clean baseline = 1,000
        assert!(
            provider
                .collect_incremental(&mut ledger, now_ms)
                .unwrap()
                .changed
        );
        let sum1: u64 = ledger
            .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
            .unwrap()
            .iter()
            .map(|e| e.uncached_input_tokens)
            .sum();
        assert_eq!(sum1, 1_000);

        // Append rec_2000 so pre-check PASSES on `[rec_1000]` and chooses incremental resume!
        fs::write(&rollout, format!("{rec_1000}{rec_2000}")).unwrap();
        File::options()
            .write(true)
            .open(&rollout)
            .unwrap()
            .set_modified(SystemTime::now() + StdDuration::from_secs(5))
            .unwrap();

        // Fire exact TOCTOU attack RIGHT AFTER pre-check passes and BEFORE incremental read:
        // rewrite already-checked prefix 1,000 -> 9,000 AND append 3,000!
        let mut fired = false;
        let rewritten = format!("{rec_9000}{rec_2000}{rec_3000}");
        provider.pre_scan_hook = Some(Box::new(move |p: &Path| {
            if !fired {
                fired = true;
                fs::write(p, &rewritten).unwrap();
            }
        }));

        // Attempt 0 detects mutated prefix via `verify_file_anchor_after_scan`, automatically
        // retries from offset 0 on Attempt 1, and commits 9,000 + 2,000 + 3,000 = 14,000 (NOT 6,000)!
        assert!(
            provider
                .collect_incremental(&mut ledger, now_ms + 3_000)
                .unwrap()
                .changed
        );
        let sum2: u64 = ledger
            .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
            .unwrap()
            .iter()
            .map(|e| e.uncached_input_tokens)
            .sum();
        assert_eq!(
            sum2, 14_000,
            "concurrent prefix rewrite after pre-check must NEVER be laundered into 6,000; must recover 14,000"
        );

        // Also test persistent concurrent mutation across BOTH attempt 0 and attempt 1:
        // scanner must NOT commit a laundered anchor hash, and the subsequent settled scan must recover!
        let rec_5000 = "{\"timestamp\":\"2026-11-30T08:03:00Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"model\":\"gpt-6.2-sol\",\"info\":{\"last_token_usage\":{\"input_tokens\":5000,\"cached_input_tokens\":0,\"output_tokens\":100},\"total_token_usage\":{\"input_tokens\":19000,\"cached_input_tokens\":0,\"output_tokens\":400}}}}\n";
        let settled_content = format!("{rec_9000}{rec_2000}{rec_3000}{rec_5000}");
        fs::write(&rollout, &settled_content).unwrap();
        File::options()
            .write(true)
            .open(&rollout)
            .unwrap()
            .set_modified(SystemTime::now() + StdDuration::from_secs(10))
            .unwrap();

        let mut mut_count = 0usize;
        let rec_9000_b = rec_9000.to_string();
        let rec_2000_b = rec_2000.to_string();
        let rec_3000_b = rec_3000.to_string();
        let rec_5000_b = rec_5000.to_string();
        provider.pre_scan_hook = None;
        provider.post_scan_hook = Some(Box::new(move |p: &Path| {
            mut_count += 1;
            if mut_count <= 2 {
                // Mutate file AFTER scan reads and BEFORE post-scan anchor check on BOTH attempts!
                let mut_first =
                    rec_9000_b.replace("9000", if mut_count == 1 { "8888" } else { "7777" });
                fs::write(
                    p,
                    format!("{mut_first}{rec_2000_b}{rec_3000_b}{rec_5000_b}"),
                )
                .unwrap();
            }
        }));
        let out_busy = provider
            .collect_incremental(&mut ledger, now_ms + 6_000)
            .unwrap();
        assert!(
            !out_busy.diagnostics.warnings.is_empty(),
            "persistent mutation across both attempts must emit a warning and skip torn commit"
        );
        // Settled content written after transient writes stop; clear hook and verify clean recovery!
        provider.post_scan_hook = None;
        fs::write(&rollout, &settled_content).unwrap();
        File::options()
            .write(true)
            .open(&rollout)
            .unwrap()
            .set_modified(SystemTime::now() + StdDuration::from_secs(15))
            .unwrap();
        assert!(
            provider
                .collect_incremental(&mut ledger, now_ms + 9_000)
                .unwrap()
                .changed
        );
        let sum3: u64 = ledger
            .load_usage_events_scoped(Some(ProviderId::Codex), Some(&provider.scope_key()), None)
            .unwrap()
            .iter()
            .map(|e| e.uncached_input_tokens)
            .sum();
        assert_eq!(
            sum3, 19_000,
            "settled follow-up scan must cleanly recover 19,000"
        );
    }
}
