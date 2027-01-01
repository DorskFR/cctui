use cctui_proto::bandwidth::BandwidthSummary;
use cctui_proto::ws::{DaemonFrameDown, DaemonFrameUp};
use uuid::Uuid;

use super::reconcile::archived_jobs;
use crate::context::SessionsContext;

pub(super) fn on_heartbeat<S: SessionsContext>(state: &S, machine_id: Uuid, frame: DaemonFrameUp) {
    let DaemonFrameUp::Heartbeat {
        bandwidth,
        update_hook,
        resources,
        claude_jobs,
        harness,
        mark_acks,
        auth_recovery,
        transcript_audit,
        session_purge,
        blob_fetch,
        ..
    } = frame
    else {
        return;
    };
    note_capability_support(state.mark_ack_daemons(), machine_id, mark_acks);
    note_capability_support(state.auth_recovery_daemons(), machine_id, auth_recovery);
    state.machine_liveness_record_and_broadcast(
        machine_id,
        cctui_proto::models::MachineLiveness::Online,
    );
    if let Some(bandwidth) = &bandwidth {
        detect_divergence(state, machine_id, bandwidth.event_bytes());
    }
    let state = state.clone();
    tokio::spawn(async move {
        let updates = handles_updates(state.config().features);
        // A daemon too old to advertise omits the field; leave the stored
        // flag alone rather than reading silence as "no hook".
        if let Some(has_hook) = update_hook
            && updates
        {
            state.record_hook_flag(machine_id, has_hook).await;
        }
        if let Err(err) = sqlx::query("UPDATE machines SET last_seen_at = now() WHERE id = $1")
            .bind(machine_id)
            .execute(state.pool())
            .await
        {
            tracing::warn!(%err, %machine_id, "heartbeat last_seen_at bump failed");
        }
        record_transcript_audit(state.pool(), machine_id, transcript_audit == Some(true)).await;
        record_session_purge(state.pool(), machine_id, session_purge == Some(true)).await;
        if record_blob_fetch(state.pool(), machine_id, Some(blob_fetch == Some(true))).await {
            // A start with large files waited for this.
            crate::inbox::deliver::wake_machine(&state, machine_id);
        }
        if let Some(bandwidth) = bandwidth {
            persist_bandwidth(&state, machine_id, &bandwidth).await;
        }
        if let Some(resources) = resources
            && records_resources(state.config().features)
        {
            state.machine_resources_record_and_broadcast(machine_id, resources).await;
        }
        // Only a daemon that reports its jobs can parse the reply.
        if let Some(shorts) = claude_jobs {
            reconcile_claude_jobs(&state, machine_id, &shorts).await;
        }
        if let Some(report) = harness
            && updates
        {
            state.on_heartbeat(machine_id, &report).await;
        }
    });
}

const fn handles_updates(features: cctui_proto::features::FeatureSet) -> bool {
    features.contains(cctui_proto::features::Feature::SelfUpdate)
}

/// Host snapshots feed the machine resource view, which is part of `machine_spawn`.
const fn records_resources(features: cctui_proto::features::FeatureSet) -> bool {
    features.contains(cctui_proto::features::Feature::MachineSpawn)
}

/// Persisted rather than kept per pod: the privacy scan that reads it may run
/// on a replica that does not hold this daemon's socket.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
async fn record_transcript_audit(pool: &sqlx::PgPool, machine_id: Uuid, supported: bool) {
    if let Err(err) = sqlx::query(
        "UPDATE machines SET transcript_audit = $2 \
         WHERE id = $1 AND transcript_audit IS DISTINCT FROM $2",
    )
    .bind(machine_id)
    .bind(supported)
    .execute(pool)
    .await
    {
        tracing::debug!(%err, %machine_id, "transcript audit flag not recorded");
    }
}

/// Whether the daemon fetches files that a frame only names; its silence in a heartbeat is a no,
/// and `None` is a daemon that has not sent one yet. Returns whether that is news.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn record_blob_fetch(
    pool: &sqlx::PgPool,
    machine_id: Uuid,
    supported: Option<bool>,
) -> bool {
    let done = sqlx::query(
        "UPDATE machines SET blob_fetch = $2 \
         WHERE id = $1 AND blob_fetch IS DISTINCT FROM $2",
    )
    .bind(machine_id)
    .bind(supported)
    .execute(pool)
    .await;
    match done {
        Ok(done) => done.rows_affected() > 0,
        Err(err) => {
            tracing::debug!(%err, %machine_id, "blob fetch flag not recorded");
            false
        }
    }
}

/// Whether the daemon can delete a session's files; silence is a no.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn record_session_purge(pool: &sqlx::PgPool, machine_id: Uuid, supported: bool) {
    if let Err(err) = sqlx::query(
        "UPDATE machines SET session_purge = $2 \
         WHERE id = $1 AND session_purge IS DISTINCT FROM $2",
    )
    .bind(machine_id)
    .bind(supported)
    .execute(pool)
    .await
    {
        tracing::debug!(%err, %machine_id, "session purge flag not recorded");
    }
}

