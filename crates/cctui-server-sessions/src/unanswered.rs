//! Replies a daemon was sent and never answered.
//!
//! A machine that drops off the network counts as connected for another minute, and what is sent
//! to it meanwhile goes into the dead connection. Once it has connected anew the reply goes out
//! again, under the id it had: the daemon gives an id to the agent once, whether the first copy
//! arrived or not.
//!
//! Each server repeats what it sent itself. What it sent before it restarted is not repeated.

use std::time::Duration;

use crate::context::SessionsContext;
use cctui_server_kernel::commands;

/// Whether the daemon of `session_id` connected anew within `since`, may still have the session, and
/// knows a repeat. A connection is written down a moment after it takes commands, hence the second.
/// The daemons that share the `dispatch` machine can't be told apart. Since 0.36.0 a daemon knows a
/// repeat, and `session_purge` says that it is from 0.37.0 at least.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn relinked(pool: &sqlx::PgPool, session_id: &str, since: Duration) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions s JOIN machines m ON m.id = s.machine_uuid \
                          JOIN events e ON e.machine_id = m.id \
                 WHERE s.id = $1 AND m.kind <> 'dispatch' AND m.session_purge \
                   AND s.status <> 'archived' \
                   AND (s.ended_at IS NULL OR s.end_reason IN ('daemon_lost', 'machine_offline')) \
                   AND e.kind = $3 \
                   AND e.occurred_at > now() - make_interval(secs => $2) + interval '1 second')",
    )
    .bind(session_id)
    .bind(since.as_secs_f64())
    .bind(cctui_server_kernel::events::kind::MACHINE_DAEMON_CONNECTED)
    .fetch_one(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    for (command_id, reply) in commands::unanswered(state.pending_commands()) {
        match relinked(state.pool(), &reply.session_id, reply.sent.elapsed()).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                tracing::warn!(%command_id, "looking for a new connection failed: {e}");
                continue;
            }
        }
        // Whose words they are isn't kept: to take back what was allowed is the safe side.
        crate::lending::others_speak(state.bus(), &reply.session_id, None);
        let sent = std::time::Instant::now();
        match crate::bus::dispatch(state, &reply.session_id, reply.command).await {
            Ok(()) => {
                tracing::info!(session_id = %reply.session_id, %command_id, "sent again: its connection was lost");
                commands::sent_again(state.pending_commands(), command_id, sent);
            }
            Err(e) => tracing::debug!(%command_id, "not sent again yet: {e}"),
        }
    }
}
