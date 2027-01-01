//! Live mirror of each session's workflow-guard step, as the worker pod
//! reports it.
//!
//! The guard in the pod decides; this only stores the last
//! snapshot, broadcasts changes, and relays transition requests down.
//!
//! The in-process map is the fast path; the `guard_steps` table backs it so a
//! replica that missed the report still answers, and a forget reaches every
//! replica through `POST /internal/guard/forget`.

use std::sync::{Arc, OnceLock};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::guard_step::GuardTransitionRequest;
use cctui_proto::guard_step::{GuardAgain, GuardCalls, GuardStepState, STEP_EXITED};
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::notify_types::{self, NewNotification};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::auth::AuthContext;
use crate::bus::Bus;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::events::{self, Actor, Event, kind};

fn mirror() -> &'static DashMap<String, GuardStepState> {
    static MIRROR: OnceLock<DashMap<String, GuardStepState>> = OnceLock::new();
    MIRROR.get_or_init(DashMap::new)
}

static DURABLE: OnceLock<Durable> = OnceLock::new();

/// Body of `POST /internal/guard/forget`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardForget {
    pub session_id: String,
}

/// Carries a local forget to the other replicas.
pub trait ForgetRelay: Send + Sync {
    fn relay(&self, forget: GuardForget);
}

/// The table behind the mirror and the replicas a forget is sent to.
pub struct Durable {
    pool: PgPool,
    peers: Option<Arc<dyn ForgetRelay>>,
}

impl Durable {
    #[must_use]
    pub const fn new(pool: PgPool, peers: Option<Arc<dyn ForgetRelay>>) -> Self {
        Self { pool, peers }
    }

    fn persist_later(&self, session_id: String, state: GuardStepState) {
        let pool = self.pool.clone();
        let reported_at = Utc::now();
        tokio::spawn(async move {
            if let Err(err) = save(&pool, &session_id, &state, reported_at).await {
                tracing::warn!(%err, %session_id, "guard step not stored");
            }
        });
    }

    pub fn forget(&self, session_id: &str) {
        forget_local(session_id);
        if let Some(peers) = &self.peers {
            peers.relay(GuardForget { session_id: session_id.to_owned() });
        }
        let pool = self.pool.clone();
        let session_id = session_id.to_owned();
        tokio::spawn(async move {
            if let Err(err) = delete(&pool, &session_id).await {
                tracing::warn!(%err, %session_id, "guard step not removed");
            }
        });
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    pub async fn lookup(&self, session_id: &str) -> Option<GuardStepState> {
        if let Some(state) = get(session_id) {
            return Some(state);
        }
        load(&self.pool, session_id)
            .await
            .map_err(|err| tracing::warn!(%err, %session_id, "guard step read failed"))
            .ok()
            .flatten()
    }
}

/// Back the mirror with the `guard_steps` table and send forgets to `peers`.
pub fn init(durable: Durable) {
    let _ = DURABLE.set(durable);
}

/// Store the pod's snapshot and tell every client watching the session.
pub fn record_and_broadcast(bus: &Bus, session_id: String, state: GuardStepState) {
    record(session_id.clone(), state.clone());
    if let Some(durable) = DURABLE.get() {
        durable.persist_later(session_id.clone(), state.clone());
    }
    bus.publish_server(ServerEvent::GuardStepState { session_id, state });
}

/// Peer-ingest half of [`record_and_broadcast`]: must not re-publish.
pub fn record(session_id: String, state: GuardStepState) {
    mirror().insert(session_id, state);
}

#[must_use]
pub fn get(session_id: &str) -> Option<GuardStepState> {
    mirror().get(session_id).map(|s| s.clone())
}

/// Drop the step here, in the table and on every peer replica.
pub fn forget(session_id: &str) {
    match DURABLE.get() {
        Some(durable) => durable.forget(session_id),
        None => forget_local(session_id),
    }
}

/// Drop the step from this replica only; the receiving end of a peer forget.
pub fn forget_local(session_id: &str) {
    mirror().remove(session_id);
}

/// The step, read through to the table on a miss.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn lookup(session_id: &str) -> Option<GuardStepState> {
    match DURABLE.get() {
        Some(durable) => durable.lookup(session_id).await,
        None => get(session_id),
    }
}

