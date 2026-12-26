//! Background runtime for per-session `schedule` and `file-change` triggers.
//!
//! Runs as a single cancellable background task (`run_trigger_loop`) spawned by
//! the gateway daemon in standalone (`--no-node`) mode:
//! * Every 15s, evaluates all sessions' enabled `schedule` triggers against local
//!   time (or the trigger's `timezone` via `chrono_tz` when specified),
//!   deduplicating per `(session_id, trigger_id, minute_bucket)`.
//! * Every 3s, scans workspaces ONLY for sessions that have an enabled
//!   `file-change` trigger (zero filesystem overhead otherwise), establishing a
//!   non-firing baseline on first observation, accumulating created/modified/deleted
//!   matches across `debounceMs`, and firing through `event_engine`.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use multicc_core::js::{self, JsString, JsValue};
use multicc_core::session_records::RecordTable;
use regex::Regex;
use serde_json::Value;

use super::{event_engine, now_ms, App};

const SCHEDULE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const FILE_POLL_INTERVAL: Duration = Duration::from_secs(3);

pub(crate) const MAX_SCAN_DEPTH: usize = 20;
pub(crate) const MAX_SCAN_FILES: usize = 20_000;
const MIN_DEBOUNCE_MS: i64 = 500;
const MAX_DEBOUNCE_MS: i64 = 60_000;
const DEFAULT_DEBOUNCE_MS: i64 = 3_000;

pub(crate) const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".dart_tool",
    "build",
    ".multicc-worktrees",
    "dist",
    ".next",
    "vendor",
    ".venv",
    "__pycache__",
];

// ── Cron Expression Parser & Matcher (5-field & 6-field) ────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CronExpr {
    /// Optional seconds bitmask (bits 0..=59) for 6-field cron expressions.
    seconds: Option<u64>,
    /// Minutes bitmask (bits 0..=59).
    minutes: u64,
    /// Hours bitmask (bits 0..=23).
    hours: u64,
    /// Day-of-month bitmask (bits 1..=31).
    dom: u64,
    /// Month bitmask (bits 1..=12).
    months: u64,
    /// Day-of-week bitmask (bits 0..=6; both 0 and 7 normalize to 0 = Sunday).
    dow: u64,
}

fn parse_strict_u32(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok()
}

fn parse_cron_field(source: &str, min: u32, max: u32, is_dow: bool) -> Option<u64> {
    if source.is_empty() {
        return None;
    }
    let mut mask = 0u64;
    for raw_part in source.split(',') {
        let part = raw_part.trim_matches(js::is_js_whitespace_char);
        if part.is_empty() {
            return None;
        }
        let slash_parts: Vec<&str> = part.split('/').collect();
        let (range_str, step, has_step) = match slash_parts.len() {
            1 => (slash_parts[0], 1u32, false),
            2 => {
                let step = parse_strict_u32(slash_parts[1]).filter(|&s| s > 0)?;
                (slash_parts[0], step, true)
            }
            _ => return None,
        };
        let (lo, hi) = if range_str == "*" {
            (min, max)
        } else if range_str.contains('-') {
            let dash_parts: Vec<&str> = range_str.split('-').collect();
            if dash_parts.len() != 2 {
                return None;
            }
            (
                parse_strict_u32(dash_parts[0])?,
                parse_strict_u32(dash_parts[1])?,
            )
        } else {
            let n = parse_strict_u32(range_str)?;
            if has_step {
                (n, max)
            } else {
                (n, n)
            }
        };
        if lo < min || hi > max || lo > hi {
            return None;
        }
        let mut val = lo;
        while val <= hi {
            mask |= 1u64 << val;
            match val.checked_add(step) {
                Some(next) => val = next,
                None => break,
            }
        }
    }
    if is_dow && (mask & (1u64 << 7)) != 0 {
        mask |= 1u64 << 0;
        mask &= !(1u64 << 7);
    }
    (mask != 0).then_some(mask)
}

impl CronExpr {
    /// Parse a standard 5-field (`min hour dom mon dow`) or 6-field
    /// (`sec min hour dom mon dow`) cron expression.
    pub(crate) fn parse(expression: &str) -> Option<Self> {
        let parts: Vec<&str> = expression
            .split(js::is_js_whitespace_char)
            .filter(|segment| !segment.is_empty())
            .collect();
        let (seconds, rest) = match parts.len() {
            5 => (None, &parts[..]),
            6 => (Some(parse_cron_field(parts[0], 0, 59, false)?), &parts[1..]),
            _ => return None,
        };
        let minutes = parse_cron_field(rest[0], 0, 59, false)?;
        let hours = parse_cron_field(rest[1], 0, 23, false)?;
        let dom = parse_cron_field(rest[2], 1, 31, false)?;
        let months = parse_cron_field(rest[3], 1, 12, false)?;
        let dow = parse_cron_field(rest[4], 0, 7, true)?;
        Some(Self {
            seconds,
            minutes,
            hours,
            dom,
            months,
            dow,
        })
    }

    fn matches_minute_fields(&self, min: u32, hour: u32, dom: u32, mon: u32, dow: u32) -> bool {
        let dow = if dow == 7 { 0 } else { dow };
        if min > 59 || hour > 23 || !(1..=31).contains(&dom) || !(1..=12).contains(&mon) || dow > 6
        {
            return false;
        }
        if (self.minutes & (1u64 << min)) == 0
            || (self.hours & (1u64 << hour)) == 0
            || (self.months & (1u64 << mon)) == 0
        {
            return false;
        }
        let dom_hit = (self.dom & (1u64 << dom)) != 0;
        let dow_hit = (self.dow & (1u64 << dow)) != 0;
        let dom_restricted = self.dom.count_ones() != 31;
        let dow_restricted = self.dow.count_ones() != 7;
        if dom_restricted && dow_restricted {
            dom_hit || dow_hit
        } else {
            dom_hit && dow_hit
        }
    }

