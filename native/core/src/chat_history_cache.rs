//! Pure-Rust bounded LRU cache and off-V8 cold-query primitives for chat history.
//!
//! Keeping cached transcripts and cold read-only scans (`latestAssistantAt`,
//! `latestAssistantConclusion`, `containsDelivery`, `paginate`, `read`) inside
//! `multicc_core` avoids retaining hundreds of megabytes of cold JS object
//! graphs on the V8 heap and lets both `multicc-addon` and `multicc-gateway`
//! share a single bounded cache policy.

use std::collections::HashMap;
use std::fs;
use std::hash::Hash;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crate::chat_history_file::{read_transcript, visit_jsonl_tail_reverse_projected};
use crate::events::conclusion_of_content;
use crate::js::coerce::{js_to_number, truthy_opt};
use crate::js::{is_js_whitespace_char, JsString, JsValue};

pub const DEFAULT_CORE_CACHE_MAX_ENTRIES: usize = 64;
pub const DEFAULT_CORE_CACHE_MAX_BYTES: u64 = 96 * 1024 * 1024;
pub const DEFAULT_V8_L1_MAX_ENTRIES: usize = 16;
pub const DEFAULT_V8_L1_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_WRITTEN_MAX_ENTRIES: usize = 8;
pub const DEFAULT_WRITTEN_MAX_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
struct BudgetEntry<V> {
    value: V,
    bytes: u64,
    last_used: u64,
}

/// Generic bounded LRU cache governed simultaneously by entry count and total
/// byte budget, with optional eviction pinning.
#[derive(Debug)]
pub struct LruBudget<K, V> {
    entries: HashMap<K, BudgetEntry<V>>,
    total_bytes: u64,
    tick: u64,
    max_entries: usize,
    max_bytes: u64,
}

impl<K, V> LruBudget<K, V>
where
    K: Eq + Hash + Clone,
{
    pub fn new(max_entries: usize, max_bytes: u64) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            tick: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.contains_key(key)
    }

    pub fn get_peek<Q>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.get(key).map(|entry| &entry.value)
    }

    pub fn get_touch<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get_touch_mut(key).map(|value| &*value)
    }

    fn get_touch_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let next = self.next_tick();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = next;
        Some(&mut entry.value)
    }

    pub fn insert(&mut self, key: K, value: V, bytes: u64) -> Option<V> {
        let bytes = bytes.max(1);
        let last_used = self.next_tick();
        let prev = self.entries.insert(
            key,
            BudgetEntry {
                value,
                bytes,
                last_used,
            },
        );
        let prev_bytes = prev.as_ref().map(|entry| entry.bytes).unwrap_or(0);
        self.total_bytes = self
            .total_bytes
            .saturating_sub(prev_bytes)
            .saturating_add(bytes);
        prev.map(|entry| entry.value)
    }

    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let old = self.entries.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        Some(old.value)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    pub fn is_over_budget(&self) -> bool {
        self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes
    }

    /// Returns eviction candidates sorted from least-recently-used to
    /// most-recently-used, excluding `keep_key`. Callers that must invoke
    /// re-entrant host callbacks (such as V8 pin checks) can collect this list,
    /// release their borrow on the cache, and then remove chosen victims.
    pub fn candidates_lru_order(&self, keep_key: &K) -> Vec<K> {
        let mut candidates: Vec<(u64, K)> = self
            .entries
            .iter()
            .filter(|(k, _)| *k != keep_key)
            .map(|(k, entry)| (entry.last_used, k.clone()))
            .collect();
        candidates.sort_by_key(|(used, _)| *used);
        candidates.into_iter().map(|(_, k)| k).collect()
    }

    /// Evicts least-recently-used unpinned entries (excluding `keep_key`) until
    /// both entry-count and byte budgets are satisfied or no unpinned candidate
    /// remains. Returns the evicted keys in eviction order.
    pub fn evict_unpinned<F, E>(&mut self, keep_key: &K, mut is_pinned: F) -> Result<Vec<K>, E>
    where
        F: FnMut(&K) -> Result<bool, E>,
    {
        let mut evicted = Vec::new();
        while self.entries.len() > self.max_entries || self.total_bytes > self.max_bytes {
            let mut candidates: Vec<(u64, K)> = self
                .entries
                .iter()
                .filter(|(k, _)| *k != keep_key)
                .map(|(k, entry)| (entry.last_used, k.clone()))
                .collect();
            candidates.sort_by_key(|(used, _)| *used);

            let mut victim = None;
            for (_, candidate) in candidates {
                if !is_pinned(&candidate)? {
                    victim = Some(candidate);
                    break;
                }
            }
            let Some(victim) = victim else {
                break;
            };
            if self.remove(&victim).is_some() {
                evicted.push(victim);
            }
        }
        Ok(evicted)
    }

    pub fn evict_excluding(&mut self, keep_key: &K) -> Vec<K> {
        let Ok(evicted) =
            self.evict_unpinned::<_, std::convert::Infallible>(keep_key, |_| Ok(false));
        evicted
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    identity: (u64, u64),
}

