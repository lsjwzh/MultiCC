//! Launch and replay share the existing turn-hooks/sessions.json store. A
//! committed launch exposes only its legacy DTO. Its private projection is
//! replaced atomically before its matching spool claims are acknowledged.
use super::{
    ledger::{Hook, Record},
    settings, spool,
};
use crate::{provider_store, state_file};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

mod identity;
use identity::{Executable, TrustBinding};

const PAGES_PER_SWEEP: usize = 8;
const PENDING_LAUNCH: &str = "_pendingLaunch";
const RESERVED_EPOCH: &str = "_reservedEpoch";

pub struct TerminalLaunch<'a> {
    pub session: &'a str,
    pub cli: &'a str,
    pub cwd: &'a Path,
    /// The actual absolute CLI selected by the terminal launch owner.
    pub executable: &'a Path,
    pub cli_home: Option<&'a Path>,
    /// The provider-owned attempt root. A default home still records hooks,
    /// but it is ineligible for the explicit Codex trust route.
    pub managed_codex_root: Option<&'a Path>,
    pub claude_base_settings: Option<&'a Value>,
    pub hook_bin: &'a Path,
    pub gateway: &'a Path,
    pub ultracode: bool,
}

pub struct PreparedLaunch {
    pub epoch: u64,
    pub executable: OsString,
    pub env: Vec<(OsString, Option<OsString>)>,
    pub claude_settings: Option<PathBuf>,
    pub codex_configs: Vec<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Prepared,
    Started,
    Aborted,
    Exited,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Native {
    phase: Phase,
    command: String,
    cli_home: Option<PathBuf>,
    #[serde(default)]
    executable: Option<Executable>,
    #[serde(default)]
    trust: Option<TrustBinding>,
    #[serde(default)]
    exited_at: Option<u64>,
    record: Option<Record>,
}

#[derive(Clone)]
pub struct CodexLaunch {
    pub epoch: u64,
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub hook_command: String,
    executable: Executable,
    trust: TrustBinding,
}

impl CodexLaunch {
    /// The caller supplies paths verified by the terminal owner under its
    /// launch guard. The persisted binding also detects path substitution.
    pub fn approved_executable(
        &self,
        cwd: &Path,
        managed_root: &Path,
        managed_home: &Path,
    ) -> Result<&Path, &'static str> {
        let cwd = cwd
            .canonicalize()
            .map_err(|_| "codex workspace unavailable")?;
        let home = managed_home
            .canonicalize()
            .map_err(|_| "codex managed home unavailable")?;
        let root = managed_root
            .canonicalize()
            .map_err(|_| "codex managed root unavailable")?;
        if cwd != self.cwd || home != self.home {
            return Err("codex launch paths no longer match the approved terminal");
        }
        self.trust.validate(&cwd, &root, &home)?;
        if !self.executable.matches() {
            return Err("codex launch executable was replaced");
        }
        Ok(&self.executable.path)
    }
}

pub struct View {
    pub launch: Value,
    pub snapshot: Value,
}

fn store(root: &Path) -> PathBuf {
    root.join("turn-hooks/sessions.json")
}

fn read(path: &Path) -> Result<Value, String> {
    match provider_store::read(path)? {
        Some(view) if view.is_object() => Ok(view),
        Some(_) => Err("invalid terminal launch store".into()),
        None => Ok(json!({})),
    }
}

fn update<T>(
    root: &Path,
    operation: impl FnOnce(&mut Value) -> Result<(T, bool), String>,
) -> Result<T, String> {
    let path = store(root);
    let dir = root.join("turn-hooks");
    spool::mkdir(&dir).map_err(|error| error.to_string())?;
    let _lease = provider_store::lock(&path)?;
    let mut data = read(&path)?;
    let (result, changed) = operation(&mut data)?;
    if changed {
        state_file::write_json_atomic(&path, &data).map_err(|error| error.to_string())?;
    }
    Ok(result)
}

