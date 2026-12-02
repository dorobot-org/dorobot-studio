//! Run-directory discovery and `dora.log` parsing.
//!
//! This module deliberately depends on `std` and `serde_json` only. It has no
//! Makepad or Studio backend types, so every rule below can be exercised with
//! `cargo test -p dorobot-plugin-diagnostics` without a window, GPU or Dora.
//!
//! Directory shape (see `runtime/src/main.rs` and
//! `crates/dorobot-studio-core/src/api/workflow.rs`):
//!
//! ```text
//! runs/studio-<epoch-millis>/
//!   config.json             runtime Config (model, socket, run_id, …)
//!   dataflow.yaml           generated Dora graph
//!   dora.log                stdout + stderr of `dora run --log-format json`
//!   startup.json            once the scene is ready
//!   progress.json           live scene counters
//!   recording-status.json   phase/frames/saved/dataset
//!   controller.json         latest controller input
//!   command.json            latest safe command
//!   stop                    written by Studio when it asks the runtime to stop
//!   failure-<role>.json     written by the runtime on a guarded failure
//!                           (legacy runs may still have failure-*.txt)
//! ```
//!
//! Nothing here assumes every file exists: partial runs are the normal case
//! after an interrupted session.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Directory prefix used by `SimulationRuntime::start`.
pub const RUN_PREFIX: &str = "studio-";
/// How many log lines the UI keeps by default. The tail reader never loads the
/// whole file when it is larger than this (plus one line of scan slack).
pub const DEFAULT_TAIL_LINES: usize = 5_000;
/// Each "Load more" click raises the in-memory read limit by this many lines.
pub const TAIL_STEP_LINES: usize = 5_000;
/// Hard ceiling for "Load more". 50 000 lines is still a few tens of MiB at
/// worst and keeps a single accidental click from loading a multi-GB log.
pub const MAX_TAIL_LINES: usize = 50_000;
const TAIL_CHUNK: usize = 64 * 1024;
/// Buffer used by the streaming full-log copy. The copy never holds more than
/// this many bytes of the log in memory at once.
pub const COPY_CHUNK: usize = 64 * 1024;
/// Number of collision suffixes tried before a full-log export gives up.
const MAX_EXPORT_SUFFIX: u32 = 999;
/// Hard byte ceiling for the tail scan. 32 MiB holds the 50 000-line in-memory
/// limit for the 450-550 byte lines seen in real Dora logs, while still keeping
/// a newline-free multi-GB log from being read into memory.
pub const MAX_TAIL_BYTES: u64 = 32 * 1024 * 1024;

// ------------------------------------------------------------------- levels --

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    /// A line that carried no recognisable level. Kept visible at every
    /// threshold: that is usually a panic or a launcher error, the lines a user
    /// opens this panel to find.
    Unknown,
}

impl LogLevel {
    /// Parse the spellings emitted by tracing, `log`, Dora and the launcher.
    pub fn parse(value: &str) -> Option<Self> {
        let token = value
            .trim()
            .trim_matches(|c: char| matches!(c, '[' | ']' | '"' | '\'' | ',' | ':' | '(' | ')'))
            .to_ascii_uppercase();
        Some(match token.as_str() {
            "TRACE" | "TRC" => Self::Trace,
            "DEBUG" | "DBG" => Self::Debug,
            "INFO" | "INF" | "NOTICE" => Self::Info,
            "WARN" | "WARNING" | "WRN" => Self::Warn,
            "ERROR" | "ERR" | "CRITICAL" | "FATAL" => Self::Error,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Unknown => "LOG",
        }
    }

    /// Rank used only for lines that do have a level; `Unknown` bypasses the
    /// comparison in [`LogLevel::passes`].
    fn rank(self) -> u8 {
        match self {
            Self::Trace => 0,
            Self::Debug => 1,
            Self::Info => 2,
            Self::Warn => 3,
            Self::Error => 4,
            Self::Unknown => 5,
        }
    }

    /// Unknown lines always pass. The launcher, a crashed node and a Python
    /// traceback often emit no level at all, so hiding them behind a threshold
    /// would hide exactly the failure the user is looking for.
    pub fn passes(self, minimum: Self) -> bool {
        self == Self::Unknown || minimum == Self::Unknown || self.rank() >= minimum.rank()
    }
}

// --------------------------------------------------------------- log lines --

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub level: LogLevel,
    /// Dora/tracing target, module, node or logger name when one was present.
    pub source: Option<String>,
    pub message: String,
    /// Timestamp as emitted (ISO-8601 or epoch millis). Not normalised, so a
    /// mixed log remains readable and round-trips through export.
    pub ts: Option<String>,
    /// The original line, used as a lossless fallback for export and search.
    pub raw: String,
    /// Lowercased `display()` + `raw`, computed once at parse time so filtering
    /// a large window does not rebuild it for every keystroke.
    search_lower: String,
    /// Lowercased `source`, precomputed for the same reason.
    source_lower: String,
    /// The line carried an explicit severity (JSON `level` field, a plain-text
    /// `LEVEL:` token, or a message-embedded `INFO:` prefix). Captured
    /// stdout/stderr lines without such a level are not explicit, so a panic
    /// continuation may upgrade them.
    explicit_severity: bool,
}

impl LogLine {
    /// Parse one line. Blank lines return `None`; anything else is always
    /// represented, even when it is not JSON or has no level.
    pub fn parse(line: &str) -> Option<Self> {
        let raw = line.trim_end_matches('\r').to_string();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let json = if trimmed.starts_with('{') {
            serde_json::from_str::<serde_json::Value>(trimmed)
                .ok()
                .and_then(|value| Self::from_json(&raw, &value))
        } else {
            None
        };
        Some(json.unwrap_or_else(|| Self::from_plain(&raw, trimmed)))
    }