impl FileStamp {
    #[inline]
    pub fn file_id(&self) -> (u64, u64) {
        (self.identity.0, self.identity.1)
    }
}

pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    let meta = fs::metadata(path)?;
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        identity: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        },
        #[cfg(not(unix))]
        identity: windows_file_identity(path)?,
    })
}

/// Windows `Metadata` has no inode, and the creation time is unreliable as an
/// identity: file-system tunneling copies the replaced file's creation time onto
/// a renamed-in replacement, so a same-length rename-replace inside one ~15.6ms
/// timestamp tick produced an identical stamp and `scan_reply` missed the change.
/// Every NTFS/ReFS file instead carries a stable volume-relative reference number
/// that differs whenever a distinct file occupies the path. Reading it needs only
/// an open handle plus `GetFileInformationByHandle` (stat-level, no content read),
/// so the cheap "unchanged" gate stays intact while a rename-replace is always
/// detected — the analogue of the unix `(dev, ino)`.
#[cfg(not(unix))]
fn windows_file_identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;

    // BY_HANDLE_FILE_INFORMATION: attributes plus three FILETIMEs fill the first
    // seven DWORDs, then the volume serial, then size high/low and the link
    // count, then the 64-bit file index split across the final two DWORDs.
    #[repr(C)]
    struct FileInformation {
        before_serial: [u32; 7],
        volume_serial_number: u32,
        before_index: [u32; 3],
        file_index_high: u32,
        file_index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetFileInformationByHandle"]
        fn get_file_information_by_handle(
            file: *mut std::ffi::c_void,
            information: *mut std::ffi::c_void,
        ) -> i32;
    }

    let file = fs::File::open(path)?;
    let mut information = std::mem::MaybeUninit::<FileInformation>::uninit();
    // SAFETY: the handle stays open and the API writes the full output structure
    // on success; a failed call is never read.
    let success = unsafe {
        get_file_information_by_handle(file.as_raw_handle(), information.as_mut_ptr().cast())
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call initialized the complete output structure.
    let information = unsafe { information.assume_init() };
    let index = ((information.file_index_high as u64) << 32) | (information.file_index_low as u64);
    Ok((information.volume_serial_number as u64, index))
}

#[derive(Clone, Debug)]
pub struct CachedTranscript {
    last_read: Instant,
    stamp: FileStamp,
    pub messages: Arc<[JsValue]>,
    pub clean_disk: bool,
    pub bytes: u64,
}

// File size misses inflated tool blobs, UTF-16 buffers and spare collection
// capacity. Count the allocations owned by each row, excluding the inline
// JsValue itself (already counted by the parent array or object).
fn heap_bytes(value: &JsValue) -> usize {
    use std::mem::size_of;
    match value {
        JsValue::String(text) => text.allocation_bytes(),
        JsValue::Bytes(bytes) => bytes.capacity(),
        JsValue::Array(items) => {
            items.capacity() * size_of::<JsValue>() + items.iter().map(heap_bytes).sum::<usize>()
        }
        JsValue::Object(entries) => {
            entries.capacity() * size_of::<(JsString, JsValue)>()
                + entries
                    .iter()
                    .map(|(key, item)| key.allocation_bytes() + heap_bytes(item))
                    .sum::<usize>()
        }
        _ => 0,
    }
}

enum TranscriptRead {
    Shared(CachedTranscript),
    Oversized(FileStamp, Vec<JsValue>, u64),
}

