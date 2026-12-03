//! 历史文件协议与追加账本。文件 IO 已由 Rust 原生完成。
//! 解析仍调用宿主引擎的 JSON.parse/stringify，因为调用方需要 JS 消息对象；
//! 文件字节、行末字节偏移、原子写入与失败清理都由 Rust 唯一拥有。
//! 不跨宿主回调持有借用；消息引用由可追踪 anchor 保存，不克隆正文。
use crate::{
    js_host_value::{Value, Values},
    js_live::LiveValue as L,
    node_fs_error,
};
use multicc_core::{
    chat_history_blob,
    chat_history_budget::{Budget, Encoded},
    chat_history_file::{
        safe_stem, scan_json_lines, scan_legacy_array, scan_legacy_records, starts_with_array,
        transcript_path as history_path, visibility_path, LegacyError, LineError, Row,
    },
    chat_history_file_repository as facade_core,
    chat_history_index::{HistoryIndex, IndexError},
    chat_history_index_db as index_db,
    chat_history_maintenance::AUX_SESSION,
    js::{is_js_whitespace_char, json_parse, JsValue as J, JsValue as SemanticValue},
    state_file,
};
use napi::{
    bindgen_prelude::{AsyncTask, ToNapiValue, Unknown},
    check_status, sys, Env, Error, JsValue, Result, Task,
};
use napi_derive::napi;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::{CStr, CString},
    fs::{self, File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    ptr,
    rc::Rc,
};

fn text<'a>(a: L<'a>, value: &str) -> Result<L<'a>> {
    a.from_value(&J::string(value))
}
fn number(a: L<'_>, value: f64) -> Result<L<'_>> {
    a.from_value(&J::Number(value))
}
fn array(a: L<'_>) -> Result<L<'_>> {
    a.from_value(&J::Array(vec![]))
}
fn method<'a>(value: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    value.get(name)?.call(value, args)
}
fn length(a: L<'_>) -> Result<usize> {
    Ok(a.get(c"length")?.number()? as usize)
}
fn regexp<'a>(a: L<'a>, pattern: &str, flags: &str) -> Result<L<'a>> {
    a.global()?
        .get(c"RegExp")?
        .construct(&[text(a, pattern)?, text(a, flags)?])
}
fn json<'a>(value: L<'a>, op: &CStr) -> Result<L<'a>> {
    method(value.global()?.get(c"JSON")?, op, &[value])
}
fn safe_name(a: L<'_>) -> Result<L<'_>> {
    let value = if a.truthy()? { a } else { text(a, "")? };
    let value = a.global()?.get(c"String")?.call_plain(&[value])?;
    let string = value
        .string()?
        .ok_or_else(|| Error::from_reason("history repository session name is not a string"))?;
    text(a, &safe_stem(string.as_units().iter().copied()))
}
fn corrupt(a: L<'_>, message: &str) -> Result<Error> {
    let error = a
        .global()?
        .get(c"TypeError")?
        .construct(&[text(a, &format!("[session] {message}"))?])?;
    error.set(c"code", text(a, "CHAT_HISTORY_CORRUPT")?)?;
    Ok(error.throw_error())
}
fn caught<'a>(a: L<'a>, error: Error) -> Result<L<'a>> {
    if let Some(value) = a.exception_value()? {
        return Ok(value);
    }
    a.global()?
        .get(c"Error")?
        .construct(&[text(a, &error.reason)?])
}
fn missing(error: L<'_>, guarded: bool) -> Result<bool> {
    if guarded && !error.truthy()? {
        return Ok(false);
    }
    error.get(c"code")?.is_string("ENOENT")
}
fn range_error(a: L<'_>, value: f64) -> Result<Error> {
    let rendered = a
        .global()?
        .get(c"String")?
        .call_plain(&[number(a, value)?])?;
    let rendered = rendered
        .string()?
        .map(|value| value.to_string_lossy())
        .unwrap_or_default();
    let message =
        format!("The value of \"len\" is out of range. It must be an integer. Received {rendered}");
    let error = a
        .global()?
        .get(c"RangeError")?
        .construct(&[text(a, &message)?])?;
    error.set(c"code", text(a, "ERR_OUT_OF_RANGE")?)?;
    Ok(error.throw_error())
}
fn parse_transcript(input: L<'_>) -> Result<L<'_>> {
    let body = method(
        input,
        c"replace",
        &[regexp(input, "^\u{feff}", "")?, text(input, "")?],
    )?;
    let start = method(body, c"search", &[regexp(input, "\\S", "")?])?.number()?;
    if start < 0.0 {
        return Err(corrupt(input, "chat history file is empty")?);
    }
    if method(body, c"charAt", &[number(input, start)?])?.is_string("[")? {
        let value = json(body, c"parse")?;
        if !value.is_array()? {
            return Err(corrupt(input, "chat history file must contain an array")?);
        }
        return Ok(value);
    }
    let complete = method(body, c"endsWith", &[text(input, "\n")?])?.truthy()?;
    let lines = method(body, c"split", &[text(input, "\n")?])?;
    if complete {
        method(lines, c"pop", &[])?;
    }
    let messages = array(input)?;
    for index in 0..length(lines)? {
        let line = lines.element(index as u32)?;
        if !method(line, c"trim", &[])?.truthy()? {
            continue;
        }
        let torn = !complete && index == length(lines)? - 1 && length(messages)? > 0;
        let parsed = match input.catch(|| json(line, c"parse"))? {
            Some(value) => value,
            None if torn => break,
            None => {
                return Err(corrupt(
                    input,
                    &format!("chat history line {} is not valid JSON", index + 1),
                )?)
            }
        };
        if !parsed.truthy()?
            || parsed.kind()? != sys::ValueType::napi_object
            || parsed.is_array()?
        {
            if torn {
                break;
            }
            return Err(corrupt(
                input,
                &format!("chat history line {} is not a message object", index + 1),
            )?);
        }
        method(messages, c"push", &[parsed])?;
    }
    Ok(messages)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[napi(object)]
pub struct HistoryProbeError {
    pub error_type: String,
    pub message: String,
    pub code: String,
    pub errno: Option<i32>,
    pub syscall: Option<String>,
    pub path: Option<String>,
    pub json_source: Option<String>,
}

#[napi(object)]
pub struct HistoryProbeResult {
    pub found: bool,
    pub error: Option<HistoryProbeError>,
}

pub struct DeliveryProbeJob {
    root: PathBuf,
    session_id: String,
    delivery_id: String,
}

/// Physical access only. The history service still owns normalization,
/// visibility, projection and all mutations; this must not replace its cache.
pub struct HistoryPhysicalPageJob {
    root: PathBuf,
    session_id: String,
    start: u32,
    end: u32,
    byte_budget: u32,
}

#[napi(object)]
pub struct HistoryPhysicalLedger {
    pub len: u32,
    pub bytes: f64,
    pub ends: Vec<f64>,
}

#[napi(object)]
pub struct HistoryPhysicalPage {
    pub total: u32,
    pub records: Vec<String>,
    pub ledger: Option<HistoryPhysicalLedger>,
}

/// Index key for a transcript file. `path_for` always names the file from its
/// safe session stem, so the stem is the stable identity both writers and
/// readers can agree on without re-deriving the JS sanitizer.
fn session_key(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn update_index_from_snapshot(
    root: &Path,
    path: &Path,
    bytes: &[u8],
    ends: &[u64],
    logical: &[u64],
) {
    if session_key(path) == AUX_SESSION {
        index_db::remove_session(root, AUX_SESSION);
        return;
    }
    let Some((file_bytes, mtime)) = index_db::path_stamp(path) else {
        return;
    };
    let mut rows = index_db::rows_from_encoded(bytes, ends, 0);
    for (index, row) in rows.iter_mut().enumerate() {
        if let Some(size) = logical.get(index) {
            row.bytes = *size;
        }
    }
    let _ = index_db::replace_session(root, &session_key(path), file_bytes, mtime, &rows);
}

fn physical_index_error(error: IndexError) -> Error {
    let code = match error {
        IndexError::Io(_) => "HISTORY_INDEX_IO",
        IndexError::Empty => "HISTORY_INDEX_EMPTY",
        IndexError::LegacyArray => "HISTORY_INDEX_LEGACY_ARRAY",
        IndexError::Corrupt(_) => "HISTORY_INDEX_CORRUPT",
        IndexError::Changed => "HISTORY_INDEX_CHANGED",
        IndexError::InvalidRange => "HISTORY_INDEX_INVALID_RANGE",
        IndexError::ByteBudget => "HISTORY_INDEX_BYTE_BUDGET",
    };
    Error::from_reason(code)
}

impl Task for HistoryPhysicalPageJob {
    type Output = HistoryPhysicalPage;
    type JsValue = HistoryPhysicalPage;

    fn compute(&mut self) -> Result<Self::Output> {
        if self.end < self.start
            || self.end - self.start > 100
            || self.byte_budget > 16 * 1024 * 1024
        {
            return Err(Error::from_reason("HISTORY_INDEX_INVALID_RANGE"));
        }
        let path = history_path(&self.root, &self.session_id);
        let mut file =
            File::open(&path).map_err(|error| physical_index_error(IndexError::Io(error)))?;
        let revision = file
            .metadata()
            .map_err(|error| physical_index_error(IndexError::Io(error)))?;
        let stamp = index_db::stamp(&revision);
        if let Some((total, positions, ends)) = index_db::physical_range_if_fresh(
            &self.root,
            &session_key(&path),
            &revision,
            self.start,
            self.end,
        ) {
            let size: u64 = positions.iter().map(|(start, end)| end - start).sum();
            if size > u64::from(self.byte_budget) {
                return Err(physical_index_error(IndexError::ByteBudget));
            }
            let mut records = Vec::with_capacity(positions.len());
            for (start, end) in positions {
                let mut bytes = vec![0; (end - start) as usize];
                file.seek(SeekFrom::Start(start))
                    .and_then(|_| file.read_exact(&mut bytes))
                    .map_err(|error| physical_index_error(IndexError::Io(error)))?;
                records.push(String::from_utf8_lossy(&bytes).into_owned());
            }
            if !file
                .metadata()
                .ok()
                .is_some_and(|meta| index_db::same_revision(&revision, &meta))
                || !fs::metadata(&path)
                    .ok()
                    .is_some_and(|meta| index_db::same_revision(&revision, &meta))
            {
                return Err(physical_index_error(IndexError::Changed));
            }
            return Ok(HistoryPhysicalPage {
                total,
                records,
                ledger: (stamp.0 <= 9_007_199_254_740_991).then(|| HistoryPhysicalLedger {
                    len: total,
                    bytes: stamp.0 as f64,
                    ends: ends.into_iter().map(|end| end as f64).collect(),
                }),
            });
        }
        let index = {
            let mut reader = BufReader::new(&mut file);
            HistoryIndex::build(&mut reader).map_err(physical_index_error)?
        };
        let records = index
            .read_range(
                &mut file,
                self.start as usize,
                self.end as usize,
                u64::from(self.byte_budget),
            )
            .map_err(physical_index_error)?;
        let ledger = index
            .tail_ledger(&mut file, 64)
            .map_err(physical_index_error)?
            .map(|ledger| -> Result<HistoryPhysicalLedger> {
                if ledger.bytes > 9_007_199_254_740_991 {
                    return Err(Error::from_reason("HISTORY_INDEX_TOO_LARGE"));
                }
                Ok(HistoryPhysicalLedger {
                    len: u32::try_from(ledger.len)
                        .map_err(|_| Error::from_reason("HISTORY_INDEX_TOO_LARGE"))?,
                    bytes: ledger.bytes as f64,
                    ends: ledger.ends.into_iter().map(|end| end as f64).collect(),
                })
            })
            .transpose()?;
        // A same-size atomic replacement may leave the opened descriptor on an
        // old inode. Verify the current pathname too, before returning bytes.
        let mut current =
            File::open(&path).map_err(|_| physical_index_error(IndexError::Changed))?;
        index.verify(&mut current).map_err(physical_index_error)?;
        Ok(HistoryPhysicalPage {
            total: u32::try_from(index.len())
                .map_err(|_| Error::from_reason("HISTORY_INDEX_TOO_LARGE"))?,
            records: records
                .into_iter()
                .map(|line| {
                    String::from_utf8(line).unwrap_or_else(|error| {
                        String::from_utf8_lossy(error.as_bytes()).into_owned()
                    })
                })
                .collect(),
            ledger,
        })
    }

    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

fn probe_error(
    error_type: &str,
    message: String,
    code: &str,
    error: Option<&std::io::Error>,
    syscall: Option<&str>,
    path: Option<&Path>,
) -> HistoryProbeError {
    let info = error.map(multicc_core::node_fs_error::classify);
    HistoryProbeError {
        error_type: error_type.to_string(),
        message,
        code: code.to_string(),
        errno: info.map(|value| value.errno),
        syscall: syscall.map(str::to_string),
        path: path.map(|value| value.to_string_lossy().into_owned()),
        json_source: None,
    }
}

fn corrupt_probe(message: &str) -> HistoryProbeError {
    probe_error(
        "TypeError",
        format!("[session] {message}"),
        "CHAT_HISTORY_CORRUPT",
        None,
        None,
        None,
    )
}

#[napi(object)]
pub struct HistoryWriteError {
    pub error_type: String,
    pub message: String,
    pub code: String,
    pub errno: Option<i32>,
    pub syscall: Option<String>,
    pub path: Option<String>,
    pub dest: Option<String>,
    pub operation: Option<String>,
    pub target: Option<String>,
}

#[napi(object)]
pub struct HistoryRowReplacement {
    pub distance_from_end: u32,
    pub json: String,
}

fn replacement_receipt(encoded: &Encoded) -> Option<Vec<HistoryRowReplacement>> {
    (!encoded.replacements.is_empty()).then(|| {
        encoded
            .replacements
            .iter()
            .map(|(index, json)| HistoryRowReplacement {
                distance_from_end: (encoded.ends.len() - index - 1) as u32,
                json: json.clone(),
            })
            .collect()
    })
}

#[napi(object)]
pub struct HistoryWriteResult {
    pub error: Option<HistoryWriteError>,
    /// 写完后文件总字节数与最后 64 行的绝对行尾偏移：宿主据此登记增量账本，
    /// 下一笔只写尾巴。错误时为 None。
    pub bytes: Option<f64>,
    pub ends: Option<Vec<f64>>,
    pub retained: Option<u32>,
    pub replacements: Option<Vec<HistoryRowReplacement>>,
}

#[napi(object)]
pub struct HistoryAppendResult {
    pub error: Option<HistoryWriteError>,
    /// false = 未写入；conflict 标记现有文件与账本不一致。
    pub appended: bool,
    pub full: bool,
    /// The file exists but no longer has the size of the committed snapshot.
    /// A stale snapshot must never be resent over that file.
    pub conflict: bool,
    pub bytes: Option<f64>,
    pub ends: Option<Vec<f64>>,
    pub retained: Option<u32>,
    pub replacements: Option<Vec<HistoryRowReplacement>>,
}

/// `mkdirSync(dir, { recursive: true, mode: 0o700 })` semantics from the sync
/// path, without a JS anchor: newly created ancestors get the private mode too.
// HistoryWriteError is a `#[napi(object)]` crossing the JS boundary; boxing it
// here would force every caller to unbox and still has to build that shape.
#[allow(clippy::result_large_err)]
fn ensure_private_dir_io(dir: &Path) -> std::result::Result<(), HistoryWriteError> {
    let mut missing = Vec::new();
    let mut probe = Some(dir);
    while let Some(path) = probe {
        if path.exists() {
            break;
        }
        missing.push(path.to_path_buf());
        probe = path.parent();
    }
    fs::create_dir_all(dir)
        .map_err(|error| io_write_error(error, "mkdir", Some(dir), None).reported("mkdir", dir))?;
    for path in missing.iter().rev() {
        set_mode(path, state_file::DIR_MODE).map_err(|error| {
            io_write_error(error, "chmod", Some(path), None).reported("atomic_write", dir)
        })?;
    }
    set_mode(dir, state_file::DIR_MODE).map_err(|error| {
        io_write_error(error, "chmod", Some(dir), None).reported("atomic_write", dir)
    })
}

/// Map a failed `write_bytes_atomic_traced` to the wire error, including the
/// `[state-store] mkdir ...` wrapper exactly like `HistoryWriteJob`.
fn atomic_failure_error(failure: state_file::WriteFailure, target: &Path) -> HistoryWriteError {
    use state_file::WriteStage;
    let (syscall, path, dest) = match failure.stage {
        WriteStage::Mkdir => ("mkdir", Some(failure.path.as_path()), None),
        WriteStage::ChmodDir | WriteStage::ChmodTarget => {
            ("chmod", Some(failure.path.as_path()), None)
        }
        WriteStage::OpenTemporary | WriteStage::OpenDirectory => {
            ("open", Some(failure.path.as_path()), None)
        }
        WriteStage::Write => ("write", None, None),
        WriteStage::Fsync | WriteStage::FsyncDirectory => ("fsync", None, None),
        WriteStage::BeforeRename | WriteStage::Rename => (
            "rename",
            Some(failure.path.as_path()),
            failure.dest.as_deref(),
        ),
    };
    let mut error = io_write_error(failure.error, syscall, path, dest);
    error = error.reported(
        if failure.stage == WriteStage::Mkdir {
            "mkdir"
        } else {
            "atomic_write"
        },
        target,
    );
    if failure.stage == WriteStage::Mkdir {
        error.message = format!(
            "[state-store] mkdir {}: {}",
            failure.path.to_string_lossy(),
            error.message
        );
    }
    error
}

/// Visibility state write, used by the mutation queue so a hide/clear/annotate
/// never lands between an async append's snapshot and its commit.
pub struct VisibilityWriteJob {
    root: PathBuf,
    session_id: String,
    state_json: String,
}

impl Task for VisibilityWriteJob {
    type Output = HistoryWriteResult;
    type JsValue = HistoryWriteResult;

    fn compute(&mut self) -> Result<HistoryWriteResult> {
        let failure = |error| -> Result<HistoryWriteResult> {
            Ok(HistoryWriteResult {
                error: Some(error),
                bytes: None,
                ends: None,
                retained: None,
                replacements: None,
            })
        };
        let target = visibility_path(&self.root, &self.session_id);
        let Some(parent) = target.parent() else {
            return failure(
                write_error(
                    "Error",
                    "history visibility file has no parent".to_string(),
                    None,
                    None,
                    None,
                    None,
                )
                .reported("atomic_write", &target),
            );
        };
        if let Err(error) = ensure_private_dir_io(parent) {
            return failure(error);
        }
        match state_file::write_bytes_atomic_traced(
            &target,
            self.state_json.as_bytes(),
            state_file::FILE_MODE,
            state_file::DIR_MODE,
        ) {
            Ok(()) => Ok(HistoryWriteResult {
                error: None,
                bytes: None,
                ends: None,
                retained: None,
                replacements: None,
            }),
            Err(failure_error) => failure(atomic_failure_error(failure_error, &target)),
        }
    }

    fn resolve(&mut self, _: Env, output: HistoryWriteResult) -> Result<HistoryWriteResult> {
        Ok(output)
    }
}

fn write_error(
    error_type: &str,
    message: String,
    error: Option<&std::io::Error>,
    syscall: Option<&str>,
    path: Option<&Path>,
    dest: Option<&Path>,
) -> HistoryWriteError {
    let info = error.map(multicc_core::node_fs_error::classify);
    HistoryWriteError {
        error_type: error_type.to_string(),
        message,
        code: info
            .map(|value| value.code.to_string())
            .unwrap_or_else(|| "CHAT_HISTORY_WRITE".to_string()),
        errno: info.map(|value| value.errno),
        syscall: syscall.map(str::to_string),
        path: path.map(|value| value.to_string_lossy().into_owned()),
        dest: dest.map(|value| value.to_string_lossy().into_owned()),
        operation: None,
        target: None,
    }
}

impl HistoryWriteError {
    fn reported(mut self, operation: &str, target: &Path) -> Self {
        self.operation = Some(operation.to_string());
        self.target = Some(target.to_string_lossy().into_owned());
        self
    }
}

fn io_write_error(
    error: std::io::Error,
    syscall: &str,
    path: Option<&Path>,
    dest: Option<&Path>,
) -> HistoryWriteError {
    let message = node_fs_error::failure_message(&error, syscall, path, dest);
    write_error("Error", message, Some(&error), Some(syscall), path, dest)
}

#[allow(clippy::result_large_err)]
fn transcript_bytes(
    root: &Path,
    budget: Budget,
    messages_json: &str,
) -> std::result::Result<Encoded, HistoryWriteError> {
    let parsed = json_parse(messages_json).map_err(|error| {
        write_error(
            "SyntaxError",
            format!("Invalid history snapshot: {error}"),
            None,
            None,
            None,
            None,
        )
    })?;
    let SemanticValue::Array(messages) = parsed else {
        return Err(write_error(
            "TypeError",
            "[session] chat history write requires an array".to_string(),
            None,
            None,
            None,
            None,
        ));
    };
    Ok(budget.encode(root, messages))
}

pub struct HistoryWriteJob {
    root: PathBuf,
    session_id: String,
    messages_json: String,
    can_append: bool,
}

// A full-snapshot write must compare the existing prefix, but keeping a second
// whole-file copy can double native peak memory on long transcripts. Continue
// reading after a mismatch so later I/O errors retain their existing behavior.
fn matches_existing_prefix(file: &mut File, snapshot: &[u8]) -> std::io::Result<(u64, bool)> {
    let metadata = file.metadata()?;
    if metadata.is_file() && metadata.len() > snapshot.len() as u64 {
        return Ok((metadata.len(), false));
    }
    let mut buffer = [0_u8; 64 * 1024];
    let mut bytes = 0_u64;
    let mut matches = true;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok((bytes, matches));
        }
        let start = bytes;
        bytes = bytes.checked_add(count as u64).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "history file too large")
        })?;
        if matches {
            matches = usize::try_from(start)
                .ok()
                .zip(usize::try_from(bytes).ok())
                .and_then(|(start, end)| snapshot.get(start..end))
                .is_some_and(|expected| expected == &buffer[..count]);
        }
    }
}