    /// Tracing's JSON subscriber nests the message under `fields`; Dora also
    /// accepts flatter shapes. Only JSON objects are treated as records.
    fn from_json(raw: &str, value: &serde_json::Value) -> Option<Self> {
        let object = value.as_object()?;
        let level_field = ["level", "severity", "level_name", "lvl"]
            .iter()
            .find_map(|key| object.get(*key));
        let mut level = level_field
            .and_then(json_level)
            .unwrap_or(LogLevel::Unknown);
        let message = ["message", "msg", "event"]
            .iter()
            .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
            .map(str::to_owned)
            .or_else(|| {
                object
                    .get("fields")
                    .and_then(serde_json::Value::as_object)
                    .and_then(|fields| fields.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| raw.trim().to_owned());
        // Dora puts the node name in `node_id` and leaves `target: null` on
        // captured node stdout/stderr. Prefer the node, then the tracing target.
        let source = ["node_id", "target", "module", "source", "node", "logger"]
            .iter()
            .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
            .map(str::to_owned);
        let ts = ["timestamp", "time", "ts", "@timestamp"]
            .iter()
            .find_map(|key| object.get(*key).and_then(json_ts));
        let capture_channel = level_field
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| {
                matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "stdout" | "stderr"
                )
            });
        let message_level = message_level(&message);
        // Python's `logging` writes INFO/WARNING to stderr, so the channel says
        // Warn while the message prefix says `INFO:root:...`. For captured
        // stdout/stderr channels the message-embedded level wins.
        let message_override =
            message_level.filter(|_| capture_channel || level == LogLevel::Unknown);
        if let Some(message_level) = message_override {
            level = message_level;
        }
        // A node's captured stdout/stderr is not a severity, but a panic that
        // went through either channel must still survive the Error threshold.
        if is_panic_message(&message) {
            level = LogLevel::Error;
        }
        let explicit_severity = level_field
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| LogLevel::parse(text).is_some())
            || message_override.is_some();
        let mut line = Self::new(level, source, message, ts, raw.to_owned());
        line.explicit_severity = explicit_severity;
        Some(line)
    }

    fn from_plain(raw: &str, text: &str) -> Self {
        let (ts, mut level, source, body) = split_plain(text);
        // A plain `LEVEL:` token is an explicit severity; a panic promoted only
        // by its message is handled as a header in the continuation pass.
        let explicit_severity = level != LogLevel::Unknown;
        if is_panic_message(text) {
            level = LogLevel::Error;
        }
        let mut line = Self::new(level, source, body.to_owned(), ts, raw.to_owned());
        line.explicit_severity = explicit_severity;
        line
    }

    fn new(
        level: LogLevel,
        source: Option<String>,
        message: String,
        ts: Option<String>,
        raw: String,
    ) -> Self {
        let mut line = Self {
            level,
            source,
            message,
            ts,
            raw,
            search_lower: String::new(),
            source_lower: String::new(),
            explicit_severity: false,
        };
        line.search_lower = format!("{}\n{}", line.display(), line.raw).to_lowercase();
        line.source_lower = line.source.as_deref().unwrap_or_default().to_lowercase();
        line
    }

    /// Change the level after parsing (panic continuation). The cached search
    /// string embeds `display()`, which contains the level label, so refresh it.
    fn set_level(&mut self, level: LogLevel) {
        if self.level != level {
            self.level = level;
            self.search_lower = format!("{}\n{}", self.display(), self.raw).to_lowercase();
        }
    }

    /// One human-readable line, used by the panel and by export.
    pub fn display(&self) -> String {
        let mut out = String::new();
        if let Some(ts) = &self.ts {
            out.push_str(ts);
            out.push(' ');
        }
        out.push_str(self.level.label());
        if let Some(source) = &self.source {
            out.push(' ');
            out.push_str(source);
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&self.message);
        out
    }

    /// Export preserves the raw line when it was not recognised, so a consumer
    /// can still grep the original JSON.
    pub fn to_export(&self) -> String {
        if self.level == LogLevel::Unknown && !self.raw.trim().is_empty() {
            self.raw.clone()
        } else {
            self.display()
        }
    }
}

fn json_level(value: &serde_json::Value) -> Option<LogLevel> {
    // `dora --log-format json` emits a string level. Numeric severities from
    // other producers are deliberately *not* guessed here: an unrecognised
    // number becomes `Unknown`, which stays visible at every threshold.
    let text = value.as_str()?;
    if let Some(level) = LogLevel::parse(text) {
        return Some(level);
    }
    // Dora tags node stdout/stderr captures as pseudo-levels. Map them to the
    // channel's conventional severity; `LogLevel::parse` stays severity-only.
    match text.trim().to_ascii_lowercase().as_str() {
        "stdout" => Some(LogLevel::Info),
        "stderr" => Some(LogLevel::Warn),
        _ => None,
    }
}

/// A panic header: the line that starts a Rust panic or Python traceback.
/// `RUST_BACKTRACE` alone is only a hint, not a header.
fn is_panic_header(message: &str) -> bool {
    message.contains("panicked at")
        || (message.trim_start().starts_with("thread '") && message.contains("panicked"))
        || message.contains("Traceback (most recent call last)")
}

/// Signatures that mean "this line is part of a crash", regardless of channel.
fn is_panic_message(message: &str) -> bool {
    is_panic_header(message) || message.contains("RUST_BACKTRACE")
}

/// A severity written at the start of the message itself, as Python's
/// `logging` does on stderr: `INFO:root:...`, `[WARNING] ...`.
fn message_level(message: &str) -> Option<LogLevel> {
    let trimmed = message.trim_start();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return LogLevel::parse(&rest[..end]);
        }
    }
    let token_end = trimmed
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(trimmed.len());
    if trimmed[token_end..].starts_with(':') {
        return LogLevel::parse(&trimmed[..token_end]);
    }
    None
}

/// How many following lines can belong to one panic header.
const PANIC_CONTINUATION_LINES: usize = 64;

/// Rust 1.73+ prints the panic payload on the next line and Python prints the
/// traceback body below the header. Upgrade those continuation lines so the
/// Error view shows the whole failure, not just its first line.
fn apply_panic_continuations(lines: &mut [LogLine]) {
    let mut remaining = 0usize;
    let mut header_source: Option<String> = None;
    for line in lines.iter_mut() {
        if is_panic_header(&line.message) {
            line.set_level(LogLevel::Error);
            remaining = PANIC_CONTINUATION_LINES;
            header_source = line.source.clone();
            continue;
        }
        if remaining == 0 {
            continue;
        }
        remaining -= 1;
        // Any explicit level ends the panic window immediately, even when it
        // comes from the same source: it is ordinary output, not panic detail.
        if line.explicit_severity {
            remaining = 0;
            header_source = None;
            continue;
        }
        // Header without a source only owns source-less continuation lines.
        // Never touch node-scoped stdout/stderr just because the panic header
        // came from the launcher.
        let same_source = match &header_source {
            Some(header) => line.source.as_deref() == Some(header.as_str()),
            None => line.source.is_none(),
        };
        if same_source {
            line.set_level(LogLevel::Error);
        }
    }
}

fn json_ts(value: &serde_json::Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        (!text.is_empty()).then(|| text.to_owned())
    } else {
        value.as_u64().map(|number| number.to_string())
    }
}

/// Split `[ts] [level] [source:] message` without regex.
fn split_plain(text: &str) -> (Option<String>, LogLevel, Option<String>, &str) {
    if let Some(inner) = text.strip_prefix('[') {
        if let Some(end) = inner.find(']') {
            let head = &inner[..end];
            let (ts, level, source) = scan_head(head, true);
            let body = inner[end + 1..].trim_start();
            return (ts, level, source, if body.is_empty() { text } else { body });
        }
    }
    let (ts, level, source, consumed) = scan_head_len(text, false);
    (ts, level, source, text[consumed..].trim_start())
}

fn scan_head(head: &str, bracketed: bool) -> (Option<String>, LogLevel, Option<String>) {
    let (ts, level, source, _) = scan_head_len(head, bracketed);
    (ts, level, source)
}

fn scan_head_len(text: &str, bracketed: bool) -> (Option<String>, LogLevel, Option<String>, usize) {
    let mut ts = None;
    let mut level = LogLevel::Unknown;
    let mut source = None;
    let mut rest = text;

    if let Some((word, tail)) = take_word(rest) {
        if looks_like_timestamp(word) {
            ts = Some(word.to_owned());
            rest = tail;
        }
    }
    if let Some((word, tail)) = take_word(rest) {
        if let Some(parsed) = plain_level_token(word, bracketed) {
            level = parsed;
            rest = tail;
        }
    }
    if level != LogLevel::Unknown {
        if let Some((word, tail)) = take_word(rest) {
            let candidate = word.trim_end_matches(':');
            let explicit_target = word.ends_with(':') && is_source_token(candidate);
            // Inside `[...]` everything after the level is metadata, so a bare
            // token may be the target. Outside, require the `target:` colon
            // that tracing emits; otherwise the token is probably the message.
            if explicit_target || (bracketed && is_source_token(candidate)) {
                source = Some(candidate.to_owned());
                rest = tail;
            }
        }
    }
    (ts, level, source, text.len() - rest.len())
}