fn open_native(row: &Value) -> Result<Option<Native>, String> {
    row.get("_native")
        .map(|value| serde_json::from_value(value.clone()).map_err(|error| error.to_string()))
        .transpose()
}

fn save_native(row: &mut Value, native: Native) -> Result<(), String> {
    row["_native"] = serde_json::to_value(native).map_err(|error| error.to_string())?;
    Ok(())
}

/// Called with the terminal owner's launch guard after resolving the actual
/// cwd, CLI and home. No request-supplied paths belong in this struct.
pub fn prepare(
    root: &Path,
    input: TerminalLaunch<'_>,
    now_ms: u64,
) -> Result<PreparedLaunch, String> {
    if !spool::session_id(input.session) || !matches!(input.cli, "claude" | "codex") {
        return Err("invalid terminal hook session".into());
    }
    let canonical_dir = |path: &Path| {
        if !path.is_absolute() {
            return Err("terminal hook path must be absolute".into());
        }
        let path = path.canonicalize().map_err(|error| error.to_string())?;
        if !path.is_dir() {
            return Err("terminal hook path must be a directory".into());
        }
        Ok::<PathBuf, String>(path)
    };
    let cwd = canonical_dir(input.cwd)?;
    let cli_home = input.cli_home.map(canonical_dir).transpose()?;
    let executable = Executable::resolve(input.executable)?;
    let trust = match (input.cli, input.managed_codex_root, cli_home.as_deref()) {
        ("codex", Some(root), Some(home)) => {
            Some(TrustBinding::new(canonical_dir(root)?, &cwd, home)?)
        }
        (_, None, _) => None,
        _ => return Err("managed Codex launch is missing its attempt home".into()),
    };
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    update(&root, |table| {
        let old = &table[input.session];
        let epoch = [
            old["epoch"].as_u64(),
            old[RESERVED_EPOCH].as_u64(),
            old[PENDING_LAUNCH]["epoch"].as_u64(),
        ]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or_default()
        .checked_add(1)
        .ok_or("terminal launch epoch exhausted")?;
        let hook_command =
            settings::install(input.hook_bin, input.gateway).map_err(|error| error.to_string())?;
        let hook_dir = root.join("turn-hooks");
        let spool_dir = hook_dir.join("spool");
        spool::mkdir(&spool_dir.join(input.session)).map_err(|error| error.to_string())?;
        let mut result = PreparedLaunch {
            epoch,
            executable: executable.path.as_os_str().to_owned(),
            env: vec![
                (
                    "MULTICC_TURN_HOOK_SPOOL".into(),
                    Some(spool_dir.into_os_string()),
                ),
                (
                    "MULTICC_TURN_HOOK_SESSION".into(),
                    Some(input.session.into()),
                ),
                (
                    "MULTICC_TURN_HOOK_EPOCH".into(),
                    Some(epoch.to_string().into()),
                ),
                ("MULTICC_TURN_HOOK_CLI".into(), Some(input.cli.into())),
            ],
            claude_settings: None,
            codex_configs: Vec::new(),
        };
        let _ = crate::desktop_guard::install_hook(&root, input.gateway);
        if let Some(vars) = crate::desktop_guard::session_env(&root) {
            for (key, value) in vars {
                result.env.push((key.into(), Some(value)));
            }
        }
        if input.cli == "claude" {
            // The launch owner holds the guard and retires any previous pane
            // before replacing the compatible per-session settings file.
            let path = hook_dir
                .join("settings")
                .join(format!("{}.json", input.session));
            let mut settings = settings::claude_settings(
                &hook_command,
                input.claude_base_settings,
                input.ultracode,
            )?;
            crate::desktop_guard::apply_claude_hook_settings(&root, &mut settings);
            state_file::write_json_atomic(&path, &settings).map_err(|error| error.to_string())?;
            result.claude_settings = Some(path);
        } else {
            result.codex_configs = settings::codex_configs(&hook_command);
            if let Some(cfg) = crate::desktop_guard::codex_hook_config(&root) {
                result.codex_configs.push(cfg);
            }
        }
        let mut row = json!({"epoch":epoch,"cli":input.cli,"launchedAt":now_ms,"cwd":cwd});
        if input.cli == "codex" {
            row["codexHome"] = json!(cli_home);
        }
        save_native(
            &mut row,
            Native {
                phase: Phase::Prepared,
                command: hook_command,
                cli_home,
                executable: Some(executable),
                trust,
                exited_at: None,
                record: None,
            },
        )?;
        let entry = table
            .as_object_mut()
            .ok_or("invalid terminal launch store")?
            .entry(input.session)
            .or_insert_with(|| json!({}));
        let entry = entry.as_object_mut().ok_or("invalid terminal launch")?;
        // The worker can write hooks as soon as the child starts. Stage its
        // epoch and settings without replacing the last confirmed launch.
        entry.insert(RESERVED_EPOCH.into(), json!(epoch));
        entry.insert(PENDING_LAUNCH.into(), row);
        Ok((result, true))
    })
}