impl Task for HistoryWriteJob {
    type Output = HistoryWriteResult;
    type JsValue = HistoryWriteResult;

    fn compute(&mut self) -> Result<HistoryWriteResult> {
        let failure = |error| -> Result<HistoryWriteResult> {
            Ok(HistoryWriteResult {
                error: Some(error),
                bytes: None,
                ends: None,
                retained: None,
                replacements: None,
            })
        };
        let target = history_path(&self.root, &self.session_id);
        let encoded =
            match transcript_bytes(&self.root, Budget::for_path(&target), &self.messages_json) {
                Ok(parsed) => parsed,
                Err(error) => return failure(error),
            };
        let Encoded {
            bytes,
            ends,
            logical,
            ..
        } = &encoded;
        let (existing_bytes, prefix_matches, target_exists) = match File::open(&target) {
            Ok(mut file) => match matches_existing_prefix(&mut file, bytes) {
                Ok((length, matches)) => (length, matches, true),
                Err(error) => {
                    return failure(
                        io_write_error(error, "read", None, None).reported("atomic_write", &target),
                    )
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (0, false, false),
            Err(error) => {
                return failure(
                    io_write_error(error, "open", Some(&target), None)
                        .reported("atomic_write", &target),
                )
            }
        };
        let written = || HistoryWriteResult {
            error: None,
            bytes: Some(bytes.len() as f64),
            ends: Some(
                ends[ends.len().saturating_sub(64)..]
                    .iter()
                    .map(|end| *end as f64)
                    .collect(),
            ),
            retained: (encoded.dropped > 0).then_some(ends.len() as u32),
            replacements: replacement_receipt(&encoded),
        };
        // A new or empty target has no shared durable prefix. Appending there
        // could expose a partially-created transcript, so use the atomic rewrite.
        if self.can_append && target_exists && existing_bytes > 0 && prefix_matches {
            let suffix = &bytes[existing_bytes as usize..];
            let mut options = OpenOptions::new();
            options.append(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(state_file::FILE_MODE);
            }
            let mut file = match options.open(&target) {
                Ok(file) => file,
                Err(error) => {
                    return failure(
                        io_write_error(error, "open", Some(&target), None)
                            .reported("atomic_write", &target),
                    )
                }
            };
            if !suffix.is_empty() {
                if let Err(error) = file.write_all(suffix) {
                    return failure(
                        io_write_error(error, "write", None, None)
                            .reported("atomic_write", &target),
                    );
                }
            }
            if let Err(error) = file.sync_all() {
                return failure(
                    io_write_error(error, "fsync", None, None).reported("atomic_write", &target),
                );
            }
            update_index_from_snapshot(&self.root, &target, bytes, ends, logical);
            return Ok(written());
        }
        match state_file::write_bytes_atomic_traced(
            &target,
            bytes,
            state_file::FILE_MODE,
            state_file::DIR_MODE,
        ) {
            Ok(()) => {
                update_index_from_snapshot(&self.root, &target, bytes, ends, logical);
                Ok(written())
            }
            Err(failure_error) => failure(atomic_failure_error(failure_error, &target)),
        }
    }

    fn resolve(&mut self, _: Env, output: HistoryWriteResult) -> Result<HistoryWriteResult> {
        Ok(output)
    }
}

/// 尾部增量写：宿主已用恒等前缀比较算出共享前缀，这里只做字节级复核
/// （expected_bytes 必须等于文件现状）后追加尾巴；替换现有尾部时回退原子写。
/// 现存文件尺寸不符时标记冲突；调用方不得用旧快照覆盖它。
pub struct HistoryAppendJob {
    root: PathBuf,
    session_id: String,
    tail_json: String,
    keep_bytes: u64,
    keep_lines: Option<usize>,
    expected_bytes: u64,
}

impl Task for HistoryAppendJob {
    type Output = HistoryAppendResult;
    type JsValue = HistoryAppendResult;

    fn compute(&mut self) -> Result<HistoryAppendResult> {
        let failure = |error| -> Result<HistoryAppendResult> {
            Ok(HistoryAppendResult {
                error: Some(error),
                appended: false,
                full: false,
                retained: None,
                replacements: None,
                conflict: false,
                bytes: None,
                ends: None,
            })
        };
        let refused = || -> Result<HistoryAppendResult> {
            Ok(HistoryAppendResult {
                error: None,
                appended: false,
                full: false,
                retained: None,
                replacements: None,
                conflict: false,
                bytes: None,
                ends: None,
            })
        };
        let conflict = || -> Result<HistoryAppendResult> {
            Ok(HistoryAppendResult {
                error: None,
                appended: false,
                full: false,
                retained: None,
                replacements: None,
                conflict: true,
                bytes: None,
                ends: None,
            })
        };
        let target = history_path(&self.root, &self.session_id);
        let budget = Budget::for_path(&target);
        let mut tail = match transcript_bytes(&self.root, budget, &self.tail_json) {
            Ok(parsed) => parsed,
            Err(error) => return failure(error),
        };
        let appended = |encoded: &Encoded,
                        full: bool,
                        previous: Option<&fs::Metadata>|
         -> Result<HistoryAppendResult> {
            let base = if full { 0 } else { self.keep_bytes };
            if full || previous.is_none() {
                update_index_from_snapshot(
                    &self.root,
                    &target,
                    &encoded.bytes,
                    &encoded.ends,
                    &encoded.logical,
                );
            } else if budget.aux {
                index_db::remove_session(&self.root, AUX_SESSION);
            } else if let Some((file_bytes, mtime)) = index_db::path_stamp(&target) {
                let mut rows = index_db::rows_from_encoded(&encoded.bytes, &encoded.ends, base);
                for (row, size) in rows.iter_mut().zip(&encoded.logical) {
                    row.bytes = *size;
                }
                let _ = index_db::append_session(
                    &self.root,
                    &session_key(&target),
                    previous.expect("existing transcript"),
                    base,
                    file_bytes,
                    mtime,
                    &rows,
                    &target,
                );
            }
            let ends = if full {
                &encoded.ends[encoded.ends.len().saturating_sub(64)..]
            } else {
                &encoded.ends
            };
            Ok(HistoryAppendResult {
                error: None,
                appended: true,
                conflict: false,
                full,
                retained: full.then_some(encoded.ends.len() as u32),
                replacements: replacement_receipt(encoded),
                bytes: Some((base + encoded.bytes.len() as u64) as f64),
                ends: Some(ends.iter().map(|end| (base + end) as f64).collect()),
            })
        };
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(state_file::FILE_MODE);
        }
        let mut file = match options.open(&target) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // 还没有转写文件：只有零起点的尾部可以按原子写新建，
                // 与整份写对新文件的策略一致。
                if self.expected_bytes != 0 || self.keep_bytes != 0 {
                    return refused();
                }
                return match state_file::write_bytes_atomic_traced(
                    &target,
                    &tail.bytes,
                    state_file::FILE_MODE,
                    state_file::DIR_MODE,
                ) {
                    Ok(()) => appended(&tail, tail.dropped > 0, None),
                    Err(failure_error) => failure(atomic_failure_error(failure_error, &target)),
                };
            }
            Err(error) => {
                return failure(
                    io_write_error(error, "open", Some(&target), None)
                        .reported("atomic_write", &target),
                )
            }
        };
        let metadata = match file.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                return failure(
                    io_write_error(error, "stat", Some(&target), None)
                        .reported("atomic_write", &target),
                )
            }
        };
        let len = metadata.len();
        if len != self.expected_bytes || self.keep_bytes > len {
            return conflict();
        }
        let retained =
            match budget.compact_existing(&mut file, self.keep_bytes, self.keep_lines, &mut tail) {
                Ok(retained) => retained,
                Err(error) => {
                    return failure(
                        io_write_error(error, "read", Some(&target), None)
                            .reported("atomic_write", &target),
                    )
                }
            };
        if let Some(retained) = retained {
            let stamp = index_db::stamp(&metadata);
            let mut retained = retained;
            if let Some(kept) = self.keep_lines {
                if let Some(sizes) =
                    index_db::sizes_if_fresh(&self.root, &session_key(&target), stamp.0, stamp.1)
                {
                    let count = retained.ends.len().saturating_sub(tail.ends.len());
                    if let Some(sizes) = kept
                        .checked_sub(count)
                        .and_then(|start| sizes.get(start..kept))
                    {
                        retained.logical.extend_from_slice(sizes);
                        retained.logical.extend_from_slice(&tail.logical);
                    }
                }
            }
            let result = state_file::write_bytes_atomic_traced_before_rename(
                &target,
                &retained.bytes,
                state_file::FILE_MODE,
                state_file::DIR_MODE,
                || {
                    if fs::metadata(&target)
                        .ok()
                        .is_some_and(|current| index_db::same_revision(&metadata, &current))
                    {
                        Ok(())
                    } else {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::WouldBlock,
                            "history changed",
                        ))
                    }
                },
            );
            return match result {
                Ok(()) => appended(&retained, true, Some(&metadata)),
                Err(error) if error.error.kind() == std::io::ErrorKind::WouldBlock => conflict(),
                Err(error) => failure(atomic_failure_error(error, &target)),
            };
        }
        if self.keep_bytes < len {
            // Clone extents and replace the tail in the private sibling, then
            // publish by rename. A filesystem without clone support falls
            // back to the existing full atomic snapshot.
            return match state_file::replace_tail_cow(
                &file,
                &target,
                self.expected_bytes,
                self.keep_bytes,
                &tail.bytes,
            ) {
                Ok(true) => appended(&tail, false, Some(&metadata)),
                Ok(false) => refused(),
                Err(error) => failure(atomic_failure_error(error, &target)),
            };
        }
        if let Err(error) = file.seek(SeekFrom::Start(self.keep_bytes)) {
            return failure(
                io_write_error(error, "seek", Some(&target), None)
                    .reported("atomic_write", &target),
            );
        }
        if !tail.bytes.is_empty() {
            if let Err(error) = file.write_all(&tail.bytes) {
                return failure(
                    io_write_error(error, "write", None, None).reported("atomic_write", &target),
                );
            }
        }
        if let Err(error) = file.sync_all() {
            return failure(
                io_write_error(error, "fsync", None, None).reported("atomic_write", &target),
            );
        }
        appended(&tail, false, Some(&metadata))
    }

    fn resolve(&mut self, _: Env, output: HistoryAppendResult) -> Result<HistoryAppendResult> {
        Ok(output)
    }
}