fn take_word(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if text.is_empty() {
        return None;
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    Some((&text[..end], &text[end..]))
}

/// A plain-text level is only accepted in three shapes:
///
/// - inside `[...]`, where the whole token is metadata: `[INFO]`;
/// - `LEVEL:` with the colon: `WARN: battery low`;
/// - a standalone all-uppercase level: `2026-… INFO dora_daemon: ready`.
///
/// The uppercase test is what keeps `Info about calibration` intact: the old
/// "first word that parses as a level" rule stripped `Info` and showed
/// `about calibration`.
fn plain_level_token(word: &str, bracketed: bool) -> Option<LogLevel> {
    if bracketed {
        return LogLevel::parse(word);
    }
    if let Some(prefix) = word.strip_suffix(':') {
        if let Some(level) = LogLevel::parse(prefix) {
            return Some(level);
        }
    }
    let has_letter = word.chars().any(|c| c.is_ascii_alphabetic());
    let no_lowercase = !word.chars().any(|c| c.is_ascii_lowercase());
    if has_letter && no_lowercase {
        return LogLevel::parse(word);
    }
    None
}

/// Only three timestamp shapes count, so `studio-1700000000000` is not
/// mistaken for a clock and stripped from the message.
fn looks_like_timestamp(word: &str) -> bool {
    let word = word.trim_matches(|c: char| c == '[' || c == ']');
    starts_with_iso_date(word) || contains_clock(word) || is_epoch_millis(word)
}

fn starts_with_iso_date(word: &str) -> bool {
    let bytes = word.as_bytes();
    bytes.len() >= 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

fn contains_clock(word: &str) -> bool {
    word.as_bytes().windows(8).any(|window| {
        window[2] == b':'
            && window[5] == b':'
            && window[..2].iter().all(u8::is_ascii_digit)
            && window[3..5].iter().all(u8::is_ascii_digit)
            && window[6..8].iter().all(u8::is_ascii_digit)
    })
}

fn is_epoch_millis(word: &str) -> bool {
    matches!(word.len(), 10 | 13) && word.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_source_token(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '@'))
}

// ------------------------------------------------------------------- filter --

#[derive(Clone, Debug)]
pub struct LogFilter {
    pub min_level: LogLevel,
    pub keyword: String,
    pub source: String,
}

impl Default for LogFilter {
    fn default() -> Self {
        Self {
            min_level: LogLevel::Trace,
            keyword: String::new(),
            source: String::new(),
        }
    }
}

impl LogFilter {
    /// One-off convenience. The panel uses [`PreparedFilter`] so the keyword
    /// and source are lowercased once per keystroke, not once per line.
    pub fn matches(&self, line: &LogLine) -> bool {
        PreparedFilter::new(self).matches(line)
    }
}

/// A filter whose keyword and source have already been trimmed and lowercased.
///
/// Built once per UI event; [`matches`](PreparedFilter::matches) then only
/// scans the precomputed per-line search string.
#[derive(Clone, Debug)]
pub struct PreparedFilter {
    pub min_level: LogLevel,
    keyword: String,
    source: String,
}

impl Default for PreparedFilter {
    fn default() -> Self {
        Self::new(&LogFilter::default())
    }
}

impl PreparedFilter {
    pub fn new(filter: &LogFilter) -> Self {
        Self {
            min_level: filter.min_level,
            keyword: filter.keyword.trim().to_lowercase(),
            source: filter.source.trim().to_lowercase(),
        }
    }

    pub fn matches(&self, line: &LogLine) -> bool {
        if !line.level.passes(self.min_level) {
            return false;
        }
        if !self.keyword.is_empty() && !line.search_lower.contains(&self.keyword) {
            return false;
        }
        if !self.source.is_empty() && !line.source_lower.contains(&self.source) {
            return false;
        }
        true
    }
}

pub fn filter_lines<'a>(lines: &'a [LogLine], filter: &PreparedFilter) -> Vec<&'a LogLine> {
    lines.iter().filter(|line| filter.matches(line)).collect()
}

// --------------------------------------------------------------- run model --

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// A `failure-<role>.json` (or legacy `failure-*.txt`) exists.
    Failed,
    /// Studio wrote the `stop` marker.
    Stopped,
    /// No exit marker. This is not a liveness check; a crashed run also lands
    /// here. Live detection stays out of scope for D-03.3.
    Unmarked,
}

impl RunStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Unmarked => "no exit marker",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunInfo {
    pub run_id: String,
    pub dir: PathBuf,
    /// Epoch milliseconds parsed from `studio-<millis>`.
    pub started_ms: Option<u64>,
    /// Newest mtime of `dora.log` (fallback: the directory itself).
    pub modified: Option<SystemTime>,
    pub status: RunStatus,
    /// One-line summary of `failure-<role>.json` (legacy `failure-*.txt`).
    pub failure: Option<String>,
    /// Dataset recorded from this run, read from `recording-status.json`.
    pub dataset: Option<PathBuf>,
    /// `recording-status.json` was present. Its absence is a legacy run where
    /// only `dataset/meta/info.json` can be checked.
    pub recording_status_present: bool,
    /// `phase` from `recording-status.json`: idle/recording/saving/review/
    /// saved/error. `None` when the file or field is missing.
    pub recording_phase: Option<String>,
    /// `saved` counter from `recording-status.json`. The runtime increments it
    /// every time an episode is saved; 0 means only `meta/info.json` exists so
    /// far. `None` when the file or field is missing.
    pub saved_episodes: Option<u64>,
    pub log_path: PathBuf,
    pub log_bytes: u64,
}

impl RunInfo {
    pub fn started_utc(&self) -> Option<String> {
        self.started_ms.map(format_utc_ms)
    }

    /// A dataset is only usable when Replay can open it.
    ///
    /// LeRobot writes `meta/info.json` while the dataset is being created, so
    /// that file alone does not mean an episode finished. For runs that have a
    /// `recording-status.json`, at least one episode must have been saved
    /// (`saved >= 1`). The latest `phase` cannot be used here: after the next
    /// take starts it becomes `recording` again even though an earlier episode
    /// in the same dataset is perfectly replayable. Very old runs without the
    /// status file fall back to the metadata check only.
    pub fn dataset_ready(&self) -> bool {
        let Some(path) = &self.dataset else {
            return false;
        };
        if !path.join("meta/info.json").is_file() {
            return false;
        }
        if self.recording_status_present {
            self.saved_episodes.unwrap_or(0) >= 1
        } else {
            true
        }
    }

    /// Why "Open replay" is disabled, including the recorded phase. `None`
    /// when the dataset is ready or when no dataset was recorded at all.
    pub fn dataset_blocker(&self) -> Option<String> {
        let dataset = self.dataset.as_ref()?;
        if self.dataset_ready() {
            return None;
        }
        if self.recording_status_present {
            let phase = self.recording_phase.as_deref().unwrap_or("unknown");
            let saved = self.saved_episodes.unwrap_or(0);
            if saved == 0 {
                Some(format!(
                    "no saved episode yet (recording phase: {phase}, saved episodes: 0)"
                ))
            } else {
                Some(format!(
                    "dataset is incomplete or missing meta/info.json (recording phase: {phase}, saved episodes: {saved})"
                ))
            }
        } else {
            Some(format!(
                "dataset is incomplete or missing meta/info.json (no recording-status.json for {}; legacy fallback)",
                dataset.display()
            ))
        }
    }
}