fn set_phase(
    root: &Path,
    session: &str,
    epoch: u64,
    phase: Phase,
    exited_at: Option<u64>,
) -> Result<bool, String> {
    if !spool::session_id(session) {
        return Err("invalid terminal hook session".into());
    }
    update(root, |table| {
        let row = &mut table[session];
        let pending = row[PENDING_LAUNCH]["epoch"].as_u64() == Some(epoch);
        if !pending && row["epoch"].as_u64() != Some(epoch) {
            return Ok((false, false));
        }
        let mut launch = if pending {
            row[PENDING_LAUNCH].clone()
        } else {
            row.clone()
        };
        let Some(mut native) = open_native(&launch)? else {
            return Ok((false, false));
        };
        if !matches!(
            (&native.phase, &phase),
            (Phase::Prepared, Phase::Started | Phase::Aborted) | (Phase::Started, Phase::Exited)
        ) {
            return Ok((false, false));
        }
        if phase == Phase::Aborted {
            native.record = None;
        } else if phase == Phase::Exited {
            if let Some(record) = &mut native.record {
                record.end();
            }
        }
        let promote = phase == Phase::Started;
        native.phase = phase;
        native.exited_at = exited_at;
        if pending {
            row.as_object_mut()
                .ok_or("invalid terminal launch")?
                .remove(PENDING_LAUNCH);
            if promote {
                launch[RESERVED_EPOCH] = row[RESERVED_EPOCH].clone();
                save_native(&mut launch, native)?;
                *row = launch;
            }
        } else {
            save_native(&mut launch, native)?;
            *row = launch;
        }
        Ok((true, true))
    })
}

pub fn started(root: &Path, session: &str, epoch: u64) -> Result<bool, String> {
    set_phase(root, session, epoch, Phase::Started, None)
}

pub fn aborted(root: &Path, session: &str, epoch: u64) -> Result<bool, String> {
    set_phase(root, session, epoch, Phase::Aborted, None)
}

pub fn exited(root: &Path, session: &str, epoch: u64, now_ms: u64) -> Result<bool, String> {
    // Record the process cutoff even when an unrelated backlog holds the
    // spool lease. Later scans can fold already emitted events in order.
    let drained = sweep(root, now_ms);
    let changed = set_phase(root, session, epoch, Phase::Exited, Some(now_ms))?;
    drained?;
    Ok(changed)
}

fn apply(table: &mut Value, event: Hook) -> Result<bool, String> {
    let Some(row) = table
        .as_object_mut()
        .and_then(|sessions| sessions.get_mut(&event.session_id))
    else {
        return Ok(false);
    };
    let row = if row[PENDING_LAUNCH]["epoch"].as_u64() == Some(event.epoch) {
        &mut row[PENDING_LAUNCH]
    } else {
        row
    };
    if row["epoch"].as_u64() != Some(event.epoch) || row["cli"].as_str() != Some(event.cli.as_str())
    {
        return Ok(false);
    }
    let Some(mut native) = open_native(row)? else {
        return Ok(false);
    };
    let ended = native.phase == Phase::Exited;
    if native.phase == Phase::Aborted
        || (ended && !native.exited_at.is_some_and(|at| event.ts <= at))
    {
        return Ok(false);
    }
    let record = native
        .record
        .get_or_insert_with(|| Record::new(&event.session_id, event.epoch, &event.cli));
    if !record.event(event) {
        return Ok(false);
    }
    if ended {
        record.end();
    }
    save_native(row, native)?;
    Ok(true)
}