fn io_probe(error: std::io::Error, syscall: &str, path: Option<&Path>) -> HistoryProbeError {
    let info = multicc_core::node_fs_error::classify(&error);
    let message = match path {
        Some(path) => format!(
            "{}: {}, {} '{}'",
            info.code,
            info.description,
            syscall,
            path.display()
        ),
        None => format!("{}: {}, {}", info.code, info.description, syscall),
    };
    probe_error(
        "Error",
        message,
        info.code,
        Some(&error),
        Some(syscall),
        path,
    )
}

fn probe_value(value: &SemanticValue, delivery_id: &str) -> Option<bool> {
    let SemanticValue::Object(entries) = value else {
        return None;
    };
    let matches = |key: &str| {
        entries
            .iter()
            .find(|(name, _)| name.as_str_lossy() == key)
            .is_some_and(|(_, value)| {
                matches!(
                    value,
                    SemanticValue::String(text) if text.as_str_lossy() == delivery_id
                )
            })
    };
    Some(matches("deliveryId") || matches("clientMsgId"))
}

// HistoryProbeError is a `#[napi(object)]` crossing the JS boundary; boxing it
// here would force every caller to unbox and still has to build that shape.
#[allow(clippy::result_large_err)]
fn probe_transcript(body: &str, delivery_id: &str) -> std::result::Result<bool, HistoryProbeError> {
    let body = body.strip_prefix('\u{feff}').unwrap_or(body);
    let Some(first) = body.chars().find(|ch| !is_js_whitespace_char(*ch)) else {
        return Err(corrupt_probe("chat history file is empty"));
    };
    if first == '[' {
        let SemanticValue::Array(values) = json_parse(body).map_err(|_| {
            let mut error = probe_error("SyntaxError", String::new(), "", None, None, None);
            error.json_source = Some(body.to_string());
            error
        })?
        else {
            return Err(corrupt_probe("chat history file must contain an array"));
        };
        return Ok(values
            .iter()
            .any(|value| probe_value(value, delivery_id) == Some(true)));
    }
    let complete = body.ends_with('\n');
    let mut lines: Vec<&str> = body.split('\n').collect();
    if complete {
        lines.pop();
    }
    let line_count = lines.len();
    let mut parsed_count = 0usize;
    let mut found = false;
    for (index, line) in lines.into_iter().enumerate() {
        if line.chars().all(is_js_whitespace_char) {
            continue;
        }
        let torn = !complete && index + 1 == line_count && parsed_count > 0;
        let value = match json_parse(line) {
            Ok(value) => value,
            Err(_) if torn => break,
            Err(_) => {
                return Err(corrupt_probe(&format!(
                    "chat history line {} is not valid JSON",
                    index + 1
                )))
            }
        };
        if !matches!(value, SemanticValue::Object(_)) {
            if torn {
                break;
            }
            return Err(corrupt_probe(&format!(
                "chat history line {} is not a message object",
                index + 1
            )));
        }
        parsed_count += 1;
        found |= probe_value(&value, delivery_id) == Some(true);
    }
    Ok(found)
}