/// Track an explicitly advertised daemon capability. Silence withdraws support,
/// including when a machine reconnects with an older daemon.
fn note_capability_support(
    daemons: &dashmap::DashMap<Uuid, ()>,
    machine_id: Uuid,
    supported: Option<bool>,
) {
    if supported == Some(true) {
        daemons.insert(machine_id, ());
    } else {
        daemons.remove(&machine_id);
    }
}

/// Upsert the daemon's last-known per-subsystem byte counters. Fire-
/// and-forget: a failed write only loses one heartbeat's snapshot.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
async fn persist_bandwidth<S: SessionsContext>(state: &S, machine_id: Uuid, bw: &BandwidthSummary) {
    let res = sqlx::query(
        "INSERT INTO machine_bandwidth \
           (machine_id, forward, retransmit, backfill, self_update, blob_put, heartbeat, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now()) \
         ON CONFLICT (machine_id) DO UPDATE SET \
           forward = EXCLUDED.forward, retransmit = EXCLUDED.retransmit, \
           backfill = EXCLUDED.backfill, self_update = EXCLUDED.self_update, \
           blob_put = EXCLUDED.blob_put, heartbeat = EXCLUDED.heartbeat, updated_at = now()",
    )
    .bind(machine_id)
    .bind(i64::try_from(bw.forward).unwrap_or(i64::MAX))
    .bind(i64::try_from(bw.retransmit).unwrap_or(i64::MAX))
    .bind(i64::try_from(bw.backfill).unwrap_or(i64::MAX))
    .bind(i64::try_from(bw.self_update).unwrap_or(i64::MAX))
    .bind(i64::try_from(bw.blob_put).unwrap_or(i64::MAX))
    .bind(i64::try_from(bw.heartbeat).unwrap_or(i64::MAX))
    .execute(state.pool())
    .await;
    if let Err(err) = res {
        tracing::warn!(%err, %machine_id, "machine_bandwidth upsert failed");
    }
}

/// The 2026-07-21 failure signature: reported upload bytes climb while
/// persisted `stream_events` inserts don't. In-memory, cheap, piggybacked on the
/// heartbeat; an ERROR is the alert glitchtip forwards.
fn detect_divergence<S: SessionsContext>(state: &S, machine_id: Uuid, upload_bytes: u64) {
    let inserts = state.machine_event_inserts().get(&machine_id).map_or(0, |v| *v);
    if let Some(d) = state.divergence_tracker().observe(machine_id, upload_bytes, inserts) {
        tracing::error!(
            %machine_id,
            upload_bytes = d.upload_bytes,
            prev_upload_bytes = d.prev_upload_bytes,
            insert_count = d.insert_count,
            "upload/insert divergence — daemon uploading bytes with no new persisted \
             stream_events",
        );
    }
}

/// Answer a heartbeat's `claude_jobs` with the archived subset, if any.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
async fn reconcile_claude_jobs<S: SessionsContext>(state: &S, machine_id: Uuid, shorts: &[String]) {
    if shorts.is_empty() {
        return;
    }
    let session_ids = match archived_jobs(state.pool(), machine_id, shorts).await {
        Ok(ids) => ids,
        Err(err) => {
            tracing::warn!(%err, %machine_id, "archived job lookup failed");
            return;
        }
    };
    if session_ids.is_empty() {
        return;
    }
    // Comes with every heartbeat while a job stays. The daemon logs why it could not remove it.
    tracing::debug!(%machine_id, count = session_ids.len(), "archived sessions still have claude jobs");
    if let Err(err) =
        state.bus().command_daemon(machine_id, DaemonFrameDown::ArchivedJobs { session_ids }).await
    {
        tracing::warn!(%err, %machine_id, "could not send ArchivedJobs");
    }
}

#[cfg(test)]
mod tests {
    use super::{handles_updates, note_capability_support, records_resources};
    use cctui_proto::features::{Feature, FeatureSet};

    #[test]
    fn harness_reports_and_hook_flags_are_handled_only_with_self_update_on() {
        assert!(handles_updates(FeatureSet::all()));
        assert!(!handles_updates(FeatureSet::all().without(Feature::SelfUpdate)));
        assert!(!handles_updates(FeatureSet::none()));
    }

    #[test]
    fn host_snapshots_are_kept_only_with_machine_spawn_on() {
        assert!(records_resources(FeatureSet::all()));
        assert!(!records_resources(FeatureSet::all().without(Feature::MachineSpawn)));
        assert!(!records_resources(FeatureSet::none()));
    }

    #[test]
    fn only_an_explicit_advertisement_marks_a_daemon_capable() {
        let daemons = dashmap::DashMap::new();
        let machine = uuid::Uuid::new_v4();

        note_capability_support(&daemons, machine, None);
        assert!(!daemons.contains_key(&machine), "an old daemon's silence is not support");

        note_capability_support(&daemons, machine, Some(true));
        assert!(daemons.contains_key(&machine));

        note_capability_support(&daemons, machine, None);
        assert!(!daemons.contains_key(&machine), "a downgrade withdraws support");

        note_capability_support(&daemons, machine, Some(true));
        note_capability_support(&daemons, machine, Some(false));
        assert!(!daemons.contains_key(&machine));
    }
}