pub fn sweep(root: &Path, now_ms: u64) -> Result<(), String> {
    let paths = root.join("turn-hooks");
    if !paths.is_dir() {
        return Ok(());
    }
    let cursor = spool::open(paths.join("spool"));
    let result = (|| {
        for _ in 0..PAGES_PER_SWEEP {
            let Some(page) = cursor.page().map_err(|error| error.to_string())? else {
                break;
            };
            if page.is_empty() {
                break;
            }
            let count = page.len();
            update(root, |table| {
                let mut changed = false;
                for (session, _, data) in page {
                    if let Some(hook) = data.as_deref().and_then(|raw| Hook::parse(raw, &session)) {
                        changed |= apply(table, hook)?;
                    }
                }
                Ok(((), changed))
            })?;
            for _ in 0..count {
                cursor.applied().map_err(|error| error.to_string())?;
            }
            cursor.acknowledge();
        }
        // Confirm Stop candidates from actual CLI transcript evidence, even
        // when the spool is empty. The epoch and Stop record are read and
        // updated under the same store lease as a new prompt or replacement.
        update(root, |table| {
            let mut changed = false;
            for row in table
                .as_object_mut()
                .ok_or("invalid terminal launch store")?
                .values_mut()
            {
                let Some(mut native) = open_native(row)? else {
                    continue;
                };
                if native
                    .record
                    .as_mut()
                    .is_some_and(|record| record.tick(now_ms, native.cli_home.as_deref()))
                {
                    save_native(row, native)?;
                    changed = true;
                }
            }
            Ok(((), changed))
        })
    })();
    cursor.cancel();
    result
}

pub fn view(root: &Path, session: &str) -> Result<View, String> {
    let table = read(&store(root))?;
    let row = &table[session];
    let native = open_native(row)?;
    if row["epoch"].as_u64().is_none()
        || native
            .as_ref()
            .is_some_and(|native| matches!(native.phase, Phase::Prepared | Phase::Aborted))
    {
        return Ok(View {
            launch: Value::Null,
            snapshot: Value::Null,
        });
    }
    let mut launch = Map::new();
    for key in ["epoch", "cli", "launchedAt", "cwd", "codexHome"] {
        if let Some(value) = row.get(key) {
            launch.insert(key.into(), value.clone());
        }
    }
    let snapshot = native
        .and_then(|native| native.record.map(|record| record.snapshot()))
        .unwrap_or(Value::Null);
    Ok(View {
        launch: Value::Object(launch),
        snapshot,
    })
}

/// Trust requires a launch prepared by the native terminal owner. Historic
/// launch DTOs alone do not attest ownership of either directory.
pub fn codex_launch(root: &Path, session: &str) -> Result<Option<CodexLaunch>, String> {
    let table = read(&store(root))?;
    let row = &table[session];
    let Some(native) = open_native(row)? else {
        return Ok(None);
    };
    if row["cli"] != "codex" || native.phase != Phase::Started {
        return Ok(None);
    }
    let Some(epoch) = row["epoch"].as_u64() else {
        return Ok(None);
    };
    let (Some(cwd), Some(home), Some(executable), Some(trust)) = (
        row["cwd"].as_str(),
        native.cli_home,
        native.executable,
        native.trust,
    ) else {
        return Ok(None);
    };
    Ok(Some(CodexLaunch {
        epoch,
        cwd: cwd.into(),
        home,
        hook_command: native.command,
        executable,
        trust,
    }))
}
