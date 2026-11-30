mod history;
mod projection;
use crate::event_push_ports::util::*;
use multicc_core::tui_mirror::{self, files};
use napi::Error;
use napi_derive::napi;
use std::path::Path;

#[napi]
pub fn tui_validate(env: Env, opts: Unknown<'_>) -> Result<sys::napi_value> {
    let v = L::new(&env, opts);
    let mode = v.get(c"experimentalMode")?;
    let reply = if !mode.truthy()? {
        fields(v, &[("ok", flag(v, true)?), ("mode", null(v)?)])?
    } else {
        let error = if !mode.is_string("tui-chat-mirror")? {
            Some("unknown experimentalMode")
        } else if !v.get(c"enabled")?.truthy()? {
            Some("MULTICC_EXPERIMENT_TUI_CHAT=1 is required for tui-chat-mirror")
        } else if !v.get(c"cli")?.is_string("codex")? || !v.get(c"kind")?.is_string("chat")? {
            Some("tui-chat-mirror requires cli=codex and kind=chat")
        } else {
            None
        };
        match error {
            Some(error) => fields(v, &[("ok", flag(v, false)?), ("error", text(v, error)?)])?,
            None => fields(v, &[("ok", flag(v, true)?), ("mode", mode)])?,
        }
    };
    Ok(reply.raw())
}
#[napi]
pub fn tui_project(
    env: Env,
    ports: Unknown<'_>,
    record: Unknown<'_>,
    turn: Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let state = fields(ports, &[("ports", ports)])?;
    Ok(projection::project(state, L::new(&env, record), L::new(&env, turn))?.raw())
}
#[napi]
pub fn tui_pane_status(pane: String, has_rollout: bool) -> String {
    tui_mirror::pane_status(&pane, has_rollout).into()
}
#[napi]
pub fn tui_first_line(path: String) -> Result<String> {
    files::first_line(Path::new(&path)).map_err(|e| Error::from_reason(e.to_string()))
}
#[napi]
pub fn tui_find(root: String, cwd: String, id: Option<String>, since: f64) -> Option<String> {
    files::find(Path::new(&root), Path::new(&cwd), id.as_deref(), since)
        .map(|p| p.to_string_lossy().into_owned())
}
#[napi]
pub struct TuiRolloutReader {
    root: String,
    cwd: String,
    since: f64,
    cursor: std::sync::Arc<std::sync::Mutex<files::Cursor>>,
}
#[napi]
impl TuiRolloutReader {
    #[napi(constructor)]
    pub fn new(root: String, cwd: String, since: f64) -> Self {
        Self {
            root,
            cwd,
            since,
            cursor: Default::default(),
        }
    }
    #[napi]
    pub async fn read(&self, id: Option<String>) -> Result<Option<String>> {
        let cursor = self.cursor.clone();
        let root = self.root.clone();
        let cwd = self.cwd.clone();
        let since = self.since;
        tokio::task::spawn_blocking(move || {
            let mut cursor = cursor
                .lock()
                .map_err(|_| Error::from_reason("rollout reader lock failed"))?;
            cursor
                .read(Path::new(&root), Path::new(&cwd), id.as_deref(), since)
                .map_err(|e| Error::from_reason(e.to_string()))
        })
        .await
        .map_err(|e| Error::from_reason(e.to_string()))?
    }
}