/// Discover `runs/studio-*` directories newest-first. A missing runs directory
/// is an empty result, not an error: first launch has nothing to show.
pub fn discover_runs(runs_dir: &Path) -> Vec<RunInfo> {
    let Ok(entries) = fs::read_dir(runs_dir) else {
        return Vec::new();
    };
    let mut runs: Vec<RunInfo> = entries
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            if !dir.is_dir() {
                return None;
            }
            let run_id = entry.file_name().to_string_lossy().into_owned();
            if !run_id.starts_with(RUN_PREFIX) {
                return None;
            }
            Some(read_run(dir, run_id))
        })
        .collect();
    runs.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| b.run_id.cmp(&a.run_id))
    });
    runs
}

fn read_run(dir: PathBuf, run_id: String) -> RunInfo {
    let started_ms = run_id
        .strip_prefix(RUN_PREFIX)
        .and_then(|stamp| stamp.parse::<u64>().ok());
    let log_path = dir.join("dora.log");
    let log_bytes = fs::metadata(&log_path).map(|meta| meta.len()).unwrap_or(0);
    let modified = fs::metadata(&log_path)
        .and_then(|meta| meta.modified())
        .or_else(|_| fs::metadata(&dir).and_then(|meta| meta.modified()))
        .ok();
    let failure_path = find_failure(&dir);
    let failure = failure_path.as_deref().and_then(read_failure).map(|text| {
        // Keep the panel row readable; the full file remains on disk.
        truncate_chars(&text, 240)
    });
    let status = if failure_path.is_some() {
        RunStatus::Failed
    } else if dir.join("stop").is_file() {
        RunStatus::Stopped
    } else {
        RunStatus::Unmarked
    };
    let recording = recording_status(&dir);
    RunInfo {
        run_id,
        dir,
        started_ms,
        modified,
        status,
        failure,
        dataset: recording.dataset,
        recording_status_present: recording.present,
        recording_phase: recording.phase,
        saved_episodes: recording.saved,
        log_path,
        log_bytes,
    }
}

fn find_failure(dir: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("failure-"))
        .map(|entry| entry.path())
        .collect();
    // Deterministic order, and prefer the JSON the current runtime writes over
    // a legacy text file left by an older runtime.
    candidates.sort();
    candidates
        .iter()
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .cloned()
        .or_else(|| candidates.into_iter().next())
}

/// Parse `failure-<role>.json`. The runtime writes it with `write_json`
/// (`to_vec_pretty`), so a naive "first line" reader would show `{`.
fn read_failure(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(failure_summary(&text))
}

fn failure_summary(text: &str) -> String {
    if let Ok(serde_json::Value::Object(object)) =
        serde_json::from_str::<serde_json::Value>(text.trim())
    {
        let prefix = ["node", "role", "stage"]
            .iter()
            .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let body = ["error", "message", "reason"]
            .iter()
            .find_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty());
        return match (prefix, body) {
            (Some(prefix), Some(body)) => format!("{prefix}: {body}"),
            (Some(prefix), None) => prefix.to_owned(),
            (None, Some(body)) => body.to_owned(),
            (None, None) => "runtime reported a failure".to_owned(),
        };
    }
    // Either a legacy text failure or an unparseable JSON file. Skip the
    // structural punctuation so the row never starts with `{` or `[`.
    text.lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with('{')
                && !line.starts_with('}')
                && !line.starts_with('[')
                && !line.starts_with(']')
        })
        .map(str::to_owned)
        .unwrap_or_else(|| "runtime reported a failure".to_owned())
}

struct RecordingStatus {
    present: bool,
    phase: Option<String>,
    saved: Option<u64>,
    dataset: Option<PathBuf>,
}

