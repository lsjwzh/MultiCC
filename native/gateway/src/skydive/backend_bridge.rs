use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendNotice {
    pub kind: String,
    pub session_id: String,
    pub title: String,
    pub summary: String,
}

#[derive(Clone)]
pub struct BackendBridge {
    sender: broadcast::Sender<BackendNotice>,
}

impl Default for BackendBridge {
    fn default() -> Self {
        let (sender, _) = broadcast::channel(64);
        Self { sender }
    }
}

impl BackendBridge {
    pub fn subscribe(&self) -> broadcast::Receiver<BackendNotice> {
        self.sender.subscribe()
    }

    pub fn publish(&self, notice: BackendNotice) {
        let _ = self.sender.send(notice);
    }
}