impl CachedTranscript {
    fn new(stamp: FileStamp, messages: Vec<JsValue>, bytes: u64) -> Self {
        Self {
            stamp,
            last_read: Instant::now(),
            clean_disk: is_clean_disk_transcript(&messages),
            messages: Arc::from(messages),
            bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaginatedMessages {
    pub messages: Vec<JsValue>,
    pub has_more: bool,
    pub before: Option<JsValue>,
}

/// Pure-Rust off-V8 bounded LRU cache of parsed transcript files.
#[derive(Debug)]
pub struct TranscriptCache {
    budget: LruBudget<PathBuf, CachedTranscript>,
}

impl Default for TranscriptCache {
    fn default() -> Self {
        Self::new(DEFAULT_CORE_CACHE_MAX_ENTRIES, DEFAULT_CORE_CACHE_MAX_BYTES)
    }
}

impl TranscriptCache {
    pub fn new(max_entries: usize, max_bytes: u64) -> Self {
        Self {
            budget: LruBudget::new(max_entries, max_bytes),
        }
    }

    pub fn len(&self) -> usize {
        self.budget.len()
    }

    pub fn is_empty(&self) -> bool {
        self.budget.is_empty()
    }

    pub fn total_bytes(&self) -> u64 {
        self.budget.total_bytes()
    }

    pub fn invalidate(&mut self, path: &Path) {
        self.budget.remove(path);
    }

    pub fn clear(&mut self) {
        self.budget.clear();
    }

    /// Drop the cache's references only. Existing snapshots remain usable.
    pub fn expire_idle(&mut self, age: Duration) {
        let now = Instant::now();
        let budget = &mut self.budget;
        budget.entries.retain(|_, entry| {
            if now.duration_since(entry.value.last_read) < age {
                return true;
            }
            budget.total_bytes = budget.total_bytes.saturating_sub(entry.bytes);
            false
        });
    }

    fn load(&mut self, path: &Path) -> io::Result<TranscriptRead> {
        let stamp = file_stamp(path).inspect_err(|_| self.invalidate(path))?;
        if let Some(hit) = self.budget.get_touch_mut(path) {
            if hit.stamp == stamp {
                hit.last_read = Instant::now();
                return Ok(TranscriptRead::Shared(hit.clone()));
            }
            self.invalidate(path);
        }
        let messages = read_transcript(path)?;
        let heap = std::mem::size_of_val(messages.as_slice())
            + messages.iter().map(heap_bytes).sum::<usize>();
        let bytes = stamp.len.max(heap as u64).max(1);
        if bytes > self.budget.max_bytes() {
            return Ok(TranscriptRead::Oversized(stamp, messages, bytes));
        }
        let entry = CachedTranscript::new(stamp, messages, bytes);
        let key = path.to_path_buf();
        self.budget.insert(key.clone(), entry.clone(), bytes);
        self.budget.evict_excluding(&key);
        Ok(TranscriptRead::Shared(entry))
    }

    pub fn get_or_load(&mut self, path: &Path) -> io::Result<CachedTranscript> {
        match self.load(path)? {
            TranscriptRead::Shared(entry) => Ok(entry),
            TranscriptRead::Oversized(stamp, rows, bytes) => {
                Ok(CachedTranscript::new(stamp, rows, bytes))
            }
        }
    }

    /// The caller will edit the messages. An uncached, oversized transcript
    /// can move directly to the caller without a second full allocation.
    pub fn read_owned(&mut self, path: &Path) -> io::Result<Vec<JsValue>> {
        match self.load(path)? {
            TranscriptRead::Shared(entry) => Ok(entry.messages.to_vec()),
            TranscriptRead::Oversized(_, rows, _) => Ok(rows),
        }
    }

    /// Returns cached messages only when the transcript on disk is already in
    /// canonical normalized form (`clean_disk == true`), so host normalization
    /// and `missing_ids` / `isMessageProtected` hooks are guaranteed no-ops.
    pub fn get_or_load_clean(&mut self, path: &Path) -> io::Result<Option<Arc<[JsValue]>>> {
        let entry = self.get_or_load(path)?;
        if entry.clean_disk {
            Ok(Some(entry.messages))
        } else {
            Ok(None)
        }
    }
}

fn is_role(row: &JsValue, expected: &str) -> bool {
    matches!(row.get("role"), Some(JsValue::String(role)) if role == expected)
}

fn is_interim(row: &JsValue) -> bool {
    truthy_opt(row.get("_interim"))
}

fn is_blank_js_str(value: &JsString) -> bool {
    value.to_string_lossy().chars().all(is_js_whitespace_char)
}

fn has_dirty_thinking_content(row: &JsValue) -> bool {
    let Some(JsValue::Array(items)) = row.get("content") else {
        return false;
    };
    for block in items {
        let JsValue::Object(_) = block else {
            continue;
        };
        let is_thinking = matches!(
            block.get("type"),
            Some(JsValue::String(kind)) if kind == "thinking"
        );
        if !is_thinking {
            continue;
        }
        match block.get("thinking") {
            Some(JsValue::String(text)) => {
                if is_blank_js_str(text) {
                    return true;
                }
            }
            _ => return true,
        }
    }
    false
}

fn has_thinking_tool_copy(row: &JsValue) -> bool {
    let Some(JsValue::Array(tools)) = row.get("tools") else {
        return false;
    };
    for tool in tools {
        let JsValue::Object(_) = tool else {
            continue;
        };
        let is_thinking = matches!(
            tool.get("name"),
            Some(JsValue::String(name)) if name == "Thinking"
        );
        if !is_thinking {
            continue;
        }
        let Some(JsValue::String(result)) = tool.get("result") else {
            continue;
        };
        let Some(input) = tool.get("input") else {
            continue;
        };
        if matches!(input.get("text"), Some(JsValue::String(text)) if text == result) {
            return true;
        }
    }
    false
}

fn is_nudge_message(row: &JsValue) -> bool {
    if !is_role(row, "user") {
        return false;
    }
    let Some(JsValue::String(content)) = row.get("content") else {
        return false;
    };
    let text = content.to_string_lossy();
    let trimmed = text.trim_start_matches(is_js_whitespace_char);
    trimmed.starts_with("🔇")
}

/// Periodic classification only needs the latest qualifying plain-text
/// reply. Validate the entire file but never inflate tool blobs or retain it.
pub fn latest_string_assistant(path: &Path, min_units: usize) -> io::Result<String> {
    let mut last = String::new();
    crate::chat_history_file::visit_transcript_fields(path, Some(&["role", "content"]), |row| {
        if is_role(&row, "assistant") {
            if let Some(JsValue::String(text)) = row.get("content") {
                if text.len() >= min_units {
                    last = text.to_string_lossy();
                }
            }
        }
    })?;
    Ok(last)
}

fn assistant_text_len(row: &JsValue) -> Option<usize> {
    match row.get("content") {
        Some(JsValue::String(text)) => Some(text.to_string_lossy().trim().len()),
        _ => None,
    }
}

/// Checks whether a transcript loaded directly from disk requires ZERO host
/// normalization changes:
/// - Every row is an object.
/// - Every row with truthy `role` already has a truthy `id` (so `missing_ids` is false).
/// - No `_interim` assistant rows exist.
/// - No blank `thinking` content blocks or duplicated `Thinking` tool results exist.
/// - No pair of consecutive assistant messages (skipping `🔇` nudges) could trigger
///   prefix deduplication (`contains` requires prev non-archive assistant text >= 16 chars
///   and next assistant text >= prev).
pub fn is_clean_disk_transcript(messages: &[JsValue]) -> bool {
    let mut prev_assistant: Option<(bool, Option<&JsString>)> = None;
    for row in messages {
        if !matches!(row, JsValue::Object(_)) {
            return false;
        }
        if truthy_opt(row.get("role")) && !truthy_opt(row.get("id")) {
            return false;
        }
        if is_interim(row) {
            return false;
        }
        if has_dirty_thinking_content(row) || has_thinking_tool_copy(row) {
            return false;
        }
        if is_role(row, "assistant") {
            let archive = truthy_opt(row.get("_handoffArchive"));
            let cur_str = match row.get("content") {
                Some(JsValue::String(s)) => Some(s),
                _ => None,
            };
            if let Some((prev_archive, prev_str)) = prev_assistant {
                if !prev_archive {
                    // Conservative check: if two consecutive assistants both have
                    // string content of >= 16 bytes (or non-string content), defer
                    // to full host normalization so `isMessageProtected` & `contains`
                    // semantics are never bypassed.
                    match (prev_str, cur_str) {
                        (Some(p), Some(c)) => {
                            let pt = p.to_string_lossy();
                            let ct = c.to_string_lossy();
                            let pt = pt.trim();
                            let ct = ct.trim();
                            if pt.len() >= 16 && ct.len() >= pt.len() && ct.starts_with(pt) {
                                return false;
                            }
                        }
                        _ => {
                            if assistant_text_len(row).is_none() {
                                // Non-string content arrays can't match `contains`,
                                // which only checks string content.
                            }
                        }
                    }
                }
            }
            prev_assistant = Some((archive, cur_str));
        } else if !is_nudge_message(row) {
            prev_assistant = None;
        }
    }
    true
}

/// Paginates an already-normalized message slice with identical semantics to
/// `RustChatHistory::paginate`.
pub fn paginate_slice(
    messages: &[JsValue],
    before_id: Option<&JsString>,
    limit: usize,
) -> PaginatedMessages {
    let mut end = messages.len();
    if let Some(target) = before_id {
        let found = messages
            .iter()
            .position(|msg| matches!(msg.get("id"), Some(JsValue::String(id)) if id == target));
        match found {
            Some(index) => end = index,
            None => {
                return PaginatedMessages {
                    messages: Vec::new(),
                    has_more: false,
                    before: None,
                };
            }
        }
    }
    let start = end.saturating_sub(limit);
    let before = if start > 0 {
        messages[start].get("id").cloned()
    } else {
        None
    };
    PaginatedMessages {
        messages: messages[start..end].to_vec(),
        has_more: start > 0,
        before,
    }
}

/// Off-V8 reverse tail scan for `latestAssistantAt`.
///
/// Returns:
/// - `Ok(Some(Some(ts)))`: exact timestamp in milliseconds (`ts > 0`, finite)
/// - `Ok(Some(None))`: exact `null` (no qualifying assistant message)
/// - `Ok(None)`: ambiguous or non-JSONL file — caller should fall back to full normalization
pub fn latest_assistant_at(path: &Path) -> io::Result<Option<Option<f64>>> {
    let mut found: Option<f64> = None;
    let mut ambiguous = false;
    let mut popping_interims = false;

    let scanned = visit_jsonl_tail_reverse_projected(path, &["role", "ts", "_interim"], |row| {
        let assistant = is_role(&row, "assistant");
        let interim = is_interim(&row);
        if assistant && interim {
            if popping_interims {
                return true;
            }
        } else {
            popping_interims = assistant;
        }
        if !assistant {
            return true;
        }
        let ts = row.get("ts").map(js_to_number).unwrap_or(f64::NAN);
        if ts.is_finite() && ts > 0.0 {
            found = Some(ts);
            return false;
        }
        // A final assistant without a valid `ts` could potentially have deduped
        // an earlier assistant that *did* have a `ts`; fall back conservatively.
        if !interim {
            ambiguous = true;
            return false;
        }
        true
    })?;

    if !scanned || ambiguous {
        return Ok(None);
    }
    Ok(Some(found))
}

/// Off-V8 reverse tail scan for `latestAssistantConclusion`.
///
/// Returns:
/// - `Ok(Some(Some(text)))`: exact redacted/clipped conclusion string
/// - `Ok(Some(None))`: exact `null`
/// - `Ok(None)`: ambiguous or non-JSONL file — caller should fall back to full normalization
pub fn latest_assistant_conclusion(
    path: &Path,
    home: &str,
) -> io::Result<Option<Option<JsString>>> {
    let mut found: Option<JsString> = None;
    let mut ambiguous = false;
    let mut popping_interims = false;

    let scanned =
        visit_jsonl_tail_reverse_projected(path, &["role", "content", "_interim"], |row| {
            let assistant = is_role(&row, "assistant");
            let interim = is_interim(&row);
            if assistant && interim {
                if popping_interims {
                    return true;
                }
            } else {
                popping_interims = assistant;
            }
            if !assistant {
                return true;
            }
            if let Some(conclusion) = conclusion_of_content(row.get("content"), home) {
                found = Some(conclusion);
                return false;
            }
            if !interim {
                ambiguous = true;
                return false;
            }
            true
        })?;

    if !scanned || ambiguous {
        return Ok(None);
    }
    Ok(Some(found))
}

/// Off-V8 reverse scan for `containsDelivery`.
///
/// Returns:
/// - `Ok(Some(true | false))`: exact answer without allocating V8 objects
/// - `Ok(None)`: ambiguous (matched an older assistant row that could have been
///   dropped by prefix dedup) or non-JSONL file — caller should fall back.
pub fn contains_delivery(path: &Path, delivery_id: &JsString) -> io::Result<Option<bool>> {
    if delivery_id.is_empty() {
        return Ok(Some(false));
    }
    let mut found = false;
    let mut ambiguous = false;
    let mut popping_interims = false;
    let mut seen_final_assistant = false;

    let scanned = visit_jsonl_tail_reverse_projected(
        path,
        &["deliveryId", "clientMsgId", "role", "_interim"],
        |row| {
            let assistant = is_role(&row, "assistant");
            let interim = is_interim(&row);
            if assistant && interim && popping_interims {
                return true;
            }
            let matches = matches!(row.get("deliveryId"), Some(JsValue::String(id)) if id == delivery_id)
                || matches!(row.get("clientMsgId"), Some(JsValue::String(id)) if id == delivery_id);
            if matches {
                if assistant && !interim && seen_final_assistant {
                    ambiguous = true;
                } else {
                    found = true;
                }
                return false;
            }
            if assistant && !interim {
                popping_interims = true;
                seen_final_assistant = true;
            } else if !assistant {
                popping_interims = false;
            }
            true
        },
    )?;

    if !scanned || ambiguous {
        return Ok(None);
    }
    Ok(Some(found))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("multicc-{prefix}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lru_budget_evicts_by_entries_bytes_and_respects_pins() {
        let mut cache = LruBudget::new(2, 100);
        cache.insert("s1".to_string(), 1, 40);
        cache.insert("s2".to_string(), 2, 40);
        assert_eq!(cache.get_touch("s1"), Some(&1));
        cache.insert("s3".to_string(), 3, 40);
        let evicted = cache.evict_excluding(&"s3".to_string());
        assert_eq!(evicted, vec!["s2".to_string()]);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.total_bytes(), 80);

        // Pin s1; inserting s4 with byte budget pressure must evict s3 instead of s1.
        cache.insert("s4".to_string(), 4, 70);
        let evicted: Vec<String> = cache
            .evict_unpinned::<_, ()>(&"s4".to_string(), |k| Ok(k == "s1"))
            .unwrap();
        assert_eq!(evicted, vec!["s3".to_string()]);
        assert!(cache.contains_key("s1"));
        assert!(cache.contains_key("s4"));
        assert!(!cache.contains_key("s3"));
    }

    #[test]
    fn tail_queries_handle_jsonl_interims_and_deliveries_without_v8() {
        let dir = TestDir::new("tail-query");
        let file = dir.path().join("s1.json");
        let mut f = fs::File::create(&file).unwrap();
        writeln!(
            f,
            r#"{{"id":"m1","role":"user","content":"hi","deliveryId":"d-user","ts":1000}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"id":"m2","role":"assistant","content":"draft","_interim":true,"deliveryId":"d-interim","ts":2000}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"id":"m3","role":"assistant","content":"final answer","clientMsgId":"c-final","ts":3000}}"#
        )
        .unwrap();
        drop(f);

        assert_eq!(latest_assistant_at(&file).unwrap(), Some(Some(3000.0)));
        assert_eq!(
            latest_assistant_conclusion(&file, "")
                .unwrap()
                .unwrap()
                .unwrap()
                .to_string_lossy(),
            "final answer"
        );
        assert_eq!(
            contains_delivery(&file, &JsString::from_rust_str("d-user")).unwrap(),
            Some(true)
        );
        assert_eq!(
            contains_delivery(&file, &JsString::from_rust_str("c-final")).unwrap(),
            Some(true)
        );
        // Superseded interim row must not match.
        assert_eq!(
            contains_delivery(&file, &JsString::from_rust_str("d-interim")).unwrap(),
            Some(false)
        );
        assert_eq!(
            contains_delivery(&file, &JsString::from_rust_str("missing")).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn classification_projection_matches_legacy_rules_and_rejects_corruption() {
        let dir = TestDir::new("classify");
        let path = dir.path().join("s.json");
        let rows = serde_json::json!([
            {"role":"assistant","content":"first"},
            {"role":"assistant","content":"你好🌏","tools":{"$blob":"missing"}},
            {"role":"user","content":"not a reply"},
            {"role":"assistant","content":[{"text":"block"}]},
            {"role":"assistant","content":"ok"}
        ]);
        for text in [
            rows.to_string(),
            rows.as_array()
                .unwrap()
                .iter()
                .map(|r| format!("{r}\n"))
                .collect(),
        ] {
            fs::write(&path, text).unwrap();
            assert_eq!(
                latest_string_assistant(&path, 4).unwrap(),
                crate::session_admin::latest_string_assistant(&rows, 4)
            );
        }
        fs::write(&path, "{}\n{bad}\n{}\n").unwrap();
        assert!(latest_string_assistant(&path, 4).is_err());
    }

    #[test]
    fn expired_history_leaves_live_snapshots_and_recent_cache_entries_intact() {
        let dir = TestDir::new("idle-cache");
        let cold = dir.path().join("cold.json");
        let hot = dir.path().join("hot.json");
        let mut cache = TranscriptCache::default();
        fs::write(&cold, "{}").unwrap();
        fs::write(&hot, "{}").unwrap();
        let held = cache.get_or_load(&cold).unwrap();
        let used = cache.get_or_load(&hot).unwrap().bytes;
        for slot in cache.budget.entries.values_mut() {
            slot.value.last_read -= Duration::from_secs(600);
        }
        cache.get_or_load(&hot).unwrap();
        cache.expire_idle(Duration::from_secs(300));
        assert_eq!(held.messages.len(), 1);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.total_bytes(), used);
        fs::remove_file(&hot).unwrap();
        assert!(cache.read_owned(&hot).is_err());
        assert!(cache.is_empty());
    }

    #[test]
    fn cache_charges_expanded_blobs_and_skips_oversized_rows() {
        let dir = TestDir::new("expanded-cache");
        let file = dir.path().join("large.json");
        let mut row = JsValue::object(vec![("tools", JsValue::from("x".repeat(8192)))]);
        crate::chat_history_blob::prepare_row(dir.path(), &mut row);
        fs::write(&file, crate::js::json_stringify(&row).unwrap()).unwrap();
        assert!(file.metadata().unwrap().len() < 1024);
        let mut cache = TranscriptCache::new(4, 8192);
        let small = dir.path().join("small.json");
        fs::write(&small, "{}").unwrap();
        cache.get_or_load(&small).unwrap();
        let used = cache.total_bytes();
        let entry = cache.get_or_load(&file).unwrap();
        assert!(entry.bytes >= 16384);
        assert_eq!(cache.read_owned(&file).unwrap(), &*entry.messages);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.total_bytes(), used);
    }

    #[test]
    fn transcript_cache_loads_paginates_and_reloads_on_disk_change() {
        let dir = TestDir::new("tail-query");
        let file = dir.path().join("clean.json");
        fs::write(
            &file,
            concat!(
                r#"{"id":"m1","role":"user","content":"one"}"#,
                "\n",
                r#"{"id":"m2","role":"assistant","content":"two"}"#,
                "\n",
                r#"{"id":"m3","role":"user","content":"three"}"#,
                "\n"
            ),
        )
        .unwrap();

        let mut cache = TranscriptCache::new(4, 1024 * 1024);
        let msgs = cache.get_or_load_clean(&file).unwrap().unwrap();
        assert_eq!(msgs.len(), 3);

        let page1 = paginate_slice(&msgs, None, 2);
        assert_eq!(page1.messages.len(), 2);
        assert!(page1.has_more);
        assert_eq!(page1.before, Some(JsValue::from("m2")));

        let page2 = paginate_slice(&msgs, Some(&JsString::from_rust_str("m2")), 2);
        assert_eq!(page2.messages.len(), 1);
        assert!(!page2.has_more);
        assert_eq!(page2.before, None);

        // Append a dirty interim line; file stamp changes and clean_disk becomes false.
        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(
            f,
            r#"{{"id":"m4","role":"assistant","content":"draft","_interim":true}}"#
        )
        .unwrap();
        drop(f);

        assert!(cache.get_or_load_clean(&file).unwrap().is_none());
    }
}
