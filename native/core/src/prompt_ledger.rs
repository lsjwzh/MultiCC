//! Per-native-thread prompt delivery ledger for deduplicating cross-turn
//! `[Curated Memory]` entries and slimming `[AutoCommit status]` notices.
//!
//! Design invariants:
//! 1. State is strictly scoped to a single native thread (`cli:native_id`),
//!    NEVER permanently scoped to the logical session. Switching CLI, rotating
//!    context, or starting a fresh thread immediately invalidates the ledger
//!    so the new native thread receives full rules and memories.
//! 2. Pending updates computed during `prepare_turn` are committed ONLY after
//!    a turn completes successfully. Failed or cancelled turns never poison the
//!    ledger, ensuring retries re-deliver skipped items.
//! 3. AutoCommit transitions (`ON -> OFF` and `OFF -> ON`) always send the full
//!    status explanation so the model never relies on a stale prior readout,
//!    while steady-state `ON` turns emit a compact 1-line status tag.
//! 4. Native compaction (a sharp context drop on the same thread) resets the
//!    ledger so critical memories and rules are re-injected on the next turn.

use crate::message_composer::{AUTO_OFF, AUTO_OFF_COMPACT, AUTO_ON, AUTO_ON_COMPACT};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const MAX_DELIVERED_MEMORY_HASHES: usize = 128;
const COMPACTION_PREV_MIN_TOKENS: u64 = 60_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPromptLedger {
    pub thread_key: String,
    #[serde(default)]
    pub auto_commit_explained: bool,
    #[serde(default)]
    pub last_auto_commit: Option<bool>,
    #[serde(default)]
    pub delivered_memory_hashes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingLedgerUpdate {
    pub auto_commit_explained: bool,
    pub last_auto_commit: Option<bool>,
    pub delivered_memory_hashes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoCommitSelection {
    pub text: &'static str,
    pub next_explained: bool,
    pub next_state: Option<bool>,
}

pub fn thread_key(cli: &str, native_id: &str) -> Option<String> {
    let cli = cli.trim();
    let native_id = native_id.trim();
    if cli.is_empty() || native_id.is_empty() {
        return None;
    }
    Some(format!("{cli}:{native_id}"))
}

/// Returns the active ledger ONLY if the native thread has already started and
/// the ledger's `thread_key` matches `(cli, native_id)`.
pub fn effective_ledger<'a>(
    ledger: Option<&'a ThreadPromptLedger>,
    cli: &str,
    native_id: &str,
    native_started: bool,
) -> Option<&'a ThreadPromptLedger> {
    if !native_started {
        return None;
    }
    let expected = thread_key(cli, native_id)?;
    ledger.filter(|entry| entry.thread_key == expected)
}

/// Select the `[AutoCommit status]` prefix for the current turn.
///
/// - System sessions (`aux`/`gateway`) receive nothing.
/// - Always-OFF sessions receive nothing (preserving baseline behavior).
/// - First ON turn on a native thread receives full `AUTO_ON`.
/// - Subsequent ON turns on the same native thread receive `AUTO_ON_COMPACT`.
/// - Transition from ON -> OFF receives full `AUTO_OFF` so the model does not
///   keep assuming MultiCC will auto-commit.
/// - Subsequent OFF turns after an ON -> OFF transition receive `AUTO_OFF_COMPACT`.
/// - Transition back from OFF -> ON receives full `AUTO_ON`.
pub fn select_auto_commit_prompt(
    effective: Option<&ThreadPromptLedger>,
    is_system_session: bool,
    auto_commit_on: bool,
) -> AutoCommitSelection {
    if is_system_session {
        return AutoCommitSelection {
            text: "",
            next_explained: false,
            next_state: None,
        };
    }

    match effective {
        None => {
            if auto_commit_on {
                AutoCommitSelection {
                    text: AUTO_ON,
                    next_explained: true,
                    next_state: Some(true),
                }
            } else {
                AutoCommitSelection {
                    text: "",
                    next_explained: false,
                    next_state: Some(false),
                }
            }
        }
        Some(ledger) => {
            if auto_commit_on {
                if ledger.last_auto_commit == Some(true) && ledger.auto_commit_explained {
                    AutoCommitSelection {
                        text: AUTO_ON_COMPACT,
                        next_explained: true,
                        next_state: Some(true),
                    }
                } else {
                    AutoCommitSelection {
                        text: AUTO_ON,
                        next_explained: true,
                        next_state: Some(true),
                    }
                }
            } else if ledger.last_auto_commit == Some(true) {
                AutoCommitSelection {
                    text: AUTO_OFF,
                    next_explained: true,
                    next_state: Some(false),
                }
            } else if ledger.last_auto_commit == Some(false) && ledger.auto_commit_explained {
                AutoCommitSelection {
                    text: AUTO_OFF_COMPACT,
                    next_explained: true,
                    next_state: Some(false),
                }
            } else {
                AutoCommitSelection {
                    text: "",
                    next_explained: false,
                    next_state: Some(false),
                }
            }
        }
    }
}

