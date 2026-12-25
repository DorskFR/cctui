//! Codex's live view: the adapter-neutral ring viewer, fed by the app-server
//! driver's `SessionCommand::Diagnose` snapshot.

use tokio::sync::mpsc;

use super::app_server::{LiveSessionRegistry, SessionCommand};
pub(super) use crate::adapters::ring_view::PtyWatchPump;
use crate::adapters::ring_view::{POLL_INTERVAL, SnapshotSource, TrafficSnapshot};

impl SnapshotSource for LiveSessionRegistry {
    async fn snapshot(&self, local_id: &str) -> Option<TrafficSnapshot> {
        let tx = self.lock().await.get(local_id).cloned()?;
        if !super::app_server::reads_commands(&tx) {
            return None;
        }
        let (reply, mut rx) = mpsc::channel(1);
        tx.send(SessionCommand::Diagnose { reply }).await.ok()?;
        let snap = tokio::time::timeout(POLL_INTERVAL, rx.recv()).await.ok().flatten()?;
        Some(TrafficSnapshot {
            protocol_errors: snap.protocol_errors,
            stderr_tail: snap.stderr_tail,
            rpc_tail: snap.rpc_tail,
        })
    }
}