// Same napi-boundary error type as `probe_transcript`; see the note there.
#[allow(clippy::result_large_err)]
fn probe_legacy_array(
    reader: &mut BufReader<File>,
    delivery_id: &str,
) -> std::result::Result<bool, HistoryProbeError> {
    let mut found = false;
    match scan_legacy_records(
        reader,
        |line| multicc_core::js::json_project_object(line, &["deliveryId", "clientMsgId"]),
        |_, value| {
            found |= probe_value(&value, delivery_id) == Some(true);
            Ok::<(), LegacyError<std::convert::Infallible>>(())
        },
    ) {
        Ok(()) => Ok(found),
        Err(LegacyError::Io(error)) => Err(io_probe(error, "read", None)),
        Err(LegacyError::Callback(never)) => match never {},
        Err(LegacyError::TooLarge) => Err(probe_error(
            "Error",
            "[session] legacy history record exceeds the read budget".to_string(),
            "CHAT_HISTORY_RECORD_TOO_LARGE",
            None,
            None,
            None,
        )),
        Err(LegacyError::Invalid) => {
            reader
                .seek(SeekFrom::Start(0))
                .map_err(|error| io_probe(error, "read", None))?;
            let mut bytes = Vec::new();
            reader
                .take(1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| io_probe(error, "read", None))?;
            if bytes.len() > 1024 * 1024 {
                return Err(probe_error(
                    "SyntaxError",
                    "[session] legacy history is not valid JSON".to_string(),
                    "CHAT_HISTORY_CORRUPT",
                    None,
                    None,
                    None,
                ));
            }
            probe_transcript(&String::from_utf8_lossy(&bytes), delivery_id)
        }
    }
}

// JSONL is scanned one record at a time. A match is only returned after the
// entire file has been validated: a later corrupt record must not become a
// false durable-delivery proof. Legacy arrays are scanned one value at a time.
#[allow(clippy::result_large_err)]
fn probe_file(file: File, delivery_id: &str) -> std::result::Result<bool, HistoryProbeError> {
    let mut reader = BufReader::new(file);
    if starts_with_array(&mut reader).map_err(|error| io_probe(error, "read", None))? {
        return probe_legacy_array(&mut reader, delivery_id);
    }
    let mut found = false;
    let result = scan_json_lines(
        &mut reader,
        false,
        Some(multicc_core::chat_history_index::MAX_INDEX_RECORD_BYTES),
        |line| {
            Ok::<_, std::convert::Infallible>(
                match multicc_core::js::json_project_object(line, &["deliveryId", "clientMsgId"]) {
                    Ok(value @ SemanticValue::Object(_)) => {
                        found |= probe_value(&value, delivery_id) == Some(true);
                        Row::Accepted
                    }
                    Ok(_) => Row::InvalidObject,
                    Err(_) => Row::InvalidJson,
                },
            )
        },
    );
    match result {
        Ok(()) => Ok(found),
        Err(LineError::Io(error)) => Err(io_probe(error, "read", None)),
        Err(LineError::Callback(never)) => match never {},
        Err(LineError::TooLarge) => Err(probe_error(
            "Error",
            "[session] history record exceeds the read budget".to_string(),
            "CHAT_HISTORY_RECORD_TOO_LARGE",
            None,
            None,
            None,
        )),
        Err(error) => Err(corrupt_probe(
            &error.corruption_message().expect("corruption"),
        )),
    }
}

impl Task for DeliveryProbeJob {
    type Output = HistoryProbeResult;
    type JsValue = HistoryProbeResult;

    fn compute(&mut self) -> Result<HistoryProbeResult> {
        let path = history_path(&self.root, &self.session_id);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(HistoryProbeResult {
                    found: false,
                    error: None,
                })
            }
            Err(error) => {
                return Ok(HistoryProbeResult {
                    found: false,
                    error: Some(io_probe(error, "open", Some(&path))),
                })
            }
        };
        match probe_file(file, &self.delivery_id) {
            Ok(found) => Ok(HistoryProbeResult { found, error: None }),
            Err(error) => Ok(HistoryProbeResult {
                found: false,
                error: Some(error),
            }),
        }
    }

    fn resolve(&mut self, _: Env, output: HistoryProbeResult) -> Result<HistoryProbeResult> {
        Ok(output)
    }
}

const DEFAULT_WRITTEN_MAX_ENTRIES: usize = 32;
const DEFAULT_WRITTEN_MAX_BYTES: u64 = 64 * 1024 * 1024;

fn configured_written_limit(value: L<'_>, env_key: &str, default: u64) -> Result<u64> {
    if !value.nullish()? {
        if let Some(n) = value.number_value()? {
            if n.is_finite() && n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&n) {
                return Ok(n as u64);
            }
        }
    }
    if let Some(parsed) = std::env::var(env_key)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|&n| n >= 1)
    {
        return Ok(parsed);
    }
    Ok(default)
}

