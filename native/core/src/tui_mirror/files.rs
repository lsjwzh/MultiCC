use crate::js::{js_to_string, json_parse, truthy_opt};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

pub fn first_line(path: &Path) -> io::Result<String> {
    let mut line = Vec::new();
    BufReader::new(File::open(path)?)
        .take(4 * 1024 * 1024)
        .read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "rollout session_meta line is missing or too large",
        ));
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}
fn resolved(path: &Path) -> Option<PathBuf> {
    let absolute = std::env::current_dir().ok()?.join(path);
    let mut result = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            other => result.push(other),
        }
    }
    Some(result)
}
fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => resolved(left)
            .zip(resolved(right))
            .is_some_and(|(a, b)| a == b),
    }
}
pub fn find(root: &Path, cwd: &Path, id: Option<&str>, since: f64) -> Option<PathBuf> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let mut stack = vec![(root.to_owned(), true)];
    let mut files = vec![];
    while let Some((path, directory)) = stack.pop() {
        if directory {
            let Ok(entries) = fs::read_dir(path) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries.into_iter().rev() {
                if let Ok(t) = e.file_type() {
                    if t.is_dir() || t.is_file() {
                        stack.push((e.path(), t.is_dir()));
                    }
                }
            }
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            if let Ok(m) = fs::metadata(&path).and_then(|m| m.modified()) {
                let ms = match m.duration_since(UNIX_EPOCH) {
                    Ok(d) => d.as_secs() as f64 * 1000. + f64::from(d.subsec_nanos()) / 1e6,
                    Err(e) => -e.duration().as_secs_f64() * 1000.,
                };
                files.push((ms >= since, ms, path));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)));
    files.into_iter().find_map(|(_, _, path)| {
        let meta = json_parse(&first_line(&path).ok()?).ok()?;
        if meta.get("type") != Some(&"session_meta".into()) {
            return None;
        }
        let p = meta.get("payload")?;
        let value = |name| p.get(name).map(|v| js_to_string(v).to_string_lossy());
        let matched = if let Some(id) = id.filter(|s| !s.is_empty()) {
            let key = if truthy_opt(p.get("id")) {
                "id"
            } else {
                "session_id"
            };
            p.get(key) == Some(&id.into())
        } else {
            same_path(Path::new(&value("cwd").unwrap_or_default()), cwd)
        };
        matched.then_some(path)
    })
}
#[derive(Default)]
pub struct Cursor {
    pub file: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
}
impl Cursor {
    /// Commit the byte position only after a successful read. An unfinished
    /// multibyte character remains in partial until the record is complete.
    pub fn read(
        &mut self,
        root: &Path,
        cwd: &Path,
        id: Option<&str>,
        since: f64,
    ) -> io::Result<Option<String>> {
        if self.file.is_none() {
            self.file = find(root, cwd, id, since);
        }
        let Some(path) = &self.file else {
            return Ok(None);
        };
        if fs::metadata(path)?.len() <= self.offset {
            return Ok(Some(String::new()));
        }
        let mut f = File::open(path)?;
        f.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = vec![];
        f.read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        let end = bytes.iter().rposition(|c| *c == b'\n').map(|i| i + 1);
        match end {
            Some(end) => {
                self.partial.extend_from_slice(&bytes[..end]);
                let complete = String::from_utf8_lossy(&self.partial).into_owned();
                self.partial.clear();
                self.partial.extend_from_slice(&bytes[end..]);
                Ok(Some(complete))
            }
            None => {
                self.partial.extend(bytes);
                Ok(Some(String::new()))
            }
        }
    }
}