    /// Check whether this expression is due at `dt` under the 5-second poll
    /// loop (deduplicated at minute granularity — AI turns are minute-scale,
    /// not sub-minute). For 5-field expressions this checks minute/hour/dom/mon/dow.
    /// For 6-field expressions it waits until a matching second has been reached
    /// within the minute (with a narrow final `>= 55s` catch-up window so
    /// seconds `56..=59` are never skipped between 5s ticks without firing 14s
    /// early).
    pub(crate) fn matches_minute_due<Z: TimeZone>(&self, dt: &DateTime<Z>) -> bool {
        if !self.matches_minute_fields(
            dt.minute(),
            dt.hour(),
            dt.day(),
            dt.month(),
            dt.weekday().num_days_from_sunday(),
        ) {
            return false;
        }
        let Some(sec_mask) = self.seconds else {
            return true;
        };
        let sec = dt.second().min(59);
        let upto_mask = (1u64 << (sec + 1)) - 1;
        (sec_mask & upto_mask) != 0 || (sec >= 55 && sec_mask != 0)
    }

    #[cfg(test)]
    pub(crate) fn matches_parts(
        &self,
        sec: u32,
        min: u32,
        hour: u32,
        dom: u32,
        mon: u32,
        dow: u32,
    ) -> bool {
        if let Some(sec_mask) = self.seconds {
            if sec > 59 || (sec_mask & (1u64 << sec)) == 0 {
                return false;
            }
        }
        self.matches_minute_fields(min, hour, dom, mon, dow)
    }

    #[cfg(test)]
    pub(crate) fn matches_datetime<Z: TimeZone>(&self, dt: &DateTime<Z>) -> bool {
        self.matches_parts(
            dt.second(),
            dt.minute(),
            dt.hour(),
            dt.day(),
            dt.month(),
            dt.weekday().num_days_from_sunday(),
        )
    }
}

// ── Glob-to-Regex Compiler ──────────────────────────────────────────────────

/// Split a comma-separated glob pattern string without splitting commas inside
/// brace groups such as `src/**/*.{ts,tsx}`.
pub(crate) fn split_glob_patterns(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut brace_depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '{' => {
                brace_depth += 1;
                current.push(ch);
            }
            '}' => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if brace_depth == 0 => {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
    out
}

/// Extract glob patterns from a `file-change` trigger record, supporting
/// `paths` (array or string) as well as fallback keys `glob`, `pattern`, and
/// `watch`. Defaults to `["**/*"]` when omitted or empty.
pub(crate) fn extract_glob_patterns(trigger: &Value) -> Vec<String> {
    let mut patterns = Vec::new();
    for key in ["paths", "glob", "pattern", "watch"] {
        match trigger.get(key) {
            Some(Value::Array(items)) => {
                for item in items {
                    if let Some(text) = item.as_str() {
                        patterns.extend(split_glob_patterns(text));
                    }
                }
            }
            Some(Value::String(text)) => {
                patterns.extend(split_glob_patterns(text));
            }
            _ => {}
        }
        if !patterns.is_empty() {
            break;
        }
    }
    if patterns.is_empty() {
        patterns.push("**/*".to_string());
    }
    patterns
}

fn find_matching_brace(chars: &[char], open_idx: usize) -> Option<(usize, Vec<usize>)> {
    let mut depth = 0usize;
    let mut commas = Vec::new();
    for (idx, &ch) in chars.iter().enumerate().skip(open_idx) {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((idx, commas));
                }
            }
            ',' if depth == 1 => commas.push(idx),
            _ => {}
        }
    }
    None
}

fn append_glob_regex(chars: &[char], out: &mut String) {
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    while i + 1 < chars.len() && chars[i + 1] == '*' {
                        i += 1;
                    }
                    if i + 1 < chars.len() && chars[i + 1] == '/' {
                        out.push_str("(?:.*/)?");
                        i += 2;
                    } else {
                        out.push_str(".*");
                        i += 1;
                    }
                } else {
                    out.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                out.push_str("[^/]");
                i += 1;
            }
            '{' => {
                if let Some((close_idx, commas)) = find_matching_brace(chars, i) {
                    if !commas.is_empty() {
                        out.push_str("(?:");
                        let mut seg_start = i + 1;
                        for comma_idx in commas {
                            append_glob_regex(&chars[seg_start..comma_idx], out);
                            out.push('|');
                            seg_start = comma_idx + 1;
                        }
                        append_glob_regex(&chars[seg_start..close_idx], out);
                        out.push(')');
                        i = close_idx + 1;
                        continue;
                    }
                }
                out.push_str("\\{");
                i += 1;
            }
            ch if ".+^$}()|[]\\".contains(ch) => {
                out.push('\\');
                out.push(ch);
                i += 1;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
}

/// Compile a glob pattern supporting `*`, `**`, `?`, and `{a,b}` alternation
/// into an anchored `Regex` matched against forward-slash relative paths.
pub(crate) fn glob_to_regex(glob: &str) -> Result<Regex, regex::Error> {
    static GLOB_CACHE: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, Regex>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(cached) = GLOB_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(glob)
        .cloned()
    {
        return Ok(cached);
    }
    let normalized = glob.trim().replace('\\', "/");
    let stripped = normalized.strip_prefix("./").unwrap_or(&normalized);
    let chars: Vec<char> = stripped.chars().collect();
    let mut expr = String::with_capacity(chars.len() * 2 + 2);
    expr.push('^');
    append_glob_regex(&chars, &mut expr);
    expr.push('$');
    let built = Regex::new(&expr)?;
    let mut cache = GLOB_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(glob.to_string(), built.clone());
    Ok(built)
}