#[derive(Clone)]
struct Written {
    messages: Value,
    line_ends: Vec<f64>,
    size: f64,
    bytes: u64,
    last_used: u64,
}
#[napi]
pub struct RustChatHistoryRepository {
    values: Values,
    written: RefCell<HashMap<PathBuf, Written>>,
    written_bytes: Cell<u64>,
    written_tick: Cell<u64>,
    max_written_entries: usize,
    max_written_bytes: u64,
    can_append: bool,
    root: PathBuf,
}
struct Repository<'a> {
    owner: &'a RustChatHistoryRepository,
    env: &'a Env,
    anchor: L<'a>,
}
impl<'a> Repository<'a> {
    fn throw_io(
        &self,
        error: std::io::Error,
        syscall: &str,
        path: Option<&Path>,
        dest: Option<&Path>,
    ) -> Error {
        node_fs_error::throw(self.anchor, &error, syscall, path, dest)
    }
    fn path_for(&self, session: L<'a>, visibility: bool) -> Result<PathBuf> {
        let safe = safe_name(session)?;
        let safe = safe
            .string()?
            .ok_or_else(|| Error::from_reason("history repository session name is not a string"))?
            .to_string_lossy();
        let name = format!("{safe}.json");
        Ok(if visibility {
            self.owner.root.join(".views").join(name)
        } else {
            self.owner.root.join(name)
        })
    }
    fn file(&self, session: L<'a>, visibility: bool) -> Result<L<'a>> {
        let path = self.path_for(session, visibility)?;
        text(self.anchor, &path.to_string_lossy())
    }
    fn ensure_private_dir(&self, dir: &Path) -> Result<()> {
        // Node 的 `mkdirSync(dir, { recursive: true, mode: 0o700 })` 会把 mode
        // 应用到它新建的每一级父目录；`create_dir_all` 只用默认权限建父目录，
        // 所以这里补上新建祖先目录的 chmod（历史根可能由写视图时隐式创建）。
        let mut missing = Vec::new();
        let mut probe = Some(dir);
        while let Some(path) = probe {
            if path.exists() {
                break;
            }
            missing.push(path.to_path_buf());
            probe = path.parent();
        }
        fs::create_dir_all(dir).map_err(|error| self.throw_io(error, "mkdir", Some(dir), None))?;
        for path in missing.iter().rev() {
            set_mode(path, state_file::DIR_MODE)
                .map_err(|error| self.throw_io(error, "chmod", Some(path), None))?;
        }
        set_mode(dir, state_file::DIR_MODE)
            .map_err(|error| self.throw_io(error, "chmod", Some(dir), None))?;
        Ok(())
    }
    fn ensure_root(&self) -> Result<()> {
        self.ensure_private_dir(&self.owner.root)
    }
    /// Split a failed atomic write into the value to throw, the value the host
    /// failure reporter receives, and the reporter's `operation` label. For a
    /// mkdir failure the store reports the raw fs error but throws the
    /// `[state-store] mkdir ...` wrapper, exactly like `writeTextAtomic`; for
    /// the rename/write/fsync steps reporter and thrown error are the same
    /// object.
    fn write_failure_values(
        &self,
        failure: &state_file::WriteFailure,
    ) -> Result<(L<'a>, L<'a>, &'static str)> {
        node_fs_error::atomic_write_failure(self.anchor, failure)
    }
    /// Best-effort host report. The metric/logger live in Node
    /// (`stateStore.setFailureReporter`), so Rust calls the port with the exact
    /// error it is about to throw. A throwing reporter must not replace that
    /// error, hence the JS try/catch boundary.
    fn report_failure(&self, error: L<'a>, operation: &str, target: &Path) {
        let outcome = self.anchor.catch(|| {
            let reporter = self.anchor.get(c"ports")?.get(c"reportFailure")?;
            if reporter.kind()? != sys::ValueType::napi_function {
                return self.anchor.from_value(&J::Undefined);
            }
            let meta = self.anchor.from_value(&J::object(vec![
                ("operation", J::string(operation)),
                ("target", J::string(&target.to_string_lossy())),
            ]))?;
            reporter.call_plain(&[error, meta])
        });
        let _ = outcome;
    }
    fn write_atomic(&self, target: &Path, bytes: &[u8]) -> Result<()> {
        match state_file::write_bytes_atomic_traced(
            target,
            bytes,
            state_file::FILE_MODE,
            state_file::DIR_MODE,
        ) {
            Ok(()) => Ok(()),
            Err(failure) => {
                let (thrown, reported, operation) = self.write_failure_values(&failure)?;
                self.report_failure(reported, operation, target);
                Err(thrown.throw_error())
            }
        }
    }
    fn read_text(&self, path: &Path) -> Result<String> {
        // Node's readFileSync opens first and only then fails EISDIR on read,
        // and its `read` errors carry no `path` property.
        let mut file =
            File::open(path).map_err(|error| self.throw_io(error, "open", Some(path), None))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| self.throw_io(error, "read", None, None))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    fn next_written_tick(&self) -> u64 {
        let next = self.owner.written_tick.get().wrapping_add(1);
        self.owner.written_tick.set(next);
        next
    }
    fn forget(&self, file: &Path) -> Result<()> {
        if let Some(old) = self.owner.written.borrow_mut().remove(file) {
            let total = self.owner.written_bytes.get().saturating_sub(old.bytes);
            self.owner.written_bytes.set(total);
        }
        Ok(())
    }
    fn evict_written_if_needed(&self, keep: &Path) {
        let mut written = self.owner.written.borrow_mut();
        while written.len() > self.owner.max_written_entries
            || self.owner.written_bytes.get() > self.owner.max_written_bytes
        {
            let victim = written
                .iter()
                .filter(|(path, _)| path.as_path() != keep)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(path, _)| path.clone());
            let Some(victim) = victim else {
                break;
            };
            if let Some(removed) = written.remove(&victim) {
                let total = self.owner.written_bytes.get().saturating_sub(removed.bytes);
                self.owner.written_bytes.set(total);
            }
        }
    }
    fn record(
        &self,
        file: &Path,
        messages: L<'a>,
        line_ends: Vec<f64>,
        transformed: bool,
    ) -> Result<()> {
        if session_key(file) == AUX_SESSION {
            index_db::remove_session(&self.owner.root, AUX_SESSION);
        } else if let Some((file_bytes, mtime)) = index_db::path_stamp(file) {
            let rows = index_db::rows_from_f64_ends(&line_ends, 0, file_bytes);
            let _ = index_db::replace_session(
                &self.owner.root,
                &session_key(file),
                file_bytes,
                mtime,
                &rows,
            );
        }
        if transformed {
            return self.forget(file);
        }
        // slice 在 IO 成功之后调用，与旧实现相同；允许迭代器重入。
        let snapshot = method(messages, c"slice", &[])?;
        let messages = self.owner.values.capture(self.env, snapshot)?;
        let size = line_ends.last().copied().unwrap_or(0.0);
        let bytes = if size.is_finite() && size > 0.0 {
            size as u64
        } else {
            1
        };
        let last_used = self.next_written_tick();
        {
            let mut written = self.owner.written.borrow_mut();
            let prev_bytes = written.get(file).map(|entry| entry.bytes).unwrap_or(0);
            written.insert(
                file.to_path_buf(),
                Written {
                    messages,
                    line_ends,
                    size,
                    bytes,
                    last_used,
                },
            );
            let total = self
                .owner
                .written_bytes
                .get()
                .saturating_sub(prev_bytes)
                .saturating_add(bytes);
            self.owner.written_bytes.set(total);
        }
        self.evict_written_if_needed(file);
        Ok(())
    }
    fn serialize(
        &self,
        value: L<'a>,
        out: &mut Vec<u8>,
        offset: &mut f64,
        ends: &mut Vec<f64>,
    ) -> Result<()> {
        let serialized = json(value, c"stringify")?;
        // 模板字符串允许 stringify(undefined) 产生 "undefined\n"；保留旧行为。
        // 字节由 Rust 一次性编码：lone surrogate 变成 U+FFFD，与 Buffer.from 相同。
        let line = method(
            text(value, "")?,
            c"concat",
            &[serialized, text(value, "\n")?],
        )?;
        let line = line
            .string()?
            .ok_or_else(|| Error::from_reason("history line serialization is not a string"))?;
        let bytes = line.utf8_lossy_bytes();
        out.extend_from_slice(&bytes);
        *offset += bytes.len() as f64;
        ends.push(*offset);
        Ok(())
    }
    fn full_rewrite(&self, file: &Path, messages: L<'a>, budget: Budget) -> Result<bool> {
        let mut bytes = Vec::new();
        let mut ends = vec![];
        let mut offset = 0.0;
        messages.for_each(|message| self.serialize(message, &mut bytes, &mut offset, &mut ends))?;
        let encoded = budget.bound_sync(&self.owner.root, &bytes, ends.len());
        let transformed = encoded.dropped > 0 || !encoded.replacements.is_empty();
        self.ensure_root()?;
        self.write_atomic(file, &encoded.bytes)?;
        self.record(
            file,
            messages,
            encoded.ends.into_iter().map(|end| end as f64).collect(),
            transformed,
        )?;
        Ok(transformed)
    }
    fn truncate_to(&self, path: &Path, offset: f64) -> Result<()> {
        if !offset.is_finite() || offset.fract() != 0.0 || offset < 0.0 {
            return Err(range_error(self.anchor, offset)?);
        }
        let file = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|error| self.throw_io(error, "open", Some(path), None))?;
        file.set_len(offset as u64)
            .map_err(|error| self.throw_io(error, "ftruncate", None, None))?;
        Ok(())
    }
    fn append_at(&self, path: &Path, offset: Option<f64>, bytes: &[u8]) -> Result<()> {
        if let Some(offset) = offset {
            self.truncate_to(path, offset)?;
        }
        let mut options = OpenOptions::new();
        options.append(true).create(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(state_file::FILE_MODE);
        }
        let mut file = options
            .open(path)
            .map_err(|error| self.throw_io(error, "open", Some(path), None))?;
        file.write_all(bytes)
            .map_err(|error| self.throw_io(error, "write", None, None))?;
        // Match the durability of the atomic rewrite; a filesystem that
        // rejects fsync must not fail the append.
        let _ = file.sync_all();
        Ok(())
    }
    fn incremental(&self, file: &Path, messages: L<'a>, budget: Budget) -> Result<bool> {
        let state = {
            let mut written = self.owner.written.borrow_mut();
            if let Some(entry) = written.get_mut(file) {
                entry.last_used = self.next_written_tick();
                Some(entry.clone())
            } else {
                None
            }
        };
        let Some(state) = state else {
            return Ok(false);
        };
        let actual = match fs::metadata(file) {
            Ok(metadata) => metadata.len() as f64,
            Err(_) => return Ok(false),
        };
        if actual != state.size {
            return Ok(false);
        }
        let previous = self
            .owner
            .values
            .read(self.env, self.anchor, &state.messages)?;
        let limit = length(previous)?.min(length(messages)?);
        let mut keep = 0;
        while keep < limit
            && previous
                .element(keep as u32)?
                .equals(messages.element(keep as u32)?)?
        {
            keep += 1;
        }
        if keep == 0 && length(messages)? != 0 {
            return Ok(false);
        }
        if keep == length(messages)? && keep < length(previous)? {
            return Ok(false);
        }
        // 自定义迭代器可能使记录的行数短于数组长度；旧 JS 会得到 undefined/NaN。
        let offset = if keep == 0 {
            Some(0.0)
        } else {
            state.line_ends.get(keep - 1).copied()
        };
        let truncate = if keep == length(previous)? {
            None
        } else {
            offset
        };
        let mut ends = state.line_ends[..keep.min(state.line_ends.len())].to_vec();
        let mut bytes = Vec::new();
        let mut offset = offset.unwrap_or(f64::NAN);
        let mut index = keep;
        while index < length(messages)? {
            self.serialize(
                messages.element(index as u32)?,
                &mut bytes,
                &mut offset,
                &mut ends,
            )?;
            index += 1;
        }
        if offset > budget.bytes as f64 || ends.len() > budget.rows {
            return Ok(false);
        }
        if !bytes.is_empty() || truncate.is_some() {
            let bounded =
                budget.bound_sync(&self.owner.root, &bytes, ends.len().saturating_sub(keep));
            if !bounded.replacements.is_empty() || bounded.dropped > 0 {
                return Ok(false);
            }
            self.append_at(file, truncate, &bytes)?;
        }
        self.record(file, messages, ends, false)?;
        Ok(true)
    }
    fn write(&self, session: L<'a>, messages: L<'a>) -> Result<bool> {
        if !messages.is_array()? {
            return Err(messages.type_error("[session] chat history write requires an array"));
        }
        let file = self.path_for(session, false)?;
        let budget = Budget::for_path(&file);
        let result = (|| {
            if self.owner.can_append && self.incremental(&file, messages, budget)? {
                return Ok(false);
            }
            self.full_rewrite(&file, messages, budget)
        })();
        if let Err(error) = result {
            let error = caught(self.anchor, error)?;
            self.forget(&file)?;
            return Err(error.throw_error());
        }
        result
    }
    // Results are rooted in `messages`; all transient N-API handles disappear
    // after each row instead of retaining a second full transcript in V8.
    fn hide_bytes(&self, message: L<'a>, bytes: u64) -> Result<()> {
        let object = self.anchor.global()?.get(c"Object")?;
        let descriptor = self.anchor.from_value(&J::object(vec![
            ("value", J::Number(bytes as f64)),
            ("enumerable", J::Bool(false)),
            ("configurable", J::Bool(true)),
        ]))?;
        object.get(c"defineProperty")?.call(
            object,
            &[
                message,
                text(self.anchor, "__multiccHistoryBytes")?,
                descriptor,
            ],
        )?;
        Ok(())
    }
    fn parse_row(
        &self,
        messages: L<'a>,
        line: &str,
        object_only: bool,
        canonicalize: bool,
        size: Option<u64>,
    ) -> Result<Row> {
        let mut scope = std::ptr::null_mut();
        napi::check_status!(unsafe { sys::napi_open_handle_scope(self.anchor.env(), &mut scope) })?;
        let parsed = (|| -> Result<Row> {
            // Rows whose large fields were externalized carry `$blob`
            // references. Expand them through the core parser so callers keep
            // receiving the original `tools` / `contextTrace` shape.
            let from_blob = chat_history_blob::row_has_blob_text(line);
            let mut value = if from_blob {
                match json_parse(line) {
                    Ok(mut semantic) => {
                        chat_history_blob::expand_row(&self.owner.root, &mut semantic);
                        self.anchor.from_value(&semantic)?
                    }
                    Err(_) => return Ok(Row::InvalidJson),
                }
            } else {
                match self
                    .anchor
                    .catch(|| json(text(self.anchor, line)?, c"parse"))?
                {
                    Some(value) => value,
                    None => return Ok(Row::InvalidJson),
                }
            };
            if object_only
                && (!value.truthy()?
                    || value.kind()? != sys::ValueType::napi_object
                    || value.is_array()?)
            {
                return Ok(Row::InvalidObject);
            }
            if canonicalize && !from_blob {
                value = json(json(value, c"stringify")?, c"parse")?;
            }
            if let Some(size) = size {
                // Hide the ledger size from `JSON.stringify` and `Object.keys`:
                // it is a display-budget hint, not part of the message wire shape.
                self.hide_bytes(value, size)?;
            }
            method(messages, c"push", &[value])?;
            Ok(Row::Accepted)
        })();
        napi::check_status!(unsafe { sys::napi_close_handle_scope(self.anchor.env(), scope) })?;
        parsed
    }
    fn read_strict(&self, session: L<'a>, allow_empty: bool, canonicalize: bool) -> Result<L<'a>> {
        let path = self.path_for(session, false)?;
        let file =
            File::open(&path).map_err(|error| self.throw_io(error, "open", Some(&path), None))?;
        // The ledger only applies when it was stamped for this exact file.
        let sizes = file
            .metadata()
            .ok()
            .map(|metadata| index_db::stamp(&metadata))
            .and_then(|(file_bytes, mtime)| {
                index_db::sizes_if_fresh(&self.owner.root, &session_key(&path), file_bytes, mtime)
            });
        let mut reader = BufReader::new(file);
        if starts_with_array(&mut reader)
            .map_err(|error| self.throw_io(error, "read", None, None))?
        {
            let messages = array(self.anchor)?;
            match scan_legacy_array(&mut reader, |source, _| {
                match self
                    .parse_row(messages, source, false, canonicalize, None)
                    .map_err(LegacyError::Callback)?
                {
                    Row::Accepted => Ok(()),
                    _ => Err(LegacyError::Invalid),
                }
            }) {
                Ok(()) => return Ok(messages),
                Err(LegacyError::Io(error)) => return Err(self.throw_io(error, "read", None, None)),
                Err(LegacyError::Callback(error)) => return Err(error),
                // Preserve exact JS syntax errors and unusually large legacy
                // records through the existing full parser; never discard them.
                Err(LegacyError::Invalid | LegacyError::TooLarge) => {
                    reader
                        .seek(SeekFrom::Start(0))
                        .map_err(|error| self.throw_io(error, "read", None, None))?;
                    let mut bytes = Vec::new();
                    reader
                        .read_to_end(&mut bytes)
                        .map_err(|error| self.throw_io(error, "read", None, None))?;
                    let parsed =
                        parse_transcript(text(self.anchor, &String::from_utf8_lossy(&bytes))?)?;
                    return if canonicalize {
                        json(json(parsed, c"stringify")?, c"parse")
                    } else {
                        Ok(parsed)
                    };
                }
            }
        }
        let messages = array(self.anchor)?;
        let mut row_index = 0usize;
        match scan_json_lines(&mut reader, allow_empty, None, |line| {
            let size = sizes
                .as_ref()
                .and_then(|sizes| sizes.get(row_index).copied());
            let row = self.parse_row(messages, line, true, canonicalize, size)?;
            if matches!(row, Row::Accepted) {
                row_index += 1;
            }
            Ok(row)
        }) {
            Ok(()) => Ok(messages),
            Err(LineError::Io(error)) => Err(self.throw_io(error, "read", None, None)),
            Err(LineError::Callback(error)) => Err(error),
            Err(error) => Err(corrupt(
                self.anchor,
                &error
                    .corruption_message()
                    .expect("unbounded scan corruption"),
            )?),
        }
    }
    fn read_visibility(&self, session: L<'a>) -> Result<L<'a>> {
        let path = self.path_for(session, true)?;
        let state = (|| {
            let body = self.read_text(&path)?;
            json(text(self.anchor, &body)?, c"parse")
        })();
        let state = match state {
            Ok(state) => state,
            Err(error) => {
                let error = caught(self.anchor, error)?;
                if missing(error, false)? {
                    return session.from_value(&J::Null);
                }
                return Err(error.throw_error());
            }
        };
        let mut valid = state.optional(c"version")?.is_number(1.0)?;
        if valid {
            valid = state.get(c"hiddenIds")?.is_array()?;
        }
        if valid {
            let ids = state.get(c"hiddenIds")?;
            for i in 0..length(ids)? {
                if ids.element(i as u32)?.kind()? != sys::ValueType::napi_string {
                    valid = false;
                    break;
                }
            }
        }
        if !valid {
            return Err(corrupt(session, "invalid chat visibility state")?);
        }
        Ok(state)
    }
    fn write_visibility(&self, session: L<'a>, state: L<'a>) -> Result<()> {
        // 旧实现对 visibilityFileFor 调用了两次（dirname 与写入目标）。
        let dir = self.path_for(session, true)?;
        let parent = dir
            .parent()
            .ok_or_else(|| Error::from_reason("history visibility file has no parent"))?;
        self.ensure_private_dir(parent)?;
        let target = self.path_for(session, true)?;
        // `atomicWriteText` 会先 String(value)：JSON.stringify 返回 undefined
        // 时旧实现把 "undefined" 写进文件，这里保持同样的字节。
        let serialized = json(state, c"stringify")?;
        let body = state.global()?.get(c"String")?.call_plain(&[serialized])?;
        let body = body.string()?.ok_or_else(|| {
            Error::from_reason("history visibility serialization is not a string")
        })?;
        self.write_atomic(&target, &body.utf8_lossy_bytes())?;
        Ok(())
    }
    fn unlink(&self, path: &Path) -> Result<()> {
        fs::remove_file(path).map_err(|error| self.throw_io(error, "unlink", Some(path), None))
    }
    fn delete(&self, session: L<'a>) -> Result<bool> {
        let file = self.path_for(session, false)?;
        self.forget(&file)?;
        index_db::remove_session(&self.owner.root, &session_key(&file));
        if let Err(error) = self.unlink(&file) {
            let error = caught(self.anchor, error)?;
            if missing(error, false)? {
                return Ok(false);
            }
            return Err(error.throw_error());
        }
        // 内层 catch：视图路径转换失败与 unlink 的 ENOENT 同属一次忽略。
        let visibility = (|| {
            let file = self.path_for(session, true)?;
            self.unlink(&file)
        })();
        if let Err(error) = visibility {
            let error = caught(self.anchor, error)?;
            if !missing(error, false)? {
                return Err(error.throw_error());
            }
        }
        Ok(true)
    }
    fn rename_session(&self, from: L<'a>, to: L<'a>) -> Result<bool> {
        let source = self.path_for(from, false)?;
        let target = self.path_for(to, false)?;
        if !source.exists() || target.exists() {
            return Ok(false);
        }
        self.ensure_root()?;
        self.forget(&source)?;
        self.forget(&target)?;
        let visibility = self.read_visibility(from)?;
        if visibility.truthy()? {
            self.write_visibility(to, visibility)?;
        }
        fs::rename(&source, &target).map_err(|error| {
            node_fs_error::throw(self.anchor, &error, "rename", Some(&source), Some(&target))
        })?;
        if visibility.truthy()? {
            let file = self.path_for(from, true)?;
            self.unlink(&file)?;
        }
        set_mode(&target, state_file::FILE_MODE)
            .map_err(|error| self.throw_io(error, "chmod", Some(&target), None))?;
        index_db::rename_session(
            &self.owner.root,
            &session_key(&source),
            &session_key(&target),
        );
        Ok(true)
    }
    fn delivery(&self, session: L<'a>, delivery: L<'a>) -> Result<bool> {
        if !delivery.truthy()? {
            return Ok(false);
        }
        let messages = match self.read_strict(session, false, false) {
            Ok(messages) => messages,
            Err(error) => {
                let error = caught(self.anchor, error)?;
                if missing(error, true)? {
                    return Ok(false);
                }
                return Err(error.throw_error());
            }
        };
        for i in 0..length(messages)? {
            let message = messages.element(i as u32)?;
            if message.truthy()?
                && (message.get(c"deliveryId")?.equals(delivery)?
                    || message.get(c"clientMsgId")?.equals(delivery)?)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn list(&self) -> Result<L<'a>> {
        let mut names: Vec<String> = Vec::new();
        match fs::read_dir(&self.owner.root) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|error| {
                        self.throw_io(error, "scandir", Some(&self.owner.root), None)
                    })?;
                    names.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
            Err(error) => {
                if error.kind() == std::io::ErrorKind::NotFound {
                    return array(self.anchor);
                }
                return Err(self.throw_io(error, "scandir", Some(&self.owner.root), None));
            }
        }
        let listed = array(self.anchor)?;
        for name in names {
            let name = text(self.anchor, &name)?;
            if method(name, c"endsWith", &[text(self.anchor, ".json")?])?.truthy()? {
                let id = method(
                    name,
                    c"slice",
                    &[number(self.anchor, 0.0)?, number(self.anchor, -5.0)?],
                )?;
                method(listed, c"push", &[id])?;
            }
        }
        method(listed, c"sort", &[])
    }
    fn run(&self, action: &str, args: L<'a>) -> Result<L<'a>> {
        let session = args.element(0)?;
        let value = args.element(1)?;
        let result = match action {
            "fileFor" => self.file(session, false)?,
            "visibilityFileFor" => self.file(session, true)?,
            "readStrict" => self.read_strict(session, value.truthy()?, false)?,
            "read" => self
                .anchor
                .catch(|| self.read_strict(session, false, false))?
                .unwrap_or(array(session)?),
            "readOwned" => self
                .anchor
                .catch(|| self.read_strict(session, false, true))?
                .unwrap_or(array(session)?),
            "readVisibility" => self.read_visibility(session)?,
            "writeVisibility" => {
                self.write_visibility(session, value)?;
                session.from_value(&J::Undefined)?
            }
            "write" => {
                self.write(session, value)?;
                session.from_value(&J::Undefined)?
            }
            "writeManaged" => session.from_value(&J::Bool(self.write(session, value)?))?,
            "invalidateWrite" => {
                let file = self.path_for(session, false)?;
                self.forget(&file)?;
                session.from_value(&J::Undefined)?
            }
            "deleteSession" => session.from_value(&J::Bool(self.delete(session)?))?,
            "renameSession" => {
                session.from_value(&J::Bool(self.rename_session(session, value)?))?
            }
            "hasPersistedDelivery" => {
                session.from_value(&J::Bool(self.delivery(session, value)?))?
            }
            "listSessionIds" => self.list()?,
            _ => return Err(Error::from_reason("unknown history repository operation")),
        };
        Ok(result)
    }
}
#[napi]
impl RustChatHistoryRepository {
    #[napi(constructor)]
    pub fn new(env: Env, anchor: Unknown<'_>) -> Result<Self> {
        let anchor = L::new(&env, anchor);
        let ports = anchor.get(c"ports")?;
        let root = ports
            .get(c"root")?
            .string()?
            .ok_or_else(|| Error::from_reason("history repository root must be a string"))?
            .to_string_lossy();
        let can_append = ports.get(c"appendEnabled")?.truthy()?;
        let max_written_entries = configured_written_limit(
            ports.optional(c"maxWrittenEntries")?,
            "MULTICC_CHAT_HISTORY_WRITTEN_MAX_FILES",
            DEFAULT_WRITTEN_MAX_ENTRIES as u64,
        )?
        .min(usize::MAX as u64) as usize;
        let max_written_bytes = configured_written_limit(
            ports.optional(c"maxWrittenBytes")?,
            "MULTICC_CHAT_HISTORY_WRITTEN_MAX_BYTES",
            DEFAULT_WRITTEN_MAX_BYTES,
        )?;
        Ok(Self {
            values: Values::new(anchor)?,
            written: RefCell::default(),
            written_bytes: Cell::new(0),
            written_tick: Cell::new(0),
            max_written_entries,
            max_written_bytes,
            can_append,
            root: PathBuf::from(root),
        })
    }
    #[napi]
    pub fn has_persisted_delivery_async(
        &self,
        session_id: String,
        delivery_id: String,
    ) -> AsyncTask<DeliveryProbeJob> {
        AsyncTask::new(DeliveryProbeJob {
            root: self.root.clone(),
            session_id,
            delivery_id,
        })
    }
    #[napi]
    pub fn read_physical_range_async(
        &self,
        session_id: String,
        start: f64,
        end: f64,
        byte_budget: f64,
    ) -> Result<AsyncTask<HistoryPhysicalPageJob>> {
        let integer = |value: f64| -> Result<u32> {
            if !value.is_finite()
                || value < 0.0
                || value > f64::from(u32::MAX)
                || value.fract() != 0.0
            {
                return Err(Error::from_reason("HISTORY_INDEX_INVALID_RANGE"));
            }
            Ok(value as u32)
        };
        Ok(AsyncTask::new(HistoryPhysicalPageJob {
            root: self.root.clone(),
            session_id,
            start: integer(start)?,
            end: integer(end)?,
            byte_budget: integer(byte_budget)?,
        }))
    }
    #[napi]
    pub fn write_async(
        &self,
        session_id: String,
        messages_json: String,
    ) -> AsyncTask<HistoryWriteJob> {
        AsyncTask::new(HistoryWriteJob {
            root: self.root.clone(),
            session_id,
            messages_json,
            can_append: self.can_append,
        })
    }

    /// 尾部增量写：宿主把恒等前缀比较的结果（尾巴 JSON + 字节账本）交给
    /// worker 一次完成 复核→截断→追加→fsync；错位回 appended=false。
    #[napi]
    pub fn append_async(
        &self,
        session_id: String,
        tail_json: String,
        keep_bytes: f64,
        expected_bytes: f64,
    ) -> AsyncTask<HistoryAppendJob> {
        AsyncTask::new(HistoryAppendJob {
            root: self.root.clone(),
            session_id,
            tail_json,
            keep_bytes: keep_bytes as u64,
            keep_lines: None,
            expected_bytes: expected_bytes as u64,
        })
    }

    /// Async counterpart of `writeVisibility`, for the mutation queue. The
    /// caller serializes the state itself (`String(JSON.stringify(state))`);
    /// this only owns the private-dir setup and the atomic file write.
    #[napi]
    pub fn write_visibility_async(
        &self,
        session_id: String,
        state_json: String,
    ) -> AsyncTask<VisibilityWriteJob> {
        AsyncTask::new(VisibilityWriteJob {
            root: self.root.clone(),
            session_id,
            state_json,
        })
    }
    #[napi]
    pub fn run(
        &self,
        env: Env,
        anchor: Unknown<'_>,
        action: String,
        args: Unknown<'_>,
    ) -> Result<sys::napi_value> {
        let anchor = L::new(&env, anchor);
        self.values.drain(&env)?;
        let repository = Repository {
            owner: self,
            env: &env,
            anchor,
        };
        let result = repository.run(&action, L::new(&env, args))?;
        self.values.drain(&env)?;
        Ok(result.raw())
    }
}
#[napi]
pub fn chat_history_safe_session_name(env: Env, session: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(safe_name(L::new(&env, session))?.raw())
}

// ---------------------------------------------------------------------------
// Facade factory: former src/session/adapters/chat-history-file-repository.js
//
// The facade is a frozen JS object whose surface mirrors the retired adapter
// byte-for-byte: ten synchronous forwards through `run`, `readOwned` and
// `readStrict`, and five async wrappers that shape receipts, rebuild thrown
// failures with their original JS constructors and report them through the
// `reportFailure` port before rethrowing. Pure decisions live in
// `multicc_core::chat_history_file_repository`. Closures capture the facade
// via Rc. The anchor does not own callbacks, so the last callback finalizer
// releases the strong anchor reference without forming a V8 cycle.
struct HistoryFacade {
    env: sys::napi_env,
    owner: RustChatHistoryRepository,
    anchor: sys::napi_ref,
}

impl HistoryFacade {
    fn anchor_value<'a>(&self, env: &'a Env) -> Result<L<'a>> {
        let mut value = ptr::null_mut();
        check_status!(unsafe { sys::napi_get_reference_value(self.env, self.anchor, &mut value) })?;
        if value.is_null() {
            return Err(Error::from_reason("history repository anchor released"));
        }
        Ok(L::from_raw(env.raw(), value))
    }

    fn unknown<'a>(env: &'a Env, value: L<'a>) -> Unknown<'a> {
        unsafe { Unknown::from_raw_unchecked(env.raw(), value.raw()) }
    }

    fn run<'a>(&self, env: &'a Env, action: &str, args: L<'a>) -> Result<L<'a>> {
        let anchor = self.anchor_value(env)?;
        let raw = self.owner.run(
            *env,
            Self::unknown(env, anchor),
            action.to_string(),
            Self::unknown(env, args),
        )?;
        Ok(L::from_raw(env.raw(), raw))
    }
}

