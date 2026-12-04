//! Write the source cursor and accepted events together before acknowledging them.
use super::{Binding, Failure, Incoming, Platform};
use multicc_core::state_file;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, path::PathBuf, sync::Arc};
use tokio::sync::{Mutex, Notify};

const PENDING_LIMIT: usize = 128;
const RECENT_LIMIT: usize = 4096;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Pending {
    pub event: Incoming,
    reply: Option<String>,
    #[serde(default)]
    pub sent: usize,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct State {
    cursor: String,
    recent: VecDeque<String>,
    pending: VecDeque<Pending>,
}

#[derive(Clone)]
pub(super) struct Inbox {
    file: PathBuf,
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    pub binding: Binding,
}

impl Inbox {
    pub async fn open(file: PathBuf, binding: Binding) -> Result<Self, Failure> {
        let state = match tokio::fs::read(&file).await {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|_| Failure("invalid channel inbox"))?
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(_) => return Err(Failure("cannot read channel inbox")),
        };
        Ok(Self {
            file,
            state: Arc::new(Mutex::new(state)),
            changed: Arc::new(Notify::new()),
            binding,
        })
    }

    pub async fn cursor(&self) -> String {
        self.state.lock().await.cursor.clone()
    }

    async fn change(
        &self,
        update: impl FnOnce(&mut State) -> Result<bool, Failure>,
    ) -> Result<(), Failure> {
        let mut current = self.state.clone().lock_owned().await;
        let mut next = current.clone();
        if !update(&mut next)? {
            return Ok(());
        }
        let file = self.file.clone();
        tokio::task::spawn_blocking(move || {
            let bytes =
                serde_json::to_vec(&next).map_err(|_| Failure("cannot encode channel inbox"))?;
            use state_file::WriteStage;
            let result = state_file::write_bytes_atomic_traced(&file, &bytes, 0o600, 0o700);
            if !result.as_ref().is_err_and(|failure| {
                !matches!(
                    failure.stage,
                    WriteStage::ChmodTarget
                        | WriteStage::OpenDirectory
                        | WriteStage::FsyncDirectory
                )
            }) {
                *current = next;
            }
            result.map_err(|_| Failure("cannot persist channel inbox"))
        })
        .await
        .map_err(|_| Failure("channel inbox writer stopped"))?
    }

    pub async fn push(
        &self,
        platform: Platform,
        events: Vec<Incoming>,
        cursor: Option<String>,
    ) -> Result<(), Failure> {
        let binding = &self.binding;
        self.change(|state| {
            let mut changed = false;
            for event in events {
                if !binding.permits(&event) {
                    continue;
                }
                let key = event.key(platform);
                if state.recent.contains(&key)
                    || state.pending.iter().any(|item| item.event.id == event.id)
                {
                    continue;
                }
                if state.pending.len() >= PENDING_LIMIT {
                    return Err(Failure("channel inbox is full"));
                }
                state.pending.push_back(Pending {
                    event,
                    reply: None,
                    sent: 0,
                });
                changed = true;
            }
            if let Some(cursor) = cursor.filter(|cursor| *cursor != state.cursor) {
                state.cursor = cursor;
                changed = true;
            }
            Ok(changed)
        })
        .await?;
        self.changed.notify_one();
        Ok(())
    }

    pub async fn next(&self) -> Pending {
        loop {
            let changed = self.changed.notified();
            if let Some(event) = self.state.lock().await.pending.front().cloned() {
                return event;
            }
            changed.await;
        }
    }

    pub async fn reply(&self, id: &str, text: String) -> Result<(), Failure> {
        self.change(|state| {
            head(state, id)?.reply = Some(text);
            Ok(true)
        })
        .await
    }

    pub async fn advance(&self, id: &str) -> Result<(), Failure> {
        self.change(|state| {
            head(state, id)?.sent += 1;
            Ok(true)
        })
        .await
    }

    pub async fn finish(&self, platform: Platform, id: &str) -> Result<(), Failure> {
        self.change(|state| {
            let key = head(state, id)?.event.key(platform);
            state.pending.pop_front();
            state.recent.push_back(key);
            while state.recent.len() > RECENT_LIMIT {
                state.recent.pop_front();
            }
            Ok(true)
        })
        .await
    }

    pub async fn drained_write(&self) {
        drop(self.state.lock().await);
    }
}

fn head<'a>(state: &'a mut State, id: &str) -> Result<&'a mut Pending, Failure> {
    state
        .pending
        .front_mut()
        .filter(|item| item.event.id == id)
        .ok_or(Failure("channel inbox changed"))
}

impl Pending {
    pub fn text(&self) -> Option<&str> {
        self.reply.as_deref()
    }
}