pub(crate) fn compile_globs(patterns: &[String]) -> Vec<Regex> {
    patterns
        .iter()
        .filter_map(|pat| glob_to_regex(pat).ok())
        .collect()
}

// ── Workspace Snapshot Scanning & Diffing ───────────────────────────────────

fn metadata_mtime_ms(meta: &std::fs::Metadata) -> i64 {
    match meta.modified() {
        Ok(ts) => match ts.duration_since(UNIX_EPOCH) {
            Ok(dur) => dur.as_millis() as i64,
            Err(err) => -(err.duration().as_millis() as i64),
        },
        Err(_) => 0,
    }
}

fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

/// Bounded directory snapshot with explicit truncation tracking so partial
/// scans on huge workspaces never misreport unvisited files as deleted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WorkspaceSnapshot {
    pub(crate) files: HashMap<PathBuf, (u64, i64)>,
    pub(crate) truncated: bool,
}

/// Bounded iterative BFS directory walk producing relative-path `(len, mtime_ms)`
/// entries for files matching any regex in `matchers`. Entries in each directory
/// are sorted by name so scans remain deterministic even when capped.
pub(crate) fn scan_workspace_snapshot(root: &Path, matchers: &[Regex]) -> WorkspaceSnapshot {
    scan_workspace_snapshot_with_budget(root, matchers, MAX_SCAN_DEPTH, MAX_SCAN_FILES)
}

pub(crate) fn scan_workspace_snapshot_with_budget(
    root: &Path,
    matchers: &[Regex],
    max_depth: usize,
    max_files: usize,
) -> WorkspaceSnapshot {
    let mut snapshot = WorkspaceSnapshot::default();
    if matchers.is_empty() || !root.is_dir() {
        return snapshot;
    }

    let mut visited_files = 0usize;
    let mut queue: VecDeque<(PathBuf, String, usize)> =
        VecDeque::from([(root.to_path_buf(), String::new(), 0)]);

    while let Some((dir, rel_prefix, depth)) = queue.pop_front() {
        if visited_files >= max_files {
            snapshot.truncated = true;
            break;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = read_dir.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // Never traverse symlinks so directory cycles cannot hang scans.
            if file_type.is_symlink() {
                continue;
            }
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if file_type.is_dir() {
                if is_ignored_dir(name) {
                    continue;
                }
                if depth >= max_depth {
                    snapshot.truncated = true;
                    continue;
                }
                let next_prefix = if rel_prefix.is_empty() {
                    name.to_string()
                } else {
                    format!("{rel_prefix}/{name}")
                };
                queue.push_back((entry.path(), next_prefix, depth + 1));
            } else if file_type.is_file() {
                if name == ".DS_Store" {
                    continue;
                }
                if visited_files >= max_files {
                    snapshot.truncated = true;
                    break;
                }
                visited_files += 1;
                let rel_path = if rel_prefix.is_empty() {
                    name.to_string()
                } else {
                    format!("{rel_prefix}/{name}")
                };
                if !matchers.iter().any(|re| re.is_match(&rel_path)) {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    snapshot.files.insert(
                        PathBuf::from(&rel_path),
                        (meta.len(), metadata_mtime_ms(&meta)),
                    );
                }
            }
        }
    }

    snapshot
}

fn path_to_slash_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Compute sorted relative paths that were created, modified, or deleted
/// between `prev` and `curr`. When either snapshot was truncated by the scan
/// budget, missing keys are NOT reported as deletions so large workspaces never
/// emit spurious delete storms.
pub(crate) fn diff_workspace_snapshots(
    prev: &WorkspaceSnapshot,
    curr: &WorkspaceSnapshot,
) -> Vec<String> {
    let mut changed = BTreeSet::new();
    for (path, sig) in &curr.files {
        if prev.files.get(path) != Some(sig) {
            changed.insert(path_to_slash_string(path));
        }
    }
    if !prev.truncated && !curr.truncated {
        for path in prev.files.keys() {
            if !curr.files.contains_key(path) {
                changed.insert(path_to_slash_string(path));
            }
        }
    }
    changed.into_iter().collect()
}

pub(crate) fn format_file_change_reason(files: &[String]) -> String {
    match files.len() {
        0 => "file-change".to_string(),
        1 => format!("file:{}", files[0]),
        2 | 3 => format!("file:{}", files.join(",")),
        n => format!("file:{},...(+{})", files[..3].join(","), n - 3),
    }
}

// ── Per-Trigger Deduplication & Debounce State ──────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TriggerKey {
    pub(crate) session_id: String,
    pub(crate) trigger_id: String,
}

#[derive(Default, Debug)]
pub(crate) struct ScheduleDeduper {
    last_minute: HashMap<TriggerKey, i64>,
}

impl ScheduleDeduper {
    /// Return `true` if `(session_id, trigger_id)` has not yet fired during
    /// `minute_bucket`, and mark it as fired for this minute.
    pub(crate) fn check_and_mark(
        &mut self,
        key: &TriggerKey,
        minute_bucket: i64,
        persisted_last_fired_ms: Option<i64>,
    ) -> bool {
        if self.last_minute.get(key) == Some(&minute_bucket) {
            return false;
        }
        if persisted_last_fired_ms.is_some_and(|ms| ms.div_euclid(60_000) == minute_bucket) {
            self.last_minute.insert(key.clone(), minute_bucket);
            return false;
        }
        self.last_minute.insert(key.clone(), minute_bucket);
        true
    }

