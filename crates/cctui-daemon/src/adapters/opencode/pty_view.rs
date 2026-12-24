//! `OpenCode`'s live view: the adapter-neutral ring viewer, fed by the session
//! driver's `SessionCommand::Diagnose` snapshot.

use super::session::LiveRegistry;
pub(super) use crate::adapters::ring_view::PtyWatchPump;
use crate::adapters::ring_view::{SnapshotSource, TrafficSnapshot};

impl SnapshotSource for LiveRegistry {
    async fn snapshot(&self, local_id: &str) -> Option<TrafficSnapshot> {
        let snap = super::session_snapshot(self, local_id).await?;
        Some(TrafficSnapshot {
            protocol_errors: snap.protocol_errors,
            stderr_tail: snap.stderr_tail,
            rpc_tail: snap.rpc_tail,
        })
    }
}