impl Drop for HistoryFacade {
    fn drop(&mut self) {
        unsafe {
            sys::napi_delete_reference(self.env, self.anchor);
        }
    }
}

fn object(a: L<'_>) -> Result<L<'_>> {
    a.from_value(&J::Object(vec![]))
}

fn arity(function: L<'_>, length: f64) -> Result<L<'_>> {
    let value = function.from_value(&J::Number(length))?;
    let descriptor = sys::napi_property_descriptor {
        utf8name: c"length".as_ptr(),
        value: value.raw(),
        attributes: sys::PropertyAttributes::configurable,
        ..unsafe { std::mem::zeroed() }
    };
    check_status!(unsafe {
        sys::napi_define_properties(function.env(), function.raw(), 1, &descriptor)
    })?;
    Ok(function)
}

/// String(value): the global String call, which unlike a ToNumber-style
/// coercion accepts symbols and propagates a throwing toString as-is.
fn js_string(a: L<'_>, value: L<'_>) -> Result<String> {
    let string_ctor = a.global()?.get(c"String")?;
    let text = string_ctor.call_plain(&[value])?;
    Ok(text
        .string()?
        .map(|text| text.to_string_lossy())
        .unwrap_or_default())
}

fn js_or_empty<'a>(a: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if value.truthy()? {
        Ok(value)
    } else {
        a.from_value(&J::string(""))
    }
}

