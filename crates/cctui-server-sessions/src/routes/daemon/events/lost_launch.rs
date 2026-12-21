use cctui_proto::adapter::EndReason;
use cctui_server_kernel::dispatch_types::Launch;

use super::session::{persist_failed_spawn, publish_session_ended, record_session_ended};
use crate::context::SessionsContext;

/// Tells the requester a launch the daemon never answered is lost, the way a
/// daemon refusal is told: the failed session row, `session_ended`, the
/// follow-up op and the `command_result` frame.
///
/// The inbox batch is left to its own unconfirmed deadline: a silent daemon may
/// still have run the spawn, and a refusal verdict would redeliver it.
pub async fn surface<S: SessionsContext>(state: &S, launch: &Launch, detail: &str) {
    let command_id = launch.command_id;
    tracing::warn!(%command_id, machine_id = %launch.machine_id, detail, "machine launch lost");
    if let Err(e) = crate::followup_op::fail_launch(state, command_id, detail).await {
        tracing::error!(%command_id, "db error (lost follow-up launch): {e}");
    }
    state.pending_commands().remove(&command_id);
    let row = launch.failed_row();
    let reason = EndReason::SpawnFailed { detail: detail.to_owned() };
    match persist_failed_spawn(state.pool(), &row, &reason).await {
        Ok(true) => {
            publish_session_ended(state, &row.session_id, &reason);
            record_session_ended(state, &row.session_id, row.machine_id, row.user_id, &reason);
        }
        Ok(false) => {}
        Err(e) => tracing::error!(%command_id, "db error (lost launch): {e}"),
    }
    state.bus().publish_server(cctui_proto::ws::ServerEvent::CommandResult {
        command_id: command_id.to_string(),
        ok: false,
        error: Some(detail.to_owned()),
        session_id: Some(row.session_id),
    });
}