    pub(crate) fn retain_active(&mut self, active: &HashSet<TriggerKey>) {
        self.last_minute.retain(|key, _| active.contains(key));
    }
}

#[derive(Debug)]
struct FileWatchEntry {
    root: PathBuf,
    patterns: Vec<String>,
    snapshot: WorkspaceSnapshot,
    pending_changes: BTreeSet<String>,
    last_change_ms: Option<i64>,
}

#[derive(Default, Debug)]
pub(crate) struct FileWatchTracker {
    entries: HashMap<TriggerKey, FileWatchEntry>,
}

impl FileWatchTracker {
    /// Record a freshly scanned snapshot for `key`.
    /// * First observation (or workspace/pattern change) establishes baseline
    ///   ONLY and never fires.
    /// * Subsequent observations accumulate diffs and return `Some(files)` once
    ///   no new changes arrive for at least `debounce_ms`.
    pub(crate) fn observe_workspace_snapshot(
        &mut self,
        key: TriggerKey,
        root: PathBuf,
        patterns: Vec<String>,
        snapshot: WorkspaceSnapshot,
        debounce_ms: i64,
        now: i64,
    ) -> Option<Vec<String>> {
        let needs_baseline = match self.entries.get(&key) {
            None => true,
            Some(entry) => entry.root != root || entry.patterns != patterns,
        };
        if needs_baseline {
            self.entries.insert(
                key,
                FileWatchEntry {
                    root,
                    patterns,
                    snapshot,
                    pending_changes: BTreeSet::new(),
                    last_change_ms: None,
                },
            );
            return None;
        }

        let entry = self.entries.get_mut(&key)?;
        let changes = diff_workspace_snapshots(&entry.snapshot, &snapshot);
        entry.snapshot = snapshot;
        if !changes.is_empty() {
            for rel in changes {
                entry.pending_changes.insert(rel);
            }
            entry.last_change_ms = Some(now);
        }

        if !entry.pending_changes.is_empty()
            && entry
                .last_change_ms
                .is_some_and(|last| now.saturating_sub(last) >= debounce_ms)
        {
            let fired: Vec<String> = std::mem::take(&mut entry.pending_changes)
                .into_iter()
                .collect();
            entry.last_change_ms = None;
            return Some(fired);
        }

        None
    }

    #[cfg(test)]
    pub(crate) fn observe_snapshot(
        &mut self,
        key: TriggerKey,
        root: PathBuf,
        patterns: Vec<String>,
        files: HashMap<PathBuf, (u64, i64)>,
        debounce_ms: i64,
        now: i64,
    ) -> Option<Vec<String>> {
        self.observe_workspace_snapshot(
            key,
            root,
            patterns,
            WorkspaceSnapshot {
                files,
                truncated: false,
            },
            debounce_ms,
            now,
        )
    }