fn js_type_name(value: L<'_>) -> Result<&'static str> {
    Ok(match value.kind()? {
        sys::ValueType::napi_undefined => "Undefined",
        sys::ValueType::napi_null => "Null",
        sys::ValueType::napi_boolean => "Boolean",
        sys::ValueType::napi_number => "Number",
        sys::ValueType::napi_string => "String",
        sys::ValueType::napi_symbol => "Symbol",
        sys::ValueType::napi_object => "Object",
        sys::ValueType::napi_function => "Function",
        sys::ValueType::napi_bigint => "BigInt",
        _ => "Unknown",
    })
}

/// The strict f64 conversion the napi boundary applies to number parameters,
/// message-compatible with `#[napi]` argument failures.
fn f64_param(value: L<'_>) -> Result<f64> {
    if value.kind()? == sys::ValueType::napi_number {
        let mut result = 0.0;
        check_status!(unsafe {
            sys::napi_get_value_double(value.env(), value.raw(), &mut result)
        })?;
        Ok(result)
    } else {
        Err(Error::new(
            napi::Status::NumberExpected,
            format!(
                "Failed to convert napi value {} into rust type `f64`",
                js_type_name(value)?
            ),
        ))
    }
}

fn history_index(value: f64) -> Result<u32> {
    if !value.is_finite() || value < 0.0 || value > f64::from(u32::MAX) || value.fract() != 0.0 {
        return Err(Error::from_reason("HISTORY_INDEX_INVALID_RANGE"));
    }
    Ok(value as u32)
}

/// Async facade methods never throw synchronously: like an `async` function,
/// every failure — including argument coercion — becomes a rejected promise.
/// A pending JS exception is reused verbatim so the rejection reason keeps its
/// original identity; plain Rust failures become `new Error(reason)`.
fn reject_preserving(a: L<'_>, error: Error) -> Result<L<'_>> {
    let exception = a.exception_value()?;
    let promise = a.global()?.get(c"Promise")?;
    let reason = match exception {
        Some(exception) => exception,
        None => {
            let message = a.from_value(&J::string(&error.reason))?;
            let failure = a.global()?.get(c"Error")?.construct(&[message])?;
            failure.set(c"code", a.from_value(&J::string(error.status.as_ref()))?)?;
            failure
        }
    };
    promise.get(c"reject")?.call(promise, &[reason])
}

fn resolve_immediately<'a>(a: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let promise = a.global()?.get(c"Promise")?;
    promise.get(c"resolve")?.call(promise, &[value])
}

fn nullish_default<'a>(a: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if value.nullish()? {
        a.from_value(&J::Null)
    } else {
        Ok(value)
    }
}

/// The retired adapter's `asyncFailure`: rebuild the recorded failure with its
/// original constructor and transport fields. A recorded `SyntaxError` whose
/// `jsonSource` is a string is re-parsed first — when the source is bogus the
/// engine's own parse error replaces the recorded one, by design.
fn build_failure<'a>(a: L<'a>, error: L<'a>) -> Result<L<'a>> {
    let error_type = error.get(c"errorType")?;
    let error_type_string = error_type.string()?.map(|text| text.to_string_lossy());
    let json_source = error.get(c"jsonSource")?;
    let json_source_is_string = json_source.string()?.is_some();
    if facade_core::should_rethrow_json_parse(error_type_string.as_deref(), json_source_is_string) {
        let parse = a.global()?.get(c"JSON")?.get(c"parse")?;
        match parse.call_plain(&[json_source]) {
            Ok(_) => {}
            Err(parse_error) => {
                if let Some(exception) = a.exception_value()? {
                    return Err(exception.throw_error());
                }
                return Err(parse_error);
            }
        }
    }
    let constructor = match facade_core::failure_ctor(error_type_string.as_deref()) {
        facade_core::FailureCtor::TypeError => c"TypeError",
        facade_core::FailureCtor::SyntaxError => c"SyntaxError",
        facade_core::FailureCtor::Error => c"Error",
    };
    let failure = a
        .global()?
        .get(constructor)?
        .construct(&[error.get(c"message")?])?;
    let code = error.get(c"code")?;
    if code.truthy()? {
        failure.set(c"code", code)?;
    }
    let errno = error.get(c"errno")?;
    if !errno.nullish()? {
        failure.set(c"errno", errno)?;
    }
    for field in [c"syscall", c"path", c"dest"] {
        let value = error.get(field)?;
        if value.truthy()? {
            failure.set(field, value)?;
        }
    }
    Ok(failure)
}

/// `reportFailure(failure, { operation, target: error.target || error.path || root })`
/// — only when the failure carries an operation.
fn report_async_failure(anchor: L<'_>, error: L<'_>, failure: L<'_>) -> Result<()> {
    let operation = error.get(c"operation")?;
    if !operation.truthy()? {
        return Ok(());
    }
    let target = {
        let recorded = error.get(c"target")?;
        if recorded.truthy()? {
            recorded
        } else {
            let path = error.get(c"path")?;
            if path.truthy()? {
                path
            } else {
                anchor.get(c"ports")?.get(c"root")?
            }
        }
    };
    let meta = object(anchor)?;
    meta.set(c"operation", operation)?;
    meta.set(c"target", target)?;
    anchor
        .get(c"ports")?
        .get(c"reportFailure")?
        .call_plain(&[failure, meta])?;
    Ok(())
}

#[derive(Clone, Copy)]
enum HistoryShapeKind {
    Write,
    Append,
    Visibility,
    Probe,
    Page,
}

fn shape_result<'a>(
    env: &'a Env,
    facade: &Rc<HistoryFacade>,
    kind: HistoryShapeKind,
    result: L<'a>,
) -> Result<L<'a>> {
    let a = result;
    if let HistoryShapeKind::Page = kind {
        let out = object(a)?;
        out.spread_from(result)?;
        out.set(c"ledger", nullish_default(a, result.get(c"ledger")?)?)?;
        return Ok(out);
    }
    let error = result.get(c"error")?;
    if error.truthy()? {
        let failure = build_failure(a, error)?;
        if !matches!(kind, HistoryShapeKind::Probe) {
            let anchor = facade.anchor_value(env)?;
            report_async_failure(anchor, error, failure)?;
        }
        return Err(failure.throw_error());
    }
    let carry_budget = |out: L<'a>| -> Result<()> {
        for name in [c"retained", c"replacements"] {
            let value = result.optional(name)?;
            if !value.nullish()? {
                out.set(name, value)?;
            }
        }
        Ok(())
    };
    match kind {
        HistoryShapeKind::Write => {
            let out = object(a)?;
            out.set(c"bytes", nullish_default(a, result.get(c"bytes")?)?)?;
            out.set(c"ends", nullish_default(a, result.get(c"ends")?)?)?;
            out.set(c"full", a.from_value(&J::Bool(true))?)?;
            carry_budget(out)?;
            Ok(out)
        }
        HistoryShapeKind::Append => {
            let out = object(a)?;
            out.set(
                c"appended",
                a.from_value(&J::Bool(result.get(c"appended")?.is_true()?))?,
            )?;
            out.set(
                c"conflict",
                a.from_value(&J::Bool(result.get(c"conflict")?.is_true()?))?,
            )?;
            out.set(c"bytes", nullish_default(a, result.get(c"bytes")?)?)?;
            out.set(c"ends", nullish_default(a, result.get(c"ends")?)?)?;
            out.set(c"full", result.get(c"full")?)?;
            carry_budget(out)?;
            Ok(out)
        }
        HistoryShapeKind::Probe => a.from_value(&J::Bool(result.get(c"found")?.is_true()?)),
        HistoryShapeKind::Visibility => a.from_value(&J::Undefined),
        HistoryShapeKind::Page => unreachable!(),
    }
}

fn bind_shape<'a>(
    env: &'a Env,
    facade: &Rc<HistoryFacade>,
    kind: HistoryShapeKind,
) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function =
        env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>("shape", move |ctx| {
            let result = L::new(ctx.env, ctx.get::<Unknown<'_>>(0)?);
            shape_result(ctx.env, &captured, kind, result).map(|value| value.raw())
        })?;
    Ok(L::from_raw(env.raw(), function.into_unknown(env)?.raw()))
}

/// `finally` semantics of the retired adapter: the write ledger is invalidated
/// after every mutation attempt, and an invalidation failure is swallowed.
fn bind_invalidate<'a>(env: &'a Env, facade: &Rc<HistoryFacade>, id: String) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function = env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>(
        "invalidate",
        move |ctx| {
            let env: &Env = ctx.env;
            let base = L::new(env, ().into_unknown(env)?);
            let _ = base.catch(|| -> Result<()> {
                let args = array(base)?;
                args.set_element(0, base.from_value(&J::string(&id))?)?;
                captured.run(env, "invalidateWrite", args)?;
                Ok(())
            });
            Ok(base.from_value(&J::Undefined)?.raw())
        },
    )?;
    Ok(L::from_raw(env.raw(), function.into_unknown(env)?.raw()))
}

fn invalidate_best_effort(env: &Env, facade: &Rc<HistoryFacade>, base: L<'_>, id: &str) {
    let _ = base.catch(|| -> Result<()> {
        let args = array(base)?;
        args.set_element(0, base.from_value(&J::string(id))?)?;
        facade.run(env, "invalidateWrite", args)?;
        Ok(())
    });
}

/// Shared skeleton of writeAsync/appendAsync/writeVisibilityAsync: the session
/// id coercion sits outside the legacy try block (its failure skips the
/// finally), everything else invalidates the ledger before the failure turns
/// into a rejection.
fn bind_mutation_async<'a>(
    env: &'a Env,
    facade: &Rc<HistoryFacade>,
    name: &str,
    kind: MutationKind,
) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function =
        env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>(name, move |ctx| {
            let env: &Env = ctx.env;
            let base = L::new(env, ().into_unknown(env)?);
            let facade = Rc::clone(&captured);
            let arg = |index: usize| -> Result<L<'_>> {
                if index < ctx.length() {
                    Ok(L::new(env, ctx.get::<Unknown<'_>>(index)?))
                } else {
                    Ok(base)
                }
            };
            let body = (|| -> Result<L<'_>> {
                let id = js_string(base, arg(0)?)?;
                let inner = (|| -> Result<L<'_>> {
                    let raw = match kind {
                        MutationKind::Write => {
                            let json = js_string(base, arg(1)?)?;
                            unsafe {
                                ToNapiValue::to_napi_value(
                                    env.raw(),
                                    AsyncTask::new(HistoryWriteJob {
                                        root: facade.owner.root.clone(),
                                        session_id: id.clone(),
                                        messages_json: json,
                                        can_append: facade.owner.can_append,
                                    }),
                                )?
                            }
                        }
                        MutationKind::Append => {
                            let payload = arg(1)?;
                            if payload.nullish()? {
                                let kind = if payload.undefined()? {
                                    "undefined"
                                } else {
                                    "null"
                                };
                                return Err(base.type_error(&format!(
                                    "Cannot read properties of {kind} (reading 'tail')"
                                )));
                            }
                            let tail = js_string(base, payload.get(c"tail")?)?;
                            let keep_bytes = f64_param(payload.get(c"keepBytes")?)?;
                            let expected_bytes = f64_param(payload.get(c"expectedBytes")?)?;
                            unsafe {
                                ToNapiValue::to_napi_value(
                                    env.raw(),
                                    AsyncTask::new(HistoryAppendJob {
                                        root: facade.owner.root.clone(),
                                        session_id: id.clone(),
                                        tail_json: tail,
                                        keep_bytes: keep_bytes as u64,
                                        keep_lines: payload
                                            .optional(c"keepLines")?
                                            .number_value()?
                                            .and_then(|n| {
                                                (n.is_finite() && n >= 0.0 && n.fract() == 0.0)
                                                    .then_some(n as usize)
                                            }),
                                        expected_bytes: expected_bytes as u64,
                                    }),
                                )?
                            }
                        }
                        MutationKind::Visibility => {
                            let json = js_string(base, arg(1)?)?;
                            unsafe {
                                ToNapiValue::to_napi_value(
                                    env.raw(),
                                    AsyncTask::new(VisibilityWriteJob {
                                        root: facade.owner.root.clone(),
                                        session_id: id.clone(),
                                        state_json: json,
                                    }),
                                )?
                            }
                        }
                    };
                    let promise = L::from_raw(env.raw(), raw);
                    let shape = bind_shape(
                        env,
                        &facade,
                        match kind {
                            MutationKind::Write => HistoryShapeKind::Write,
                            MutationKind::Append => HistoryShapeKind::Append,
                            MutationKind::Visibility => HistoryShapeKind::Visibility,
                        },
                    )?;
                    let shaped = promise.get(c"then")?.call(promise, &[shape])?;
                    let invalidate = bind_invalidate(env, &facade, id.clone())?;
                    shaped.get(c"finally")?.call(shaped, &[invalidate])
                })();
                match inner {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        let exception = base.exception_value()?;
                        invalidate_best_effort(env, &facade, base, &id);
                        match exception {
                            Some(exception) => Err(exception.throw_error()),
                            None => Err(error),
                        }
                    }
                }
            })();
            match body {
                Ok(value) => Ok(value.raw()),
                Err(error) => Ok(reject_preserving(base, error)?.raw()),
            }
        })?;
    arity(
        L::from_raw(env.raw(), function.into_unknown(env)?.raw()),
        2.0,
    )
}