/// Upsert the step unless a newer report landed first or the session is over.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn save(
    pool: &PgPool,
    session_id: &str,
    state: &GuardStepState,
    reported_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO guard_steps (session_id, state, reported_at)
         SELECT id, $2, $3 FROM sessions
          WHERE id = $1 AND ended_at IS NULL AND status <> 'archived'
         ON CONFLICT (session_id) DO UPDATE
            SET state = EXCLUDED.state, reported_at = EXCLUDED.reported_at
          WHERE guard_steps.reported_at <= EXCLUDED.reported_at",
    )
    .bind(session_id)
    .bind(sqlx::types::Json(state))
    .bind(reported_at)
    .execute(pool)
    .await?;
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn load(pool: &PgPool, session_id: &str) -> Result<Option<GuardStepState>, sqlx::Error> {
    let row: Option<sqlx::types::Json<GuardStepState>> =
        sqlx::query_scalar("SELECT state FROM guard_steps WHERE session_id = $1")
            .bind(session_id)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|json| json.0))
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn delete(pool: &PgPool, session_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM guard_steps WHERE session_id = $1")
        .bind(session_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The call the session is stuck on, as far as this replica knows.
#[must_use]
pub fn stuck_on(session_id: &str) -> Option<GuardAgain> {
    mirror().get(session_id).and_then(|state| state.stuck_on().cloned())
}

/// Raise a notice when the guard starts to refuse the same call again and again: one per session,
/// step and call. `machine_id` is the machine that reports `now`.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn notice_stuck<S: SessionsContext>(
    state: &S,
    machine_id: uuid::Uuid,
    session_id: &str,
    now: &GuardStepState,
) {
    let Some(again) = now.stuck_on() else { return };
    let same = |last: &GuardAgain| last.step == again.step && last.call == again.call;
    if stuck_on(session_id).is_some_and(|last| same(&last)) {
        return;
    }
    let key = format!("guard:{session_id}:{}:{}", again.step, again.call);
    let session: Result<Option<(Option<uuid::Uuid>, Option<String>)>, _> = sqlx::query_as(
        "SELECT COALESCE(m.user_id, s.user_id), s.session_name \
         FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
         WHERE s.id = $1 AND s.machine_uuid = $2 \
           AND NOT EXISTS (SELECT 1 FROM notifications WHERE session_id = $1 AND collapse_key = $3)",
    )
    .bind(session_id)
    .bind(machine_id)
    .bind(&key)
    .fetch_optional(state.pool())
    .await;
    match session {
        Ok(Some((Some(owner), name))) => {
            let name = name.unwrap_or_else(|| session_id.to_owned());
            state.alert(NewNotification {
                tags: Some("warning".to_owned()),
                collapse_key: Some(key),
                session_id: Some(session_id.to_owned()),
                body: Some(format!("{name}: step {}, {} times", again.step, again.times)),
                ..NewNotification::new(
                    owner,
                    notify_types::kind::SESSION_STUCK,
                    format!("Stopped by the guard: {}", again.call),
                )
            });
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(%err, %session_id, "guard notice not raised"),
    }
}

/// The state of a session that is over, from the counts its transcript keeps.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn from_transcript(
    pool: &PgPool,
    session_id: &str,
) -> Result<Option<GuardStepState>, sqlx::Error> {
    let calls: Option<sqlx::types::Json<GuardCalls>> = sqlx::query_scalar(
        "SELECT e.payload->'calls' FROM sessions s \
         JOIN LATERAL (SELECT payload FROM stream_events \
              WHERE session_id = s.id AND event_type = 'message' \
                AND payload->>'marker' = 'cctui/guard-watched' \
                AND jsonb_typeof(payload->'calls') = 'object' \
              ORDER BY created_at DESC LIMIT 1) e ON true \
         WHERE s.id = $1 AND (s.ended_at IS NOT NULL OR s.status IN ('inactive', 'archived'))",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(calls.map(|calls| GuardStepState {
        step: STEP_EXITED,
        calls: Some(GuardCalls { again: None, ..calls.0 }),
        ..GuardStepState::default()
    }))
}

/// `GET /api/v1/sessions/{id}/guard` — the mirrored step, `null` for a session whose pod runs no
/// guard (or has not reported yet). A session that is over answers with what was refused in it.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn guard_step<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<Json<Option<GuardStepState>>, AppError> {
    if let Some(live) = lookup(&session_id).await {
        return Ok(Json(Some(live)));
    }
    Ok(Json(from_transcript(state.pool(), &session_id).await?))
}

/// `POST /api/v1/sessions/{id}/guard/transition` — ask the pod's guard to
/// move. Mints a `command_id`; the guard's verdict comes back as a
/// `CommandResult` and the new step as a `GuardStepState` frame.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn guard_transition<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Json(req): Json<GuardTransitionRequest>,
) -> Result<(StatusCode, Json<cctui_proto::api::SpawnResponse>), AppError> {
    let step = req.step.trim().to_owned();
    if step.is_empty() || !(step.eq_ignore_ascii_case("exit") || step.parse::<u32>().is_ok()) {
        return Err(AppError::bad_request("step must be a number or `exit`"));
    }
    let command_id = uuid::Uuid::new_v4();
    if let Err(err) = events::record_now(
        &state,
        Event::new(kind::SESSION_GUARD_TRANSITION, Actor::User(ctx.user_id))
            .session(&session_id)
            .detail(serde_json::json!({ "command_id": command_id, "step": step })),
    )
    .await
    {
        tracing::warn!(%err, session_id = %session_id, "lifecycle event insert failed");
    }
    let dispatch = crate::ws::send_tracked(
        &state,
        &session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::GuardTransition {
            local_id: session_id.clone(),
            step: step.clone(),
            command_id: Some(command_id),
        },
    )
    .await;
    if let Err(err) = dispatch {
        state.pending_commands().remove(&command_id);
        tracing::warn!(%session_id, %err, "guard transition dispatch failed");
        return Err(crate::ws::undelivered(&err, "transition"));
    }
    tracing::info!(%session_id, %command_id, %step, "guard transition requested");
    Ok(crate::ws::dispatched(command_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::NoopTransport;

    fn snapshot(step: i64) -> GuardStepState {
        GuardStepState {
            step,
            title: "Implement".into(),
            transitions: vec![3],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_report_is_stored_and_broadcast_to_the_session() {
        let bus = Bus::new(Box::new(NoopTransport));
        let mut rx = bus.subscribe_server();
        record_and_broadcast(&bus, "guard-s1".into(), snapshot(2));
        assert_eq!(get("guard-s1"), Some(snapshot(2)));

        let frame = rx.recv().await.unwrap();
        match frame.event.as_ref() {
            ServerEvent::GuardStepState { session_id, state } => {
                assert_eq!(session_id, "guard-s1");
                assert_eq!(state.step, 2);
                assert_eq!(state.transitions, vec![3]);
            }
            other => panic!("expected GuardStepState, got {other:?}"),
        }
        assert!(frame.json.contains(r#""type":"guard_step_state""#));

        record_and_broadcast(&bus, "guard-s1".into(), snapshot(3));
        assert_eq!(get("guard-s1").unwrap().step, 3, "the newest report wins");
        forget("guard-s1");
        assert_eq!(get("guard-s1"), None);
    }

    #[test]
    fn a_peer_report_is_stored() {
        record("guard-peer".into(), snapshot(4));
        assert_eq!(get("guard-peer"), Some(snapshot(4)));
        forget("guard-peer");
        assert_eq!(get("guard-peer"), None);
    }

    #[derive(Default)]
    struct RecordingPeers(std::sync::Mutex<Vec<GuardForget>>);

    impl ForgetRelay for RecordingPeers {
        fn relay(&self, forget: GuardForget) {
            self.0.lock().unwrap().push(forget);
        }
    }

    #[tokio::test]
    async fn a_forget_reaches_the_peers_and_a_peer_forget_does_not_loop_back() {
        let peers = Arc::new(RecordingPeers::default());
        let durable =
            Durable::new(PgPool::connect_lazy("postgres://invalid").unwrap(), Some(peers.clone()));
        record("guard-relay".into(), snapshot(2));
        durable.forget("guard-relay");
        assert_eq!(get("guard-relay"), None);
        assert_eq!(
            *peers.0.lock().unwrap(),
            vec![GuardForget { session_id: "guard-relay".into() }]
        );

        record("guard-relay".into(), snapshot(2));
        forget_local("guard-relay");
        assert_eq!(get("guard-relay"), None);
        assert_eq!(peers.0.lock().unwrap().len(), 1, "a peer's forget is not re-broadcast");
    }
}
