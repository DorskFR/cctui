use cctui_proto::adapter::EndReason;
use cctui_server_kernel::dispatch_types::Launch;

use super::session::{TranscriptJournal, publish_session_ended, record_session_ended};
use crate::context::SessionsContext;

/// Report a missed launch deadline to the requester. The durable launch and
/// its follow-up can still be reconciled by an authenticated registration.
pub async fn surface<S: SessionsContext>(state: &S, launch: &Launch) {
    let detail = cctui_server_kernel::dispatch_types::LAUNCH_NEVER_ANSWERED;
    let command_id = launch.command_id;
    tracing::warn!(%command_id, machine_id = %launch.machine_id, detail, "machine launch lost");
    state.pending_commands().remove(&command_id);
    let row = launch.failed_row();
    let reason = EndReason::SpawnFailed { detail: detail.to_owned() };
    let ended = match crate::lifecycle::persist_timed_out_spawn(
        state.pool(),
        &TranscriptJournal,
        &row,
        command_id,
    )
    .await
    {
        Ok(ended) => ended,
        Err(e) => {
            tracing::error!(%command_id, "db error (lost launch): {e}");
            false
        }
    };
    if state
        .machine_launches_find(&command_id.to_string(), None)
        .await
        .is_ok_and(|current| current.is_some_and(|launch| launch.state != "delivery_failed"))
    {
        return;
    }
    if ended {
        publish_session_ended(state, &row.session_id, &reason);
        record_session_ended(state, &row.session_id, row.machine_id, row.user_id, &reason);
    }
    state.bus().publish_server(cctui_proto::ws::ServerEvent::CommandResult {
        command_id: command_id.to_string(),
        ok: false,
        error: Some(detail.to_owned()),
        session_id: Some(row.session_id),
    });
}
