//! A negative result requires a readable store. An inaccessible or unverified
//! store cannot establish that a CLI has lost its session.
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Probe {
    pub cli: String,
    pub id: String,
    pub home: PathBuf,
    pub claude_config: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub db_path: Option<PathBuf>,
}
pub struct Entry {
    pub name: std::ffi::OsString,
    pub directory: bool,
    pub file: bool,
    pub symlink: bool,
}
pub trait FileSystem {
    fn list(&self, dir: &Path) -> io::Result<Option<Vec<Entry>>>;
    fn exists(&self, file: &Path) -> io::Result<bool>;
}
pub struct Disk;
fn missing(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}
impl FileSystem for Disk {
    fn list(&self, dir: &Path) -> io::Result<Option<Vec<Entry>>> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if missing(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        entries
            .map(|e| {
                let e = e?;
                let t = e.file_type()?;
                Ok(Entry {
                    name: e.file_name(),
                    directory: t.is_dir(),
                    file: t.is_file(),
                    symlink: t.is_symlink(),
                })
            })
            .collect::<io::Result<Vec<_>>>()
            .map(Some)
    }
    fn exists(&self, path: &Path) -> io::Result<bool> {
        match fs::metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if missing(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }
}
pub fn opencode(path: &Path, id: &str) -> Option<bool> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.query_row("SELECT 1 FROM session WHERE id = ? LIMIT 1", [id], |_| {
        Ok(())
    })
    .optional()
    .ok()
    .map(|v| v.is_some())
}
fn children(io: &impl FileSystem, dir: PathBuf) -> io::Result<Vec<PathBuf>> {
    Ok(io
        .list(&dir)?
        .into_iter()
        .flatten()
        .filter(|e| e.directory)
        .map(|e| dir.join(e.name))
        .collect())
}
fn projects(io: &impl FileSystem, roots: Vec<PathBuf>, names: &[&str]) -> io::Result<Option<bool>> {
    let mut seen = false;
    for root in roots {
        if let Some(entries) = io.list(&root)? {
            seen = true;
            for e in entries.into_iter().filter(|e| e.directory || e.symlink) {
                for name in names {
                    if io.exists(&root.join(&e.name).join(name))? {
                        return Ok(Some(true));
                    }
                }
            }
        }
    }
    Ok(seen.then_some(false))
}
fn walk(io: &impl FileSystem, roots: Vec<PathBuf>, id: &str) -> io::Result<Option<bool>> {
    let mut inspected = 0;
    let mut seen = false;
    for root in roots {
        let Some(entries) = io.list(&root)? else {
            continue;
        };
        seen = true;
        let mut dirs = Vec::new();
        let mut current = Some((root, entries));
        while let Some((dir, entries)) = current.take() {
            for e in entries {
                inspected += 1;
                if inspected > 200_000 {
                    return Ok(None);
                }
                if e.directory {
                    dirs.push(dir.join(&e.name))
                } else if e.file {
                    let name = e.name.to_string_lossy();
                    if name.ends_with(".jsonl") && name.contains(id) {
                        return Ok(Some(true));
                    }
                }
            }
            while let Some(next) = dirs.pop() {
                if let Some(entries) = io.list(&next)? {
                    current = Some((next, entries));
                    break;
                }
            }
        }
    }
    Ok(seen.then_some(false))
}
fn unique(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|p| seen.insert(p.clone()))
        .collect()
}
impl Probe {
    pub fn run(&self, io: &impl FileSystem) -> io::Result<Option<bool>> {
        let id = self.id.as_str();
        if id.is_empty() || id.contains(['\\', '/', '\0']) || matches!(id, "." | "..") {
            return Ok(None);
        }
        let jsonl = format!("{id}.jsonl");
        let roots = |names: &[&str]| names.iter().map(|p| self.home.join(p)).collect();
        match self.cli.as_str() {
            "claude" | "claude-exp" => {
                let mut paths: Vec<_> = self.claude_config.iter().cloned().collect();
                paths.push(self.home.join(".claude"));
                for dir in children(io, self.home.join(".multicc/official-accounts/claude"))? {
                    if dir.extension().is_some_and(|ext| ext == "home") {
                        paths.extend([dir.clone(), dir.join(".claude")])
                    }
                }
                projects(
                    io,
                    unique(paths)
                        .into_iter()
                        .map(|p| p.join("projects"))
                        .collect(),
                    &[&jsonl],
                )
            }
            "codex" | "codex-exp" => {
                let mut homes: Vec<_> = self.codex_home.iter().cloned().collect();
                homes.push(self.home.join(".codex"));
                for base in ["codex-homes", "codex-session-homes", "codex-attempt-homes"] {
                    homes.extend(children(io, self.home.join(".multicc").join(base))?);
                }
                walk(
                    io,
                    unique(homes)
                        .into_iter()
                        .flat_map(|h| [h.join("sessions"), h.join("archived_sessions")])
                        .collect(),
                    id,
                )
            }
            "opencode" => Ok(self.db_path.as_deref().and_then(|db| opencode(db, id))),
            "qoder" => projects(
                io,
                roots(&[
                    ".qoder-cn/projects",
                    ".qoder-cli/projects",
                    ".qoder/projects",
                ]),
                &[id, &jsonl],
            ),
            "commandcode" => projects(io, roots(&[".commandcode/projects"]), &[&jsonl]),
            "codebuddy" => {
                let mut dirs = roots(&[".codebuddy/projects"]);
                let isolated = crate::codebuddy_accounts::accounts_root(&self.home);
                for child in children(io, isolated)? {
                    if child
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".config"))
                    {
                        dirs.push(child.join("projects"));
                    }
                }
                projects(io, dirs, &[&jsonl])
            }
            "dsh" => projects(io, roots(&[".dsh/sessions"]), &[id]),
            _ => Ok(None),
        }
    }
}
