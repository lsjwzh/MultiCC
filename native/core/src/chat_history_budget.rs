//! Write-time limits for the shared JSONL transcript.
use crate::{
    chat_history_blob,
    chat_history_maintenance::{compact_aux_row, AUX_SESSION, DEFAULT_AUX_KEEP},
    js::{json_parse, json_stringify_or_undefined, JsValue},
};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

const MIN_RECENT: usize = 4;
const MAX_ROW_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy)]
pub struct Budget {
    pub bytes: usize,
    pub rows: usize,
    pub aux: bool,
}

impl Budget {
    pub fn for_path(path: &Path) -> Self {
        let aux = path.file_stem().is_some_and(|stem| stem == AUX_SESSION);
        let (variable, default) = if aux {
            ("MULTICC_CHAT_HISTORY_AUX_MAX_BYTES", 8 << 20)
        } else {
            ("MULTICC_CHAT_HISTORY_MAX_BYTES", 16 << 20)
        };
        let bytes = std::env::var(variable)
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|bytes| (4096..=isize::MAX as usize).contains(bytes))
            .unwrap_or(default);
        Self {
            bytes,
            rows: if aux { DEFAULT_AUX_KEEP } else { usize::MAX },
            aux,
        }
    }

    fn row_bytes(self) -> usize {
        (self.bytes / (2 * MIN_RECENT)).min(MAX_ROW_BYTES)
    }

    /// Prepare one new row. Only return a replacement when the live view differs
    /// from the durable view. Externalization alone is transparent to readers.
    pub fn encode_row(
        self,
        root: &Path,
        mut row: JsValue,
        externalize: bool,
    ) -> (String, u64, Option<String>) {
        let mut changed = false;
        if self.aux {
            let compact = compact_aux_row(&row);
            changed = compact != row;
            row = compact;
        }
        let (logical, truncated) = chat_history_blob::prepare_row_with(root, &mut row, externalize);
        changed |= truncated;
        let mut line = json_stringify_or_undefined(&row);
        if line.len() >= self.row_bytes() {
            // Oversize metadata can defeat the content/tools limits. Keep small
            // identity and replay fields and mark the resulting record.
            let mut minimal = JsValue::object(vec![("truncated", JsValue::Bool(true))]);
            for key in [
                "id",
                "role",
                "ts",
                "turnId",
                "taskId",
                "deliveryId",
                "clientMsgId",
                "_interim",
                "_handoffArchive",
            ] {
                if let Some(value) = row.get(key) {
                    let mut candidate = minimal.clone();
                    set(&mut candidate, key, value.clone());
                    if json_stringify_or_undefined(&candidate).len() < self.row_bytes() {
                        minimal = candidate;
                    }
                }
            }
            if let Some(content) = row.get("content") {
                let available = self
                    .row_bytes()
                    .saturating_sub(json_stringify_or_undefined(&minimal).len() + 16);
                if available >= 64 {
                    let mut content = content.clone();
                    chat_history_blob::truncate_field(&mut content, available);
                    let mut candidate = minimal.clone();
                    set(&mut candidate, "content", content);
                    if json_stringify_or_undefined(&candidate).len() < self.row_bytes() {
                        minimal = candidate;
                    }
                }
            }
            row = minimal;
            line = json_stringify_or_undefined(&row);
            changed = true;
        }
        let replacement = changed.then(|| {
            chat_history_blob::expand_row(root, &mut row);
            json_stringify_or_undefined(&row)
        });
        line.push('\n');
        (line, logical, replacement)
    }

    pub fn encode(self, root: &Path, messages: Vec<JsValue>) -> Encoded {
        let total = messages.len();
        self.collect(
            total,
            messages
                .into_iter()
                .rev()
                .map(|row| self.encode_row(root, row, true)),
        )
    }

    pub fn bound_sync(self, root: &Path, bytes: &[u8], total: usize) -> Encoded {
        self.collect(
            total,
            bytes
                .split_inclusive(|byte| *byte == b'\n')
                .rev()
                .map(|row| {
                    let line = std::str::from_utf8(row).expect("encoded JS history is UTF-8");
                    if self.aux
                        || row.len() >= self.row_bytes()
                        || row.len() > chat_history_blob::TOOLS_MAX_BYTES
                    {
                        if let Ok(decoded) = json_parse(line) {
                            let encoded = self.encode_row(root, decoded, false);
                            if encoded.2.is_some() {
                                return encoded;
                            }
                        }
                    }
                    (line.to_owned(), row.len() as u64, None)
                }),
        )
    }

    fn collect(
        self,
        total: usize,
        newest_first: impl Iterator<Item = (String, u64, Option<String>)>,
    ) -> Encoded {
        let mut picked = Vec::new();
        let mut used = 0;
        for encoded in newest_first.take(self.rows) {
            if used + encoded.0.len() > self.bytes {
                break;
            }
            used += encoded.0.len();
            picked.push(encoded);
        }
        let mut result = Encoded {
            bytes: Vec::with_capacity(used),
            dropped: total.saturating_sub(picked.len()),
            ..Encoded::default()
        };
        for (index, (line, logical, replacement)) in picked.into_iter().rev().enumerate() {
            result.bytes.extend_from_slice(line.as_bytes());
            result.ends.push(result.bytes.len() as u64);
            result.logical.push(logical);
            if let Some(replacement) = replacement {
                result.replacements.push((index, replacement));
            }
        }
        result
    }

    /// Reclaim headroom only when the combined append crosses the hard cap.
    /// This bounds copying of the retained suffix under sustained writes.
    pub fn compact_existing(
        self,
        file: &mut File,
        keep_bytes: u64,
        keep_lines: Option<usize>,
        tail: &mut Encoded,
    ) -> io::Result<Option<Encoded>> {
        let total = keep_bytes.saturating_add(tail.bytes.len() as u64);
        let aux_fits = !self.aux
            || keep_lines.is_some_and(|kept| kept.saturating_add(tail.ends.len()) <= self.rows);
        if total <= self.bytes as u64 && aux_fits && tail.dropped == 0 {
            return Ok(None);
        }
        let available = (self.bytes.saturating_sub(tail.bytes.len()) as u64).min(keep_bytes);
        let mut read_start = keep_bytes - available;
        let mut prefix = Vec::new();
        if tail.dropped == 0 && tail.ends.len() < self.rows && available > 0 {
            // Include one preceding byte to distinguish an exact line boundary.
            read_start = read_start.saturating_sub(1);
            file.seek(SeekFrom::Start(read_start))?;
            (&mut *file)
                .take(keep_bytes - read_start)
                .read_to_end(&mut prefix)?;
            if prefix.len() as u64 != keep_bytes - read_start {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "history prefix changed",
                ));
            }
        }
        let all_rows = line_ends(&prefix);
        let aux_overflow = self.aux
            && (keep_lines.unwrap_or(all_rows.len()) + tail.ends.len() > self.rows
                || (tail.ends.len() == self.rows && keep_bytes > 0));
        if total <= self.bytes as u64 && !aux_overflow && tail.dropped == 0 {
            return Ok(None);
        }
        let target = (self.bytes - self.bytes / 4).max(tail.bytes.len());
        let max_prefix = target - tail.bytes.len();
        let max_rows = if aux_overflow {
            self.rows - self.rows / 10
        } else {
            self.rows
        };
        let max_prefix_rows = max_rows.saturating_sub(tail.ends.len());
        let earliest = if read_start == 0 {
            0
        } else {
            all_rows.first().copied().unwrap_or(prefix.len())
        };
        let start = all_rows
            .len()
            .checked_sub(max_prefix_rows.saturating_add(1))
            .map(|index| all_rows[index])
            .unwrap_or(0)
            .max(earliest);
        let boundary = prefix.len().saturating_sub(max_prefix);
        let start = if start >= boundary {
            start
        } else {
            all_rows
                .iter()
                .copied()
                .find(|&end| end >= boundary)
                .unwrap_or(prefix.len())
        };
        prefix.drain(..start);
        let mut bytes = prefix;
        let mut ends: Vec<u64> = all_rows
            .into_iter()
            .filter(|end| *end > start)
            .map(|end| (end - start) as u64)
            .collect();
        let kept = ends.len();
        let offset = bytes.len() as u64;
        bytes.append(&mut tail.bytes);
        ends.extend(tail.ends.iter().map(|end| offset + end));
        Ok(Some(Encoded {
            bytes,
            ends,
            logical: Vec::new(),
            dropped: 0,
            replacements: tail
                .replacements
                .drain(..)
                .map(|(index, row)| (kept + index, row))
                .collect(),
        }))
    }
}

fn set(row: &mut JsValue, key: &'static str, value: JsValue) {
    crate::quota_guard::set(row, key, value);
}

pub fn line_ends(bytes: &[u8]) -> Vec<usize> {
    bytes
        .iter()
        .enumerate()
        .filter_map(|(offset, byte)| (*byte == b'\n').then_some(offset + 1))
        .collect()
}

#[derive(Default)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub ends: Vec<u64>,
    pub logical: Vec<u64>,
    pub dropped: usize,
    pub replacements: Vec<(usize, String)>,
}