    pub(crate) fn retain_active(&mut self, active: &HashSet<TriggerKey>) {
        self.entries.retain(|key, _| active.contains(key));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

// ── Session Workspace Resolution & Sweeps ───────────────────────────────────

struct ScheduleTarget {
    key: TriggerKey,
    cron_expr: String,
    timezone: Option<String>,
    persisted_last_fired_ms: Option<i64>,
}

struct FileChangeTarget {
    key: TriggerKey,
    root: PathBuf,
    patterns: Vec<String>,
    debounce_ms: i64,
}

// Polls run every few seconds. Skip unrelated rows without converting their
// task state, history or other large fields to serde_json.
fn enabled_triggers<'a>(row: &'a JsValue, kind: &'static str) -> impl Iterator<Item = &'a JsValue> {
    let triggers = match row.get("triggers") {
        Some(JsValue::Array(items)) => items.as_slice(),
        _ => &[],
    };
    triggers.iter().filter(move |trigger| {
        matches!(trigger.get("type"), Some(JsValue::String(name)) if name == kind)
            && js::truthy_opt(trigger.get("enabled"))
    })
}

fn resolve_session_workspace(session: &JsValue, directories: &RecordTable) -> Option<PathBuf> {
    let text = |row: &JsValue, key| match row.get(key) {
        Some(JsValue::String(s)) => Some(s.to_string_lossy()),
        _ => None,
    };
    let state = text(session, "workspaceState");
    if matches!(
        state.as_deref(),
        Some("hibernating" | "hibernated" | "thawing")
    ) {
        return None;
    }
    let directory = |row: &JsValue, key| {
        let path = text(row, key)?;
        let path = Path::new(path.trim());
        path.is_dir().then(|| path.to_owned())
    };
    if state.as_deref() != Some("planned") {
        if let Some(path) = directory(session, "worktreePath") {
            return Some(path);
        }
    }
    directory(session, "cwd").or_else(|| {
        let id = text(session, "dirId")?;
        let id = id.trim();
        if id.is_empty() {
            return None;
        }
        directory(directories.get(&JsString::from(id))?, "path")
    })
}

async fn run_schedule_sweep(app: &Arc<App>, deduper: &mut ScheduleDeduper) {
    let Ok(records) = app.session_records() else {
        return;
    };
    if records.no_session_triggers() {
        deduper.last_minute.clear();
        return;
    }
    let targets = match tokio::task::spawn_blocking(move || {
        records.read(|tables| {
            let mut out = Vec::new();
            for row in tables.sessions.automation_candidates() {
                for trigger in enabled_triggers(row, "schedule") {
                    let Some(JsValue::String(sid)) = row.get("id").filter(|id| js::truthy(id))
                    else {
                        continue;
                    };
                    let trigger = js::to_serde(trigger);
                    let Some(tid) = trigger
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let Some(cron_expr) = trigger
                        .get("cron")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let timezone = trigger
                        .get("timezone")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let persisted_last_fired_ms = trigger
                        .get("lastFiredAt")
                        .or_else(|| trigger.get("lastTriggeredAt"))
                        .and_then(Value::as_i64);
                    out.push(ScheduleTarget {
                        key: TriggerKey {
                            session_id: sid.to_string_lossy(),
                            trigger_id: tid.to_string(),
                        },
                        cron_expr: cron_expr.to_string(),
                        timezone,
                        persisted_last_fired_ms,
                    });
                }
            }
            out
        })
    })
    .await
    {
        Ok(Ok(list)) => list,
        _ => return,
    };

    let active_keys: HashSet<TriggerKey> = targets.iter().map(|t| t.key.clone()).collect();
    deduper.retain_active(&active_keys);
    if targets.is_empty() {
        return;
    }

    let utc_now = Utc::now();
    let local_now = Local::now();
    let minute_bucket = utc_now.timestamp().div_euclid(60);

    for target in targets {
        let Some(cron) = CronExpr::parse(&target.cron_expr) else {
            continue;
        };
        let due = if let Some(tz_name) = target.timezone.as_deref() {
            match tz_name.parse::<Tz>() {
                Ok(tz) => cron.matches_minute_due(&utc_now.with_timezone(&tz)),
                Err(_) => cron.matches_minute_due(&local_now),
            }
        } else {
            cron.matches_minute_due(&local_now)
        };
        if !due {
            continue;
        }
        if !deduper.check_and_mark(&target.key, minute_bucket, target.persisted_last_fired_ms) {
            continue;
        }
        let app_clone = Arc::clone(app);
        let sid = target.key.session_id;
        let tid = target.key.trigger_id;
        tokio::spawn(async move {
            event_engine::fire_background_session_trigger(&app_clone, &sid, &tid, "schedule", None)
                .await;
        });
    }
}

async fn run_file_change_sweep(app: &Arc<App>, file_watches: &mut FileWatchTracker) {
    let Ok(records) = app.session_records() else {
        return;
    };
    if records.no_session_triggers() {
        file_watches.entries.clear();
        return;
    }
    let scanned = match tokio::task::spawn_blocking(move || {
        let targets = {
            let tables = records.snapshot()?;
            let mut out = Vec::new();
            for row in tables.sessions.automation_candidates() {
                let mut triggers = enabled_triggers(row, "file-change").peekable();
                if triggers.peek().is_none() {
                    continue;
                }
                let Some(JsValue::String(sid)) = row.get("id").filter(|id| js::truthy(id)) else {
                    continue;
                };
                let Some(root) = resolve_session_workspace(row, &tables.directories) else {
                    continue;
                };
                for trigger in triggers {
                    let trigger = js::to_serde(trigger);
                    let Some(tid) = trigger
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let patterns = extract_glob_patterns(&trigger);
                    let debounce_ms = trigger
                        .get("debounceMs")
                        .and_then(Value::as_i64)
                        .unwrap_or(DEFAULT_DEBOUNCE_MS)
                        .clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS);
                    out.push(FileChangeTarget {
                        key: TriggerKey {
                            session_id: sid.to_string_lossy(),
                            trigger_id: tid.to_string(),
                        },
                        root: root.clone(),
                        patterns,
                        debounce_ms,
                    });
                }
            }
            out
        };

        if targets.is_empty() {
            return Ok::<_, String>(Vec::new());
        }

        let mut results = Vec::with_capacity(targets.len());
        for target in targets {
            let matchers = compile_globs(&target.patterns);
            let snapshot = scan_workspace_snapshot(&target.root, &matchers);
            results.push((target, snapshot));
        }
        Ok(results)
    })
    .await
    {
        Ok(Ok(list)) => list,
        _ => return,
    };

    let active_keys: HashSet<TriggerKey> = scanned.iter().map(|(t, _)| t.key.clone()).collect();
    file_watches.retain_active(&active_keys);
    if scanned.is_empty() {
        return;
    }

    let now = now_ms();
    for (target, snapshot) in scanned {
        let Some(changed_files) = file_watches.observe_workspace_snapshot(
            target.key.clone(),
            target.root,
            target.patterns,
            snapshot,
            target.debounce_ms,
            now,
        ) else {
            continue;
        };
        let reason = format_file_change_reason(&changed_files);
        let app_clone = Arc::clone(app);
        let sid = target.key.session_id;
        let tid = target.key.trigger_id;
        tokio::spawn(async move {
            event_engine::fire_background_session_trigger(
                &app_clone,
                &sid,
                &tid,
                &reason,
                Some(&changed_files),
            )
            .await;
        });
    }
}

/// Long-running background loop that drives `schedule` and `file-change`
/// per-session triggers. Cleanly cancelled when its task is aborted on shutdown.
pub async fn run_trigger_loop(app: Arc<App>) {
    // Skip any missed historical minutes on boot: start schedule ticks after
    // one full interval and only ever evaluate the current wall-clock minute.
    let mut schedule_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + SCHEDULE_POLL_INTERVAL,
        SCHEDULE_POLL_INTERVAL,
    );
    schedule_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // First file-change tick runs immediately to establish non-firing baselines.
    let mut file_tick = tokio::time::interval(FILE_POLL_INTERVAL);
    file_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut schedule_deduper = ScheduleDeduper::default();
    let mut file_watches = FileWatchTracker::default();