#[derive(Clone, Copy)]
enum MutationKind {
    Write,
    Append,
    Visibility,
}

fn bind_has_persisted_delivery_async<'a>(
    env: &'a Env,
    facade: &Rc<HistoryFacade>,
) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function = env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>(
        "hasPersistedDeliveryAsync",
        move |ctx| {
            let env: &Env = ctx.env;
            let base = L::new(env, ().into_unknown(env)?);
            let facade = Rc::clone(&captured);
            let body = (|| -> Result<L<'_>> {
                let identity = js_string(
                    base,
                    js_or_empty(
                        base,
                        if ctx.length() > 1 {
                            L::new(env, ctx.get::<Unknown<'_>>(1)?)
                        } else {
                            base
                        },
                    )?,
                )?;
                if facade_core::delivery_probe_short_circuit(&identity) {
                    return resolve_immediately(base, base.from_value(&J::Bool(false))?);
                }
                let session = js_string(
                    base,
                    if ctx.length() > 0 {
                        L::new(env, ctx.get::<Unknown<'_>>(0)?)
                    } else {
                        base
                    },
                )?;
                let raw = unsafe {
                    ToNapiValue::to_napi_value(
                        env.raw(),
                        AsyncTask::new(DeliveryProbeJob {
                            root: facade.owner.root.clone(),
                            session_id: session,
                            delivery_id: identity,
                        }),
                    )?
                };
                let promise = L::from_raw(env.raw(), raw);
                let shape = bind_shape(env, &facade, HistoryShapeKind::Probe)?;
                promise.get(c"then")?.call(promise, &[shape])
            })();
            match body {
                Ok(value) => Ok(value.raw()),
                Err(error) => Ok(reject_preserving(base, error)?.raw()),
            }
        },
    )?;
    arity(
        L::from_raw(env.raw(), function.into_unknown(env)?.raw()),
        2.0,
    )
}

fn bind_read_physical_range_async<'a>(env: &'a Env, facade: &Rc<HistoryFacade>) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function = env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>(
        "readPhysicalRangeAsync",
        move |ctx| {
            let env: &Env = ctx.env;
            let base = L::new(env, ().into_unknown(env)?);
            let facade = Rc::clone(&captured);
            let body = (|| -> Result<L<'_>> {
                let session = js_string(
                    base,
                    if ctx.length() > 0 {
                        L::new(env, ctx.get::<Unknown<'_>>(0)?)
                    } else {
                        base
                    },
                )?;
                // The napi boundary converts every numeric argument before the
                // method body validates the range; keep that order.
                let start = f64_param(if ctx.length() > 1 {
                    L::new(env, ctx.get::<Unknown<'_>>(1)?)
                } else {
                    base
                })?;
                let end = f64_param(if ctx.length() > 2 {
                    L::new(env, ctx.get::<Unknown<'_>>(2)?)
                } else {
                    base
                })?;
                let budget = f64_param(if ctx.length() > 3 {
                    L::new(env, ctx.get::<Unknown<'_>>(3)?)
                } else {
                    base
                })?;
                let raw = unsafe {
                    ToNapiValue::to_napi_value(
                        env.raw(),
                        AsyncTask::new(HistoryPhysicalPageJob {
                            root: facade.owner.root.clone(),
                            session_id: session,
                            start: history_index(start)?,
                            end: history_index(end)?,
                            byte_budget: history_index(budget)?,
                        }),
                    )?
                };
                let promise = L::from_raw(env.raw(), raw);
                let shape = bind_shape(env, &facade, HistoryShapeKind::Page)?;
                promise.get(c"then")?.call(promise, &[shape])
            })();
            match body {
                Ok(value) => Ok(value.raw()),
                Err(error) => Ok(reject_preserving(base, error)?.raw()),
            }
        },
    )?;
    arity(
        L::from_raw(env.raw(), function.into_unknown(env)?.raw()),
        4.0,
    )
}

fn bind_forward<'a>(env: &'a Env, facade: &Rc<HistoryFacade>, name: &'static str) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function =
        env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>(name, move |ctx| {
            let env: &Env = ctx.env;
            let base = L::new(env, ().into_unknown(env)?);
            let args = array(base)?;
            for index in 0..ctx.length() {
                args.set_element(index as u32, L::new(env, ctx.get::<Unknown<'_>>(index)?))?;
            }
            Ok(captured.run(env, name, args)?.raw())
        })?;
    arity(
        L::from_raw(env.raw(), function.into_unknown(env)?.raw()),
        0.0,
    )
}

fn bind_read_owned<'a>(env: &'a Env, facade: &Rc<HistoryFacade>) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function = env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>(
        "readOwned",
        move |ctx| {
            let env: &Env = ctx.env;
            let base = L::new(env, ().into_unknown(env)?);
            let args = array(base)?;
            args.set_element(
                0,
                if ctx.length() > 0 {
                    L::new(env, ctx.get::<Unknown<'_>>(0)?)
                } else {
                    base
                },
            )?;
            Ok(captured.run(env, "readOwned", args)?.raw())
        },
    )?;
    arity(
        L::from_raw(env.raw(), function.into_unknown(env)?.raw()),
        1.0,
    )
}

fn bind_read_strict<'a>(env: &'a Env, facade: &Rc<HistoryFacade>) -> Result<L<'a>> {
    let captured = Rc::clone(facade);
    let function = env.create_function_from_closure::<Unknown<'_>, sys::napi_value, _>(
        "readStrict",
        move |ctx| {
            let env: &Env = ctx.env;
            let base = L::new(env, ().into_unknown(env)?);
            let options = if ctx.length() > 1 {
                L::new(env, ctx.get::<Unknown<'_>>(1)?)
            } else {
                base
            };
            let allow_empty = if options.undefined()? {
                base.from_value(&J::Bool(false))?
            } else if options.kind()? == sys::ValueType::napi_null {
                return Err(
                    base.type_error("Cannot read properties of null (reading 'allowEmpty')")
                );
            } else {
                let value = options.get(c"allowEmpty")?;
                if value.undefined()? {
                    base.from_value(&J::Bool(false))?
                } else {
                    value
                }
            };
            let args = array(base)?;
            args.set_element(
                0,
                if ctx.length() > 0 {
                    L::new(env, ctx.get::<Unknown<'_>>(0)?)
                } else {
                    base
                },
            )?;
            args.set_element(1, allow_empty)?;
            Ok(captured.run(env, "readStrict", args)?.raw())
        },
    )?;
    arity(
        L::from_raw(env.raw(), function.into_unknown(env)?.raw()),
        1.0,
    )
}

/// Factory for the frozen facade, replacing the retired adapter module.
/// `options.root` is the caller-computed chat-history directory (paths stay
/// with `src/paths.js`); `options.appendEnabled` falls back to
/// `MULTICC_HISTORY_APPEND !== '0'`; `options.reportFailure` is the host's
/// failure-report port, stored on the repository anchor exactly like the
/// retired adapter stored it.
#[napi]
pub fn chat_history_file_repository_create(
    env: Env,
    options: Unknown<'_>,
) -> Result<sys::napi_value> {
    let options = L::new(&env, options);
    let root = options
        .get(c"root")?
        .string()?
        .ok_or_else(|| Error::from_reason("history repository root must be a string"))?
        .to_string_lossy();
    let append_value = options.get(c"appendEnabled")?;
    let append_enabled = if append_value.undefined()? {
        facade_core::append_enabled_default(std::env::var("MULTICC_HISTORY_APPEND").ok().as_deref())
    } else {
        append_value.truthy()?
    };
    let anchor = object(options)?;
    let ports = object(options)?;
    ports.set(c"root", options.from_value(&J::string(&root))?)?;
    ports.set(
        c"appendEnabled",
        options.from_value(&J::Bool(append_enabled))?,
    )?;
    ports.set(c"reportFailure", options.get(c"reportFailure")?)?;
    ports.set(c"maxWrittenEntries", options.get(c"maxWrittenEntries")?)?;
    ports.set(c"maxWrittenBytes", options.get(c"maxWrittenBytes")?)?;
    anchor.set(c"ports", ports)?;
    let owner = RustChatHistoryRepository::new(env, HistoryFacade::unknown(&env, anchor))?;
    let mut anchor_ref = ptr::null_mut();
    check_status!(unsafe {
        sys::napi_create_reference(env.raw(), anchor.raw(), 1, &mut anchor_ref)
    })?;
    let facade = Rc::new(HistoryFacade {
        env: env.raw(),
        owner,
        anchor: anchor_ref,
    });
    let facade_object = object(options)?;
    facade_object.set(c"root", options.from_value(&J::string(&root))?)?;
    for name in [
        "deleteSession",
        "fileFor",
        "hasPersistedDelivery",
        "listSessionIds",
        "read",
        "readVisibility",
        "renameSession",
        "write",
        "writeVisibility",
        "visibilityFileFor",
    ] {
        let key = CString::new(name).expect("static method name");
        facade_object.set(&key, bind_forward(&env, &facade, name)?)?;
    }
    // Keep the synchronous persistence receipt on the existing function so
    // callers that copy the repository port keep its original keys and arity.
    let descriptor = object(options)?;
    descriptor.set(c"value", bind_forward(&env, &facade, "writeManaged")?)?;
    let object_type = options.global()?.get(c"Object")?;
    object_type.get(c"defineProperty")?.call(
        object_type,
        &[
            facade_object.get(c"write")?,
            text(options, "withBudget")?,
            descriptor,
        ],
    )?;
    facade_object.set(c"readOwned", bind_read_owned(&env, &facade)?)?;
    facade_object.set(c"readStrict", bind_read_strict(&env, &facade)?)?;
    facade_object.set(
        c"writeAsync",
        bind_mutation_async(&env, &facade, "writeAsync", MutationKind::Write)?,
    )?;
    facade_object.set(
        c"appendAsync",
        bind_mutation_async(&env, &facade, "appendAsync", MutationKind::Append)?,
    )?;
    facade_object.set(
        c"writeVisibilityAsync",
        bind_mutation_async(
            &env,
            &facade,
            "writeVisibilityAsync",
            MutationKind::Visibility,
        )?,
    )?;
    facade_object.set(
        c"hasPersistedDeliveryAsync",
        bind_has_persisted_delivery_async(&env, &facade)?,
    )?;
    facade_object.set(
        c"readPhysicalRangeAsync",
        bind_read_physical_range_async(&env, &facade)?,
    )?;
    facade_object.freeze()?;
    Ok(facade_object.raw())
}