fn recording_status(dir: &Path) -> RecordingStatus {
    let path = dir.join("recording-status.json");
    let present = path.is_file();
    let value = present.then(|| read_json(&path)).flatten();
    let phase = value
        .as_ref()
        .and_then(|value| value.get("phase"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let saved = value
        .as_ref()
        .and_then(|value| value.get("saved"))
        .and_then(serde_json::Value::as_u64);
    let dataset = value
        .as_ref()
        .and_then(|value| value.get("dataset"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    RecordingStatus {
        present,
        phase,
        saved,
        dataset,
    }
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

// ---------------------------------------------------------------- log tail --

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogTail {
    pub lines: Vec<String>,
    pub total_bytes: u64,
    /// True when older lines existed before the tail we read.
    pub truncated: bool,
    /// True when the scan stopped at `MAX_TAIL_BYTES` rather than at a line
    /// boundary. "Load more" cannot move past this: the older bytes were never
    /// read. The full-log export is the only way to see them.
    pub byte_capped: bool,
}

/// Read the last `max_lines` lines without loading the whole file.
///
/// The file is scanned backwards in 64 KiB chunks. If the scan would exceed
/// `MAX_TAIL_BYTES`, the oldest read line is dropped and the result is marked
/// truncated; `byte_capped` says the cap, not the line count, was the reason.
/// When the whole 32 MiB window is one partial line the buffer is cleared, so
/// `lines` is empty while `total_bytes > 0` and `byte_capped` is still true.
/// Missing files stay an `io::Error` so callers can tell "no log" apart from
/// "empty log".
pub fn read_log_tail(path: &Path, max_lines: usize) -> io::Result<LogTail> {
    let mut file = File::open(path)?;
    let total_bytes = file.metadata()?.len();
    if total_bytes == 0 {
        return Ok(LogTail {
            total_bytes,
            ..LogTail::default()
        });
    }
    let max_lines = max_lines.max(1);
    let mut position = total_bytes;
    let mut newlines = 0usize;
    let mut buffer: Vec<u8> = Vec::new();
    // One extra newline covers the common "file ends with '\n'" case.
    while position > 0 && newlines < max_lines + 1 && total_bytes - position < MAX_TAIL_BYTES {
        let size = (TAIL_CHUNK as u64).min(position) as usize;
        position -= size as u64;
        file.seek(SeekFrom::Start(position))?;
        let mut chunk = vec![0u8; size];
        file.read_exact(&mut chunk)?;
        newlines += chunk.iter().filter(|byte| **byte == b'\n').count();
        chunk.extend_from_slice(&buffer);
        buffer = chunk;
    }
    // The loop leaves `position > 0` for two reasons: enough newlines, or the
    // byte ceiling. Only the latter is a byte cap. Checking the scanned byte
    // count alone would also flag a chunk that crossed 32 MiB while reaching
    // the requested line count.
    let byte_capped = newlines < max_lines + 1 && position > 0;
    let mut truncated = position > 0;
    if truncated {
        // The first chunk boundary is almost always mid-line; drop it.
        if let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
            buffer.drain(..=newline);
        } else {
            buffer.clear();
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
        // Older lines were dropped even when the whole file fit in one chunk.
        truncated = true;
    }
    Ok(LogTail {
        lines,
        total_bytes,
        truncated,
        byte_capped,
    })
}

pub fn parse_lines(lines: &[String]) -> Vec<LogLine> {
    let mut parsed: Vec<LogLine> = lines
        .iter()
        .filter_map(|line| LogLine::parse(line))
        .collect();
    apply_panic_continuations(&mut parsed);
    parsed
}

#[derive(Clone, Debug)]
pub struct LoadedLog {
    pub lines: Vec<LogLine>,
    pub truncated: bool,
    pub total_bytes: u64,
    pub byte_capped: bool,
}

pub fn load_run_log(run: &RunInfo, max_lines: usize) -> io::Result<LoadedLog> {
    let tail = read_log_tail(&run.log_path, max_lines)?;
    Ok(LoadedLog {
        lines: parse_lines(&tail.lines),
        truncated: tail.truncated,
        total_bytes: tail.total_bytes,
        byte_capped: tail.byte_capped,
    })
}

// ------------------------------------------------------------------ export --

/// Write the current filtered view as `run-<id>-<utc>.log` inside `dir`.
///
/// The name is claimed with `create_new`, so two exports in the same second get
/// distinct files instead of silently overwriting each other. A failed write
/// removes the partial target.
pub fn export_filtered(
    lines: &[&LogLine],
    run_id: &str,
    dir: &Path,
    now_ms: u64,
) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let stem = format!("run-{}-{}", sanitize_run_id(run_id), compact_utc_ms(now_ms));
    let (path, mut file) = unique_export_path(dir, &stem)?;
    let mut output = String::new();
    for line in lines {
        output.push_str(&line.to_export());
        output.push('\n');
    }
    if let Err(error) = file.write_all(output.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

/// Copy the **whole** `dora.log` for `run` to `dir`, returning the target and
/// the number of bytes actually copied.
///
/// Unlike [`export_filtered`], this does not touch the in-memory view: it reads
/// the source in [`COPY_CHUNK`] pieces and writes them straight to the target,
/// so a 2 GiB log costs one 64 KiB buffer rather than 2 GiB of RAM.
///
/// Name: `run-<run_id>-full-<YYYYMMDD-HHMMSS>.log` (UTC export time).
///
/// Overwrite policy: an export is never overwritten. If the timestamped name
/// already exists (two clicks inside the same second), `-2`, `-3`, … is
/// appended to the stem. This keeps earlier snapshots of a still-growing log.
pub fn export_full_log(run: &RunInfo, dir: &Path, now_ms: u64) -> io::Result<(PathBuf, u64)> {
    let stem = format!(
        "run-{}-full-{}",
        sanitize_run_id(&run.run_id),
        compact_utc_ms(now_ms)
    );
    export_full_log_as(&run.log_path, dir, &stem)
}

/// Same as [`export_full_log`] but with an explicit stem, for tests and for
/// callers that already sanitised the name. The `.log` suffix and any
/// collision suffix are added here. Returns the target path and the exact
/// number of bytes copied, which is what the panel reports.
pub fn export_full_log_as(log_path: &Path, dir: &Path, stem: &str) -> io::Result<(PathBuf, u64)> {
    fs::create_dir_all(dir)?;
    let (path, mut output) = unique_export_path(dir, stem)?;
    // Do not leave a half-written file behind when the source disappears
    // mid-copy (or the disk fills). The target did not exist before this call.
    match copy_file_chunked(log_path, &mut output) {
        Ok(copied) => Ok((path, copied)),
        Err(error) => {
            drop(output);
            let _ = fs::remove_file(&path);
            Err(error)
        }
    }
}

/// Atomically claim a non-existing export path.
///
/// `exists()` followed by `File::create` races with a second click (and with
/// any other process writing to `exports/`). `create_new(true)` makes the
/// existence check and the creation one operation: `AlreadyExists` moves on to
/// the next suffix, every other error is returned unchanged.
fn unique_export_path(dir: &Path, stem: &str) -> io::Result<(PathBuf, File)> {
    for attempt in 1..=MAX_EXPORT_SUFFIX {
        let name = if attempt == 1 {
            format!("{stem}.log")
        } else {
            format!("{stem}-{attempt}.log")
        };
        let candidate = dir.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "refusing to overwrite an export: {} exports in {} already use this timestamp",
            MAX_EXPORT_SUFFIX,
            dir.display()
        ),
    ))
}

/// Stream a file into an already-created target and return the bytes copied.
///
/// The caller owns creation (see [`unique_export_path`]) so the copy can never
/// truncate a previous export as a side effect of opening the target.
pub fn copy_file_chunked(source: &Path, target: &mut File) -> io::Result<u64> {
    let mut input = File::open(source)?;
    let mut buffer = vec![0u8; COPY_CHUNK];
    copy_stream(&mut input, target, &mut buffer)
}

/// The streaming loop, separable from files so a test can prove that the reader
/// is never asked for more than the buffer size.
fn copy_stream<R: Read, W: Write>(
    input: &mut R,
    output: &mut W,
    buffer: &mut [u8],
) -> io::Result<u64> {
    let mut copied = 0u64;
    loop {
        let read = input.read(buffer)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        copied += read as u64;
    }
    Ok(copied)
}

fn sanitize_run_id(run_id: &str) -> String {
    let cleaned: String = run_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "run".to_owned()
    } else {
        cleaned
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// UTC `YYYY-MM-DD HH:MM:SS`. The panel labels this as UTC; local-time display
/// needs a timezone decision that D-03.3 deliberately leaves open.
pub fn format_utc_ms(milliseconds: u64) -> String {
    let seconds = (milliseconds / 1000) as i64;
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        day_seconds / 3600,
        (day_seconds % 3600) / 60,
        day_seconds % 60
    )
}

fn compact_utc_ms(milliseconds: u64) -> String {
    let seconds = (milliseconds / 1000) as i64;
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        day_seconds / 3600,
        (day_seconds % 3600) / 60,
        day_seconds % 60
    )
}

/// Howard Hinnant's civil-from-days, valid for the practical epoch range.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097; // [0, 146096]
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let mut shortened: String = text.chars().take(max).collect();
        shortened.push_str("...");
        shortened
    }
}

// ------------------------------------------------------------------- tests --

#[cfg(test)]
mod tests {
    use super::*;

    fn write_run(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("dora.log"), "").unwrap();
        dir
    }

    #[test]
    fn missing_runs_directory_is_empty() {
        let temp = tempfile::tempdir().unwrap();
        assert!(discover_runs(&temp.path().join("does-not-exist")).is_empty());
    }

    #[test]
    fn discovers_studio_dirs_newest_first() {
        let temp = tempfile::tempdir().unwrap();
        // Creation order matches the timestamp order so mtime and run id agree.
        for name in ["studio-100", "studio-200", "studio-300", "not-a-run"] {
            write_run(temp.path(), name);
        }
        fs::write(temp.path().join("studio-400"), "file, not a directory").unwrap();
        let runs = discover_runs(temp.path());
        let ids: Vec<_> = runs.iter().map(|run| run.run_id.as_str()).collect();
        assert_eq!(ids, ["studio-300", "studio-200", "studio-100"]);
        assert_eq!(runs[0].started_ms, Some(300));
    }

    #[test]
    fn metadata_reads_dataset_stop_and_failure_flags() {
        let temp = tempfile::tempdir().unwrap();
        let dir = write_run(temp.path(), "studio-1234");
        let missing_dataset = temp.path().join("missing-dataset");
        fs::write(
            dir.join("recording-status.json"),
            serde_json::json!({
                "phase": "saved",
                "saved": 1,
                "dataset": missing_dataset,
            })
            .to_string(),
        )
        .unwrap();
        let run = &discover_runs(temp.path())[0];
        assert_eq!(run.started_ms, Some(1234));
        assert_eq!(run.dataset.as_deref(), Some(missing_dataset.as_path()));
        assert_eq!(run.saved_episodes, Some(1));
        assert!(!run.dataset_ready());
        assert_eq!(run.status, RunStatus::Unmarked);

        fs::write(dir.join("stop"), "stop").unwrap();
        assert_eq!(discover_runs(temp.path())[0].status, RunStatus::Stopped);

        fs::write(dir.join("failure-1.txt"), "guard rejected command").unwrap();
        let run = &discover_runs(temp.path())[0];
        assert_eq!(run.status, RunStatus::Failed);
        assert_eq!(run.failure.as_deref(), Some("guard rejected command"));
    }

    #[test]
    fn legacy_run_without_recording_status_only_needs_dataset_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let dataset = temp.path().join("dataset");
        fs::create_dir_all(dataset.join("meta")).unwrap();
        fs::write(dataset.join("meta/info.json"), "{}").unwrap();
        let mut run = RunInfo {
            run_id: "studio-1".to_owned(),
            dir: temp.path().to_owned(),
            started_ms: Some(1),
            modified: None,
            status: RunStatus::Stopped,
            failure: None,
            dataset: Some(dataset),
            recording_status_present: false,
            recording_phase: None,
            saved_episodes: None,
            log_path: temp.path().join("dora.log"),
            log_bytes: 0,
        };
        assert!(run.dataset_ready(), "legacy fallback checks meta only");

        run.recording_status_present = true;
        run.recording_phase = Some("recording".to_owned());
        run.saved_episodes = Some(0);
        assert!(!run.dataset_ready());
        let blocker = run.dataset_blocker().unwrap();
        assert!(blocker.contains("recording"), "{blocker}");
        assert!(blocker.contains("saved episodes: 0"), "{blocker}");

        // A new take makes phase `recording` again, but the saved counter
        // proves the dataset already contains a finished episode.
        run.saved_episodes = Some(2);
        assert!(run.dataset_ready());
    }

    #[test]
    fn malformed_run_json_does_not_fail_discovery() {
        let temp = tempfile::tempdir().unwrap();
        let dir = write_run(temp.path(), "studio-9");
        fs::write(dir.join("recording-status.json"), "{oops").unwrap();
        fs::write(dir.join("config.json"), "[]").unwrap();
        let runs = discover_runs(temp.path());
        assert_eq!(runs.len(), 1);
        assert!(runs[0].dataset.is_none());
    }

    #[test]
    fn tail_keeps_the_last_lines_and_marks_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("dora.log");
        let body: String = (0..6000).map(|i| format!("line {i}\n")).collect();
        fs::write(&path, &body).unwrap();
        let tail = read_log_tail(&path, 5_000).unwrap();
        assert_eq!(tail.lines.len(), 5_000);
        assert_eq!(tail.lines.first().unwrap(), "line 1000");
        assert_eq!(tail.lines.last().unwrap(), "line 5999");
        assert!(tail.truncated);
        assert_eq!(tail.total_bytes, body.len() as u64);
    }

    #[test]
    fn tail_handles_small_empty_and_unterminated_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("dora.log");

        fs::write(&path, "a\nb\nc\n").unwrap();
        let tail = read_log_tail(&path, 100).unwrap();
        assert_eq!(tail.lines, ["a", "b", "c"]);
        assert!(!tail.truncated);

        fs::write(&path, "").unwrap();
        let tail = read_log_tail(&path, 100).unwrap();
        assert!(tail.lines.is_empty());
        assert!(!tail.truncated);
        assert_eq!(tail.total_bytes, 0);

        fs::write(&path, "a\nb").unwrap();
        assert_eq!(read_log_tail(&path, 100).unwrap().lines, ["a", "b"]);
    }

    #[test]
    fn missing_log_is_an_error_but_empty_log_is_not() {
        let temp = tempfile::tempdir().unwrap();
        assert!(read_log_tail(&temp.path().join("absent.log"), 10).is_err());
        let path = temp.path().join("empty.log");
        fs::write(&path, "").unwrap();
        assert!(read_log_tail(&path, 10).unwrap().lines.is_empty());
    }

    #[test]
    fn parses_tracing_json_lines() {
        let line = LogLine::parse(
            r#"{"timestamp":"2026-01-02T03:04:05Z","level":"WARN","fields":{"message":"late frame"},"target":"dora_core::node"}"#,
        )
        .unwrap();
        assert_eq!(line.level, LogLevel::Warn);
        assert_eq!(line.source.as_deref(), Some("dora_core::node"));
        assert_eq!(line.message, "late frame");
        assert_eq!(line.ts.as_deref(), Some("2026-01-02T03:04:05Z"));
        assert!(line.display().contains("WARN dora_core::node late frame"));
    }

    #[test]
    fn parses_flat_json_and_leaves_numeric_levels_unknown() {
        // Numeric severities are not guessed: dora emits strings, so a number
        // falls through to Unknown and stays visible at every threshold.
        let line =
            LogLine::parse(r#"{"level":40,"msg":"motor timeout","module":"guard","ts":123}"#)
                .unwrap();
        assert_eq!(line.level, LogLevel::Unknown);
        assert_eq!(line.source.as_deref(), Some("guard"));
        assert_eq!(line.message, "motor timeout");
        assert_eq!(line.ts.as_deref(), Some("123"));

        let line = LogLine::parse(r#"{"level":50,"msg":"motor stalled"}"#).unwrap();
        assert_eq!(line.level, LogLevel::Unknown);
        assert!(line.level.passes(LogLevel::Error));
    }

    #[test]
    fn dora_json_prefers_node_id_and_maps_stdout_and_stderr() {
        let line = LogLine::parse(
            r#"{"node_id":"sender","target":null,"level":"stdout","message":"[SENT] seq=1","timestamp":"2026-11-30T03:00:42.697341998Z","fields":null}"#,
        )
        .unwrap();
        assert_eq!(line.level, LogLevel::Info);
        assert_eq!(line.source.as_deref(), Some("sender"));

        let line = LogLine::parse(
            r#"{"node_id":null,"target":"dora daemon","level":"INFO","message":"ready"}"#,
        )
        .unwrap();
        assert_eq!(line.source.as_deref(), Some("dora daemon"));

        let line = LogLine::parse(
            r#"{"node_id":"sim","target":null,"level":"stderr","message":"motor warning"}"#,
        )
        .unwrap();
        assert_eq!(line.level, LogLevel::Warn);
        assert_eq!(line.source.as_deref(), Some("sim"));
    }

    #[test]
    fn panic_signatures_upgrade_stdout_and_unknown_lines_to_error() {
        for (level, message) in [
            ("stdout", "thread 'main' panicked at src/main.rs:1:2"),
            ("stderr", "panicked at 'index out of bounds'"),
            ("INFO", "Traceback (most recent call last):"),
            ("unknown", "set RUST_BACKTRACE=1 for a backtrace"),
        ] {
            let raw = serde_json::json!({
                "node_id": "sim",
                "level": level,
                "message": message,
            })
            .to_string();
            let line = LogLine::parse(&raw).unwrap();
            assert_eq!(
                line.level,
                LogLevel::Error,
                "{level} panic line must survive the Error threshold"
            );
            assert!(line.level.passes(LogLevel::Error));
        }
    }

    #[test]
    fn panic_continuations_upgrade_rust_and_python_details() {
        let lines = parse_lines(&[
            "thread 'main' panicked at src/main.rs:1:2:".to_owned(),
            "called `Option::unwrap()` on a `None` value".to_owned(),
            "some further context".to_owned(),
        ]);
        assert!(lines.iter().all(|line| line.level == LogLevel::Error));

        let lines = parse_lines(&[
            "Traceback (most recent call last):".to_owned(),
            "  File \"x.py\", line 1, in <module>".to_owned(),
            "ValueError: bad input".to_owned(),
        ]);
        assert!(lines.iter().all(|line| line.level == LogLevel::Error));
    }

    #[test]
    fn panic_continuation_stops_at_a_different_source() {
        let lines = parse_lines(&[
            serde_json::json!({"node_id":"sim","level":"stdout","message":"thread 'main' panicked at src/main.rs:1:2:"}).to_string(),
            serde_json::json!({"node_id":"sim","level":"stdout","message":"panic detail"}).to_string(),
            serde_json::json!({"node_id":"daemon","level":"INFO","message":"unrelated"}).to_string(),
            serde_json::json!({"node_id":"daemon","level":"stdout","message":"after"}).to_string(),
        ]);
        let levels: Vec<_> = lines.iter().map(|line| line.level).collect();
        assert_eq!(
            levels,
            [
                LogLevel::Error,
                LogLevel::Error,
                LogLevel::Info,
                LogLevel::Info
            ]
        );
    }

    #[test]
    fn explicit_level_ends_the_panic_window() {
        let lines = parse_lines(&[
            serde_json::json!({"node_id":"sim","level":"stdout","message":"thread 'main' panicked at src/main.rs:1:2:"}).to_string(),
            serde_json::json!({"node_id":"sim","level":"INFO","message":"still the same node"}).to_string(),
            serde_json::json!({"node_id":"sim","level":"stdout","message":"later detail"}).to_string(),
        ]);
        let levels: Vec<_> = lines.iter().map(|line| line.level).collect();
        assert_eq!(levels, [LogLevel::Error, LogLevel::Info, LogLevel::Info]);
    }

    #[test]
    fn source_less_panic_header_does_not_touch_node_lines() {
        let lines = parse_lines(&[
            "thread 'main' panicked at src/main.rs:1:2:".to_owned(),
            serde_json::json!({"node_id":"sender","level":"stdout","message":"[SENT] seq=1"})
                .to_string(),
            serde_json::json!({"node_id":"counter","level":"INFO","message":"healthy node"})
                .to_string(),
            serde_json::json!({"node_id":"sender","level":"stdout","message":"[SENT] seq=2"})
                .to_string(),
            "source-less panic payload".to_owned(),
        ]);
        let levels: Vec<_> = lines.iter().map(|line| line.level).collect();
        assert_eq!(
            levels,
            [
                LogLevel::Error,
                LogLevel::Info,
                LogLevel::Info,
                LogLevel::Info,
                LogLevel::Unknown,
            ],
            "node-scoped stdout and explicit INFO must keep their level"
        );
    }

    #[test]
    fn source_less_panic_header_upgrades_source_less_details() {
        let lines = parse_lines(&[
            "thread 'main' panicked at src/main.rs:1:2:".to_owned(),
            "called `Option::unwrap()` on a `None` value".to_owned(),
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace"
                .to_owned(),
        ]);
        assert!(lines.iter().all(|line| line.level == LogLevel::Error));
    }

    #[test]
    fn panic_continuation_window_is_bounded() {
        let mut raw = vec!["thread 'main' panicked at src/main.rs:1:2:".to_owned()];
        raw.extend((0..70).map(|index| format!("detail {index}")));
        let lines = parse_lines(&raw);
        assert_eq!(lines[0].level, LogLevel::Error);
        assert!(lines[1..=64]
            .iter()
            .all(|line| line.level == LogLevel::Error));
        assert!(lines[65..]
            .iter()
            .all(|line| line.level == LogLevel::Unknown));
    }

    #[test]
    fn stderr_message_level_overrides_the_channel_default() {
        for (message, expected) in [
            ("INFO:root:started", LogLevel::Info),
            ("WARNING:root:slow", LogLevel::Warn),
            ("ERROR:root:boom", LogLevel::Error),
            ("[DEBUG] detail", LogLevel::Debug),
            ("plain warning", LogLevel::Warn),
        ] {
            let raw = serde_json::json!({
                "node_id": "py",
                "level": "stderr",
                "message": message,
            })
            .to_string();
            let line = LogLine::parse(&raw).unwrap();
            assert_eq!(line.level, expected, "{message}");
        }

        let line =
            LogLine::parse(r#"{"node_id":"py","level":"stdout","message":"ERROR: not just info"}"#)
                .unwrap();
        assert_eq!(line.level, LogLevel::Error);
    }

    #[test]
    fn a_thread_name_only_line_is_not_a_panic() {
        let line = LogLine::parse(
            r#"{"node_id":"sim","level":"stdout","message":"thread 'worker' started"}"#,
        )
        .unwrap();
        assert_eq!(line.level, LogLevel::Info);
        assert!(!is_panic_message(&line.message));
    }

    #[test]
    fn failure_json_is_summarised_as_prefix_and_error() {
        // The current runtime writes exactly these two keys.
        let text = r#"{
  "node": "sim",
  "error": "failed to step the simulation: motor timeout while stepping"
}"#;
        assert_eq!(
            failure_summary(text),
            "sim: failed to step the simulation: motor timeout while stepping"
        );

        // Older/forward-compatible shapes may only carry the body.
        assert_eq!(failure_summary(r#"{"error":"boom"}"#), "boom");
        assert_eq!(failure_summary(r#"{"message":"boom"}"#), "boom");
        // A parseable object without the known keys still never shows `{`.
        assert_eq!(
            failure_summary("{\n  \"detail\": \"boom\"\n}"),
            "runtime reported a failure"
        );
        // Legacy text keeps its first content line.
        assert_eq!(
            failure_summary("{oops\nlegacy failure text"),
            "legacy failure text"
        );
    }

    #[test]
    fn parses_plain_tracing_and_bracket_lines() {
        let line = LogLine::parse("2026-01-02T03:04:05Z  INFO dora_core::node: ready").unwrap();
        assert_eq!(line.level, LogLevel::Info);
        assert_eq!(line.source.as_deref(), Some("dora_core::node"));
        assert_eq!(line.message, "ready");
        assert_eq!(line.ts.as_deref(), Some("2026-01-02T03:04:05Z"));

        let line = LogLine::parse("[2026-01-02T03:04:05Z INFO sim] started").unwrap();
        assert_eq!(line.level, LogLevel::Info);
        assert_eq!(line.source.as_deref(), Some("sim"));
        assert_eq!(line.message, "started");

        let line = LogLine::parse("[ERROR] driver: boom").unwrap();
        assert_eq!(line.level, LogLevel::Error);
        assert_eq!(line.message, "driver: boom");
    }

    #[test]
    fn keeps_non_json_and_blank_lines_honest() {
        let line = LogLine::parse("plain launcher message without a level").unwrap();
        assert_eq!(line.level, LogLevel::Unknown);
        assert_eq!(line.message, "plain launcher message without a level");
        assert!(LogLine::parse("   \n").is_none());
    }

    #[test]
    fn filter_combines_level_keyword_and_source() {
        let lines = parse_lines(&[
            "2026-01-02T03:04:05Z INFO sim: frame 1".to_owned(),
            "2026-01-02T03:04:06Z WARN sim: frame late".to_owned(),
            "2026-01-02T03:04:07Z ERROR guard: rejected".to_owned(),
            "raw message".to_owned(),
        ]);
        let filter = PreparedFilter::new(&LogFilter {
            min_level: LogLevel::Warn,
            keyword: "frame".to_owned(),
            source: "sim".to_owned(),
        });
        let matched = filter_lines(&lines, &filter);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].level, LogLevel::Warn);
    }

    #[test]
    fn unknown_level_lines_stay_visible_at_info() {
        let lines = parse_lines(&["raw message".to_owned()]);
        let filter = PreparedFilter::new(&LogFilter {
            min_level: LogLevel::Info,
            ..LogFilter::default()
        });
        assert_eq!(filter_lines(&lines, &filter).len(), 1);
    }

    #[test]
    fn export_writes_the_requested_name_and_content() {
        let temp = tempfile::tempdir().unwrap();
        let lines = parse_lines(&[
            "2026-01-02T03:04:05Z INFO sim: frame 1".to_owned(),
            r#"{"level":"ERROR","message":"boom"}"#.to_owned(),
        ]);
        let refs: Vec<_> = lines.iter().collect();
        let path = export_filtered(&refs, "studio-42", temp.path(), 0).unwrap();
        assert_eq!(
            path.file_name().unwrap(),
            "run-studio-42-19700101-000000.log"
        );
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("INFO sim frame 1"), "{body}");
        assert!(body.contains("ERROR boom"), "{body}");
    }

    #[test]
    fn filtered_exports_in_the_same_second_do_not_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let first_lines = parse_lines(&["INFO a: first".to_owned()]);
        let second_lines = parse_lines(&["INFO a: second".to_owned()]);
        let first_refs: Vec<_> = first_lines.iter().collect();
        let second_refs: Vec<_> = second_lines.iter().collect();
        let first = export_filtered(&first_refs, "studio-42", temp.path(), 0).unwrap();
        let second = export_filtered(&second_refs, "studio-42", temp.path(), 0).unwrap();

        assert_ne!(first, second);
        assert_eq!(
            first.file_name().unwrap(),
            "run-studio-42-19700101-000000.log"
        );
        assert_eq!(
            second.file_name().unwrap(),
            "run-studio-42-19700101-000000-2.log"
        );
        assert!(fs::read_to_string(&first).unwrap().contains("first"));
        assert!(fs::read_to_string(&second).unwrap().contains("second"));
        assert!(!fs::read_to_string(&first).unwrap().contains("second"));
    }

    #[test]
    fn utc_formatting_is_stable() {
        assert_eq!(format_utc_ms(0), "1970-01-01 00:00:00");
        assert_eq!(format_utc_ms(1_700_000_000_000), "2023-11-14 22:13:20");
        assert_eq!(compact_utc_ms(1_700_000_000_000), "20231114-221320");
    }

    #[test]
    fn run_id_is_sanitized_for_export() {
        assert_eq!(sanitize_run_id("studio-1/../x"), "studio-1____x");
        assert_eq!(sanitize_run_id(""), "run");
    }

    #[test]
    fn full_export_copies_the_whole_log_to_the_dated_path() {
        let temp = tempfile::tempdir().unwrap();
        let dir = write_run(temp.path(), "studio-500");
        let lines: String = (0..12_000).map(|i| format!("logged line {i}\n")).collect();
        fs::write(dir.join("dora.log"), &lines).unwrap();
        let run = &discover_runs(temp.path())[0];
        let exports = temp.path().join("exports");

        let (path, copied) = export_full_log(run, &exports, 0).unwrap();
        assert_eq!(copied, lines.len() as u64);
        assert_eq!(exports, path.parent().unwrap());
        assert_eq!(
            path.file_name().unwrap(),
            "run-studio-500-full-19700101-000000.log"
        );
        // The whole file, not just the 5 000-line tail the panel loads.
        assert_eq!(fs::read_to_string(&path).unwrap(), lines);
    }

    #[test]
    fn full_export_streams_large_files_in_bounded_chunks() {
        let temp = tempfile::tempdir().unwrap();
        let dir = write_run(temp.path(), "studio-777");
        // 2 MiB + 12 KiB: several COPY_CHUNK reads.
        let body: Vec<u8> = (0..(2 * 1024 * 1024 + 12_345))
            .map(|index| (index % 251) as u8)
            .collect();
        fs::write(dir.join("dora.log"), &body).unwrap();
        let run = &discover_runs(temp.path())[0];

        let (path, copied) = export_full_log(run, &temp.path().join("exports"), 0).unwrap();
        assert_eq!(copied, body.len() as u64);
        assert_eq!(fs::read(&path).unwrap(), body);

        // The reader is never asked for more than the caller's buffer, which is
        // what keeps the copy's peak memory bounded.
        struct BoundedReader {
            data: Vec<u8>,
            offset: usize,
            max_buffer: usize,
        }
        impl Read for BoundedReader {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                assert!(
                    buffer.len() <= self.max_buffer,
                    "copy_stream requested {} bytes (buffer is {})",
                    buffer.len(),
                    self.max_buffer
                );
                let remaining = &self.data[self.offset..];
                let count = remaining.len().min(buffer.len());
                buffer[..count].copy_from_slice(&remaining[..count]);
                self.offset += count;
                Ok(count)
            }
        }
        let data: Vec<u8> = (0..1_000).map(|index| (index % 97) as u8).collect();
        let mut reader = BoundedReader {
            data: data.clone(),
            offset: 0,
            max_buffer: 7,
        };
        let mut output = Vec::new();
        let copied = copy_stream(&mut reader, &mut output, &mut [0u8; 7]).unwrap();
        assert_eq!(copied, data.len() as u64);
        assert_eq!(output, data);
    }

    #[test]
    fn full_export_never_overwrites_an_existing_export() {
        let temp = tempfile::tempdir().unwrap();
        let dir = write_run(temp.path(), "studio-9");
        let run = &discover_runs(temp.path())[0];
        let exports = temp.path().join("exports");

        fs::write(dir.join("dora.log"), "first\n").unwrap();
        let (first, first_bytes) = export_full_log(run, &exports, 0).unwrap();
        fs::write(dir.join("dora.log"), "second\n").unwrap();
        let (second, second_bytes) = export_full_log(run, &exports, 0).unwrap();

        assert_eq!(first_bytes, 6);
        assert_eq!(second_bytes, 7);
        assert_ne!(first, second);
        assert_eq!(
            second.file_name().unwrap(),
            "run-studio-9-full-19700101-000000-2.log"
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "first\n");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second\n");
    }

    #[test]
    fn full_export_reports_missing_source_and_leaves_no_partial_file() {
        let temp = tempfile::tempdir().unwrap();
        let exports = temp.path().join("exports");
        let missing = temp.path().join("no-such-run").join("dora.log");
        let error = export_full_log_as(&missing, &exports, "run-studio-1-full-19700101-000000")
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let leftovers: Vec<_> = fs::read_dir(&exports).unwrap().flatten().collect();
        assert!(leftovers.is_empty(), "no partial export should remain");
    }
}