    loop {
        if let Ok(records) = app.session_records() {
            let changed = records.changed();
            if records.no_session_triggers() {
                schedule_deduper.last_minute.clear();
                file_watches.entries.clear();
                changed.await;
                continue;
            }
        }
        tokio::select! {
            _ = schedule_tick.tick() => {
                run_schedule_sweep(&app, &mut schedule_deduper).await;
            }
            _ = file_tick.tick() => {
                run_file_change_sweep(&app, &mut file_watches).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let unique = format!(
                "multicc-trigger-test-{}-{}-{}",
                label,
                std::process::id(),
                now_ms()
            );
            let path = std::env::temp_dir().join(unique);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn polls_ignore_unrelated_sessions_and_respect_workspace_state() {
        let dir = TempDirGuard::new("trigger-targets");
        let mut dirs = RecordTable::default();
        dirs.insert(js::from_serde(&json!({"id":"d","path":dir.path()})))
            .unwrap();
        let session = js::from_serde(&json!({
            "id":"s", "dirId":" d ", "workspaceState":"planned",
            "worktreePath":dir.path().parent().unwrap(),
            "triggers":[null,{"type":"schedule","enabled":false},
                {"type":"file-change","enabled":1},{"type":"schedule","enabled":true}]
        }));
        assert_eq!(enabled_triggers(&session, "schedule").count(), 1);
        assert_eq!(enabled_triggers(&session, "file-change").count(), 1);
        assert_eq!(enabled_triggers(&JsValue::Null, "schedule").count(), 0);
        assert_eq!(
            resolve_session_workspace(&session, &dirs).as_deref(),
            Some(dir.path())
        );
        let sleeping = js::from_serde(&json!({"workspaceState":"hibernated","cwd":dir.path()}));
        assert!(resolve_session_workspace(&sleeping, &dirs).is_none());
    }

    #[test]
    fn cron_five_and_six_field_matching_covers_wildcards_steps_ranges_lists_and_sunday() {
        // Standard 5-field with range, step, list
        let expr = CronExpr::parse("*/15 9-17 * 1,6,12 1-5").expect("valid 5-field");
        // Monday 2026-06-01 09:30:00 (DOW=1)
        assert!(expr.matches_parts(0, 30, 9, 1, 6, 1));
        assert!(expr.matches_parts(59, 45, 17, 15, 12, 5));
        assert!(!expr.matches_parts(0, 31, 9, 1, 6, 1)); // wrong minute
        assert!(!expr.matches_parts(0, 30, 18, 1, 6, 1)); // wrong hour
        assert!(!expr.matches_parts(0, 30, 9, 1, 2, 1)); // wrong month
        assert!(!expr.matches_parts(0, 30, 9, 1, 6, 0)); // Sunday excluded

        // Sunday as 0 and 7
        let sun0 = CronExpr::parse("0 10 * * 0").expect("dow 0");
        let sun7 = CronExpr::parse("0 10 * * 7").expect("dow 7");
        let fri_to_sun = CronExpr::parse("0 10 * * 5-7").expect("dow 5-7");
        assert_eq!(sun0, sun7);
        assert!(sun7.matches_parts(0, 0, 10, 5, 4, 0));
        assert!(sun7.matches_parts(0, 0, 10, 5, 4, 7));
        assert!(!sun7.matches_parts(0, 0, 10, 5, 4, 1));
        assert!(fri_to_sun.matches_parts(0, 0, 10, 5, 4, 5));
        assert!(fri_to_sun.matches_parts(0, 0, 10, 5, 4, 6));
        assert!(fri_to_sun.matches_parts(0, 0, 10, 5, 4, 0));
        assert!(!fri_to_sun.matches_parts(0, 0, 10, 5, 4, 4));

        // 6-field with seconds
        let six = CronExpr::parse("30 5/10 8 * * *").expect("valid 6-field");
        assert!(six.matches_parts(30, 5, 8, 1, 1, 0));
        assert!(six.matches_parts(30, 15, 8, 1, 1, 0));
        assert!(!six.matches_parts(0, 5, 8, 1, 1, 0));
        assert!(!six.matches_parts(30, 6, 8, 1, 1, 0));

        // 6-field matches_minute_due with 15s polling window
        let dt_early = Utc.with_ymd_and_hms(2026, 6, 1, 8, 5, 10).unwrap();
        let dt_due = Utc.with_ymd_and_hms(2026, 6, 1, 8, 5, 35).unwrap();
        assert!(!six.matches_minute_due(&dt_early));
        assert!(six.matches_minute_due(&dt_due));

        // Late second (59s) must NOT fire early at 45s; fires in the final >=55s window
        let late = CronExpr::parse("59 0 9 * * *").expect("valid late 6-field");
        let dt_30 = Utc.with_ymd_and_hms(2026, 6, 1, 9, 0, 30).unwrap();
        let dt_45 = Utc.with_ymd_and_hms(2026, 6, 1, 9, 0, 45).unwrap();
        let dt_55 = Utc.with_ymd_and_hms(2026, 6, 1, 9, 0, 55).unwrap();
        assert!(!late.matches_minute_due(&dt_30));
        assert!(!late.matches_minute_due(&dt_45));
        assert!(late.matches_minute_due(&dt_55));

        // Timezone evaluation via chrono_tz
        let tz: Tz = "Asia/Shanghai".parse().unwrap();
        let shanghai_9am = tz.with_ymd_and_hms(2026, 6, 1, 9, 0, 0).unwrap();
        let nine_am = CronExpr::parse("0 9 * * *").unwrap();
        assert!(nine_am.matches_datetime(&shanghai_9am));
        assert!(!nine_am.matches_datetime(&shanghai_9am.with_timezone(&Utc)));

        // DOM + DOW union semantics when both are restricted
        let union = CronExpr::parse("0 9 15 * 1").unwrap();
        assert!(union.matches_parts(0, 0, 9, 15, 6, 3)); // DOM matches
        assert!(union.matches_parts(0, 0, 9, 16, 6, 1)); // DOW matches
        assert!(!union.matches_parts(0, 0, 9, 16, 6, 3)); // neither matches

        // Invalid expressions rejected
        for invalid in [
            "",
            "* * * *",
            "* * * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "1,,2 * * * *",
            "1/2/3 * * * *",
            "1-2-3 * * * *",
            "10-5 * * * *",
            "nope * * * *",
        ] {
            assert!(
                CronExpr::parse(invalid).is_none(),
                "expected invalid cron: {invalid}"
            );
        }
    }

    #[test]
    fn glob_to_regex_matches_stars_double_stars_question_and_braces() {
        let rs = glob_to_regex("*.rs").unwrap();
        assert!(rs.is_match("main.rs"));
        assert!(!rs.is_match("src/main.rs"));
        assert!(!rs.is_match("main.rs.bak"));

        let js_deep = glob_to_regex("src/**/*.js").unwrap();
        assert!(js_deep.is_match("src/index.js"));
        assert!(js_deep.is_match("src/a/index.js"));
        assert!(js_deep.is_match("src/a/b/c.js"));
        assert!(!js_deep.is_match("src_other/index.js"));
        assert!(!js_deep.is_match("lib/index.js"));

        let qmark = glob_to_regex("a/b?.txt").unwrap();
        assert!(qmark.is_match("a/b1.txt"));
        assert!(qmark.is_match("a/bx.txt"));
        assert!(!qmark.is_match("a/b.txt"));
        assert!(!qmark.is_match("a/b12.txt"));
        assert!(!qmark.is_match("a/b/.txt"));

        let braces = glob_to_regex("src/**/*.{ts,tsx}").unwrap();
        assert!(braces.is_match("src/app.ts"));
        assert!(braces.is_match("src/components/Card.tsx"));
        assert!(!braces.is_match("src/components/Card.jsx"));

        // Comma splitting preserves braces
        let split = split_glob_patterns("*.rs, src/**/*.{ts,tsx}, ./Cargo.toml");
        assert_eq!(split, vec!["*.rs", "src/**/*.{ts,tsx}", "./Cargo.toml"]);

        // Default pattern fallback when omitted
        assert_eq!(
            extract_glob_patterns(&json!({"type": "file-change"})),
            vec!["**/*"]
        );
        assert_eq!(
            extract_glob_patterns(&json!({"type": "file-change", "glob": "*.rs,*.toml"})),
            vec!["*.rs", "*.toml"]
        );
    }

    #[test]
    fn snapshot_scan_and_diff_detects_create_modify_delete_and_ignores_build_dirs() {
        let dir = TempDirGuard::new("snapshot");
        let root = dir.path();

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();

        std::fs::write(root.join("src/lib.rs"), "fn a() {}").unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
        std::fs::write(root.join("target/debug/app.rs"), "ignored").unwrap();
        std::fs::write(root.join("node_modules/pkg/index.rs"), "ignored").unwrap();

        let matchers = compile_globs(&["**/*.rs".to_string()]);
        let snap1 = scan_workspace_snapshot(root, &matchers);

        assert!(!snap1.truncated);
        assert_eq!(snap1.files.len(), 1);
        assert!(snap1.files.contains_key(Path::new("src/lib.rs")));

        // Modify existing, create new, and write into ignored dirs
        std::fs::write(root.join("src/lib.rs"), "fn a() { println!(\"changed\"); }").unwrap();
        std::fs::write(root.join("src/new.rs"), "pub struct S;").unwrap();
        std::fs::write(root.join(".git/index.rs"), "still ignored").unwrap();
        std::fs::write(root.join("target/debug/other.rs"), "still ignored").unwrap();

        let snap2 = scan_workspace_snapshot(root, &matchers);
        let diff12 = diff_workspace_snapshots(&snap1, &snap2);
        assert_eq!(diff12, vec!["src/lib.rs", "src/new.rs"]);

        // Delete a file
        std::fs::remove_file(root.join("src/lib.rs")).unwrap();
        let snap3 = scan_workspace_snapshot(root, &matchers);
        let diff23 = diff_workspace_snapshots(&snap2, &snap3);
        assert_eq!(diff23, vec!["src/lib.rs"]);
    }

    #[test]
    fn snapshot_scan_captures_deep_trees_and_truncation_suppresses_false_deletes() {
        let dir = TempDirGuard::new("deep-and-trunc");
        let root = dir.path();

        // 10-level deep file is captured under MAX_SCAN_DEPTH = 20
        let deep = root.join("d1/d2/d3/d4/d5/d6/d7/d8/d9/d10");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(root.join("root.rs"), "fn root() {}").unwrap();
        std::fs::write(deep.join("leaf.rs"), "fn leaf() {}").unwrap();

        let matchers = compile_globs(&["**/*.rs".to_string()]);
        let full = scan_workspace_snapshot(root, &matchers);
        assert!(!full.truncated);
        assert!(full.files.contains_key(Path::new("root.rs")));
        assert!(full
            .files
            .contains_key(Path::new("d1/d2/d3/d4/d5/d6/d7/d8/d9/d10/leaf.rs")));

        // Budget-capped scan marks truncated=true and never misreports unvisited files as deleted
        std::fs::write(root.join("a.rs"), "a").unwrap();
        std::fs::write(root.join("b.rs"), "b").unwrap();
        std::fs::write(root.join("c.rs"), "c").unwrap();
        let capped = scan_workspace_snapshot_with_budget(root, &matchers, MAX_SCAN_DEPTH, 2);
        assert!(capped.truncated);
        assert_eq!(capped.files.len(), 2);

        // Diffing full -> capped must NOT claim unvisited files were deleted
        let diff = diff_workspace_snapshots(&full, &capped);
        assert!(
            !diff
                .iter()
                .any(|p| p == "d1/d2/d3/d4/d5/d6/d7/d8/d9/d10/leaf.rs"),
            "truncated scan must not report unvisited deep file as deleted: {diff:?}"
        );
    }

    #[test]
    fn file_watch_tracker_establishes_baseline_debounces_and_cleans_up() {
        let mut tracker = FileWatchTracker::default();
        let key = TriggerKey {
            session_id: "s1".to_string(),
            trigger_id: "t1".to_string(),
        };
        let root = PathBuf::from("/tmp/ws");
        let patterns = vec!["**/*.rs".to_string()];

        let mut base = HashMap::new();
        base.insert(PathBuf::from("src/a.rs"), (10, 1_000));

        // First scan establishes baseline only — never fires
        assert_eq!(
            tracker.observe_snapshot(
                key.clone(),
                root.clone(),
                patterns.clone(),
                base.clone(),
                3_000,
                10_000
            ),
            None
        );

        // First change at t=11_000 — enters debounce
        let mut s1 = base.clone();
        s1.insert(PathBuf::from("src/a.rs"), (25, 11_000));
        assert_eq!(
            tracker.observe_snapshot(
                key.clone(),
                root.clone(),
                patterns.clone(),
                s1.clone(),
                3_000,
                11_000
            ),
            None
        );

        // Second change at t=13_000 — resets debounce timer and accumulates both files
        let mut s2 = s1.clone();
        s2.insert(PathBuf::from("src/b.rs"), (5, 13_000));
        assert_eq!(
            tracker.observe_snapshot(
                key.clone(),
                root.clone(),
                patterns.clone(),
                s2.clone(),
                3_000,
                13_000
            ),
            None
        );

        // Quiet scan at t=15_000 (2s < 3s debounce) — still waiting
        assert_eq!(
            tracker.observe_snapshot(
                key.clone(),
                root.clone(),
                patterns.clone(),
                s2.clone(),
                3_000,
                15_000
            ),
            None
        );

        // Quiet scan at t=16_000 (3s >= 3s debounce) — fires with both accumulated files
        assert_eq!(
            tracker.observe_snapshot(
                key.clone(),
                root.clone(),
                patterns.clone(),
                s2.clone(),
                3_000,
                16_000
            ),
            Some(vec!["src/a.rs".to_string(), "src/b.rs".to_string()])
        );

        // Subsequent quiet scan — does not fire again
        assert_eq!(
            tracker.observe_snapshot(
                key.clone(),
                root.clone(),
                patterns.clone(),
                s2,
                3_000,
                20_000
            ),
            None
        );

        // Cleanup removes inactive triggers
        assert_eq!(tracker.len(), 1);
        tracker.retain_active(&HashSet::new());
        assert_eq!(tracker.len(), 0);
    }

    #[test]
    fn schedule_deduper_fires_at_most_once_per_minute_and_respects_persisted_stamp() {
        let mut deduper = ScheduleDeduper::default();
        let key = TriggerKey {
            session_id: "s1".to_string(),
            trigger_id: "sched1".to_string(),
        };

        let minute = 29_500_000i64;
        // First check in this minute fires
        assert!(deduper.check_and_mark(&key, minute, None));
        // Second check in same minute is deduped
        assert!(!deduper.check_and_mark(&key, minute, None));
        // Next minute fires again
        assert!(deduper.check_and_mark(&key, minute + 1, None));

        // Persisted lastFiredAt inside the same minute prevents post-restart double-fire
        let key2 = TriggerKey {
            session_id: "s1".to_string(),
            trigger_id: "sched2".to_string(),
        };
        let persisted_in_same_minute = minute * 60_000 + 12_345;
        assert!(!deduper.check_and_mark(&key2, minute, Some(persisted_in_same_minute)));
        assert!(deduper.check_and_mark(&key2, minute + 1, Some(persisted_in_same_minute)));
    }

    #[test]
    fn file_change_reason_and_prompt_formatting_include_changed_files() {
        let single = vec!["src/main.rs".to_string()];
        assert_eq!(format_file_change_reason(&single), "file:src/main.rs");

        let many = vec![
            "a.rs".to_string(),
            "b.rs".to_string(),
            "c.rs".to_string(),
            "d.rs".to_string(),
        ];
        assert_eq!(
            format_file_change_reason(&many),
            "file:a.rs,b.rs,c.rs,...(+1)"
        );

        let templated = json!({"prompt": "Review {{file}} among {{files}}"});
        assert_eq!(
            event_engine::render_trigger_prompt(&templated, Some(&many)),
            "Review a.rs among a.rs, b.rs, c.rs, d.rs"
        );

        let plain = json!({"prompt": "检查改动"});
        assert_eq!(
            event_engine::render_trigger_prompt(&plain, Some(&single)),
            "检查改动\n\n[文件变更] src/main.rs"
        );
    }
}