/// Deterministic 16-hex-char SHA-256 content hash for a formatted curated
/// memory line (`- (scope · name) excerpt`). Any edit to the memory entry
/// produces a new hash and causes re-delivery on the next matching turn.
pub fn hash_memory_line(line: &str) -> String {
    let digest = Sha256::digest(line.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Filter retrieved curated memory lines against the active native thread's
/// delivery ledger. Returns `(formatted_block, newly_delivered_hashes)`.
pub fn filter_curated_memory_lines(
    effective: Option<&ThreadPromptLedger>,
    lines: &[String],
) -> (Option<String>, Vec<String>) {
    if lines.is_empty() {
        return (None, Vec::new());
    }
    let delivered: HashSet<&str> = effective
        .map(|ledger| {
            ledger
                .delivered_memory_hashes
                .iter()
                .map(String::as_str)
                .collect()
        })
        .unwrap_or_default();

    let mut fresh_lines = Vec::new();
    let mut new_hashes = Vec::new();
    let mut seen_this_turn = HashSet::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let hash = hash_memory_line(trimmed);
        if delivered.contains(hash.as_str()) || !seen_this_turn.insert(hash.clone()) {
            continue;
        }
        fresh_lines.push(trimmed);
        new_hashes.push(hash);
    }

    if fresh_lines.is_empty() {
        return (None, Vec::new());
    }
    let block = format!(
        "[Curated Memory]\n{}\n[End of Curated Memory]",
        fresh_lines.join("\n")
    );
    (Some(block), new_hashes)
}

/// Commit a turn's `PendingLedgerUpdate` after the turn completes successfully.
pub fn commit_update(
    prev: Option<&ThreadPromptLedger>,
    cli: &str,
    native_id: &str,
    update: &PendingLedgerUpdate,
) -> Option<ThreadPromptLedger> {
    let key = thread_key(cli, native_id)?;
    let mut ledger = prev
        .filter(|entry| entry.thread_key == key)
        .cloned()
        .unwrap_or_else(|| ThreadPromptLedger {
            thread_key: key,
            ..Default::default()
        });

    if update.last_auto_commit.is_some() {
        ledger.last_auto_commit = update.last_auto_commit;
        ledger.auto_commit_explained = update.auto_commit_explained;
    }

    for hash in &update.delivered_memory_hashes {
        if !ledger.delivered_memory_hashes.contains(hash) {
            ledger.delivered_memory_hashes.push(hash.clone());
        }
    }
    if ledger.delivered_memory_hashes.len() > MAX_DELIVERED_MEMORY_HASHES {
        let drain = ledger.delivered_memory_hashes.len() - MAX_DELIVERED_MEMORY_HASHES;
        ledger.delivered_memory_hashes.drain(..drain);
    }
    Some(ledger)
}

/// Detect whether the underlying CLI performed native compaction on the same
/// thread (a >= 40% drop from at least 60K context tokens). When true, the
/// ledger should be cleared so memories and AutoCommit rules are re-delivered.
pub fn should_reset_on_compaction(prev_context_tokens: u64, next_context_tokens: u64) -> bool {
    prev_context_tokens >= COMPACTION_PREV_MIN_TOKENS
        && next_context_tokens > 0
        && next_context_tokens.saturating_mul(10) <= prev_context_tokens.saturating_mul(6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_commit_lifecycle_handles_steady_on_and_transitions_and_always_off() {
        // Always-OFF session: 0 bytes on turn 1 and turn 2.
        let t1_off = select_auto_commit_prompt(None, false, false);
        assert_eq!(t1_off.text, "");
        assert!(!t1_off.next_explained);
        assert_eq!(t1_off.next_state, Some(false));
        let l1_off = commit_update(
            None,
            "claude",
            "t1",
            &PendingLedgerUpdate {
                auto_commit_explained: t1_off.next_explained,
                last_auto_commit: t1_off.next_state,
                delivered_memory_hashes: vec![],
            },
        )
        .unwrap();
        let t2_off = select_auto_commit_prompt(Some(&l1_off), false, false);
        assert_eq!(t2_off.text, "");

        // Turn 1 ON -> full AUTO_ON.
        let t1_on = select_auto_commit_prompt(None, false, true);
        assert_eq!(t1_on.text, AUTO_ON);
        assert!(t1_on.next_explained);
        assert_eq!(t1_on.next_state, Some(true));
        let l1 = commit_update(
            None,
            "claude",
            "uuid-1",
            &PendingLedgerUpdate {
                auto_commit_explained: t1_on.next_explained,
                last_auto_commit: t1_on.next_state,
                delivered_memory_hashes: vec![],
            },
        )
        .unwrap();

        // Turn 2 ON (same thread) -> compact 1-line readout.
        let t2_on = select_auto_commit_prompt(Some(&l1), false, true);
        assert_eq!(t2_on.text, AUTO_ON_COMPACT);

        // Turn 3 toggled OFF -> full AUTO_OFF so model doesn't keep stale ON assumption.
        let t3_off = select_auto_commit_prompt(Some(&l1), false, false);
        assert_eq!(t3_off.text, AUTO_OFF);
        let l3 = commit_update(
            Some(&l1),
            "claude",
            "uuid-1",
            &PendingLedgerUpdate {
                auto_commit_explained: t3_off.next_explained,
                last_auto_commit: t3_off.next_state,
                delivered_memory_hashes: vec![],
            },
        )
        .unwrap();

        // Turn 4 still OFF -> compact OFF readout.
        let t4_off = select_auto_commit_prompt(Some(&l3), false, false);
        assert_eq!(t4_off.text, AUTO_OFF_COMPACT);

        // Turn 5 toggled back ON -> full AUTO_ON again.
        let t5_on = select_auto_commit_prompt(Some(&l3), false, true);
        assert_eq!(t5_on.text, AUTO_ON);

        // System sessions never get AutoCommit status.
        assert_eq!(select_auto_commit_prompt(None, true, true).text, "");
        assert_eq!(select_auto_commit_prompt(Some(&l1), true, false).text, "");
    }

    #[test]
    fn curated_memory_dedup_skips_unchanged_delivers_new_and_resets_on_new_thread() {
        let m1 = "- (shared · MEMORY.md) Never restart multicc automatically.".to_string();
        let m2 = "- (project · MEMORY.md) Default backend is Rust.".to_string();
        let m3 = "- (project · MEMORY.md) Use cargo test --locked.".to_string();

        // Turn 1: fresh thread receives m1 and m2.
        let (block1, hashes1) = filter_curated_memory_lines(None, &[m1.clone(), m2.clone()]);
        let block1 = block1.expect("turn 1 should inject memories");
        assert!(block1.contains(&m1));
        assert!(block1.contains(&m2));
        assert_eq!(hashes1.len(), 2);

        // If Turn 1 failed (ledger NOT committed), retry still receives both.
        let eff_before_commit = effective_ledger(None, "codex", "thr_1", true);
        let (retry_block, _) =
            filter_curated_memory_lines(eff_before_commit, &[m1.clone(), m2.clone()]);
        assert!(retry_block.is_some());

        // Turn 1 succeeds -> commit ledger.
        let ledger = commit_update(
            None,
            "codex",
            "thr_1",
            &PendingLedgerUpdate {
                auto_commit_explained: false,
                last_auto_commit: None,
                delivered_memory_hashes: hashes1,
            },
        )
        .unwrap();

        // Turn 2 (same thread, same entries) -> completely skipped!
        let eff = effective_ledger(Some(&ledger), "codex", "thr_1", true);
        let (block2, hashes2) = filter_curated_memory_lines(eff, &[m1.clone(), m2.clone()]);
        assert!(block2.is_none());
        assert!(hashes2.is_empty());

        // Turn 3 (same thread, m1 unchanged + m3 newly matched) -> ONLY m3 delivered!
        let (block3, hashes3) = filter_curated_memory_lines(eff, &[m1.clone(), m3.clone()]);
        let block3 = block3.expect("new memory entry must be delivered");
        assert!(!block3.contains(&m1));
        assert!(block3.contains(&m3));
        assert_eq!(hashes3.len(), 1);

        // Modified entry on disk -> new hash -> re-delivered!
        let m1_edited =
            "- (shared · MEMORY.md) Never restart multicc automatically (v2).".to_string();
        let (block_edited, _) = filter_curated_memory_lines(eff, std::slice::from_ref(&m1_edited));
        assert!(block_edited.unwrap().contains(&m1_edited));

        // After context rotation (new thread id) or CLI switch -> ledger invalid -> re-delivers all!
        assert!(effective_ledger(Some(&ledger), "codex", "thr_2", true).is_none());
        assert!(effective_ledger(Some(&ledger), "claude", "thr_1", true).is_none());
        assert!(effective_ledger(Some(&ledger), "codex", "thr_1", false).is_none());
        let (block_rotated, _) = filter_curated_memory_lines(
            effective_ledger(Some(&ledger), "codex", "thr_2", true),
            &[m1.clone(), m2.clone()],
        );
        let block_rotated = block_rotated.expect("rotated thread must re-deliver memories");
        assert!(block_rotated.contains(&m1));
        assert!(block_rotated.contains(&m2));
    }

    #[test]
    fn compaction_detection_resets_only_on_significant_drop() {
        assert!(!should_reset_on_compaction(50_000, 10_000));
        assert!(!should_reset_on_compaction(100_000, 0));
        assert!(!should_reset_on_compaction(100_000, 70_000));
        assert!(should_reset_on_compaction(100_000, 60_000));
        assert!(should_reset_on_compaction(140_000, 35_000));
    }
}
