use axum::http::StatusCode;
use cctui_proto::api::auto_followup::SendFollowup;
use cctui_server_sessions::auto_followup;
use cctui_server_voice::context::VoiceContext;
use cctui_server_voice::desk::Named;
use cctui_server_voice::speech::{SpeechClient, SpeechConfig};
use cctui_server_voice::{Delivery, Heir};
use uuid::Uuid;

use crate::state::AppState;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::bus::BusError;
use cctui_server_kernel::error::AppError;

const HAND_OVER_WAIT_SECS: i64 = 600;
const HAND_OVER_LOOK: std::time::Duration = std::time::Duration::from_secs(1);

impl VoiceContext for AppState {
    async fn authorize_reply(&self, ctx: &AuthContext, session_id: &str) -> Result<(), AppError> {
        cctui_server_sessions::routes::sessions::authorize_reply(self, ctx, session_id).await
    }

    async fn voice_reply(
        &self,
        ctx: &AuthContext,
        session_id: &str,
        content: String,
    ) -> Result<Delivery, AppError> {
        let auto = SendFollowup::Auto;
        let routed = auto_followup::route(self, Some(ctx), session_id, auto, &content, None).await;
        let op = match routed {
            Ok(None) => {
                let (content, taken) =
                    cctui_server_sessions::cold_hold::fold(self, session_id, content).await;
                let (_, sent) = cctui_server_sessions::ws::dispatch_reply(
                    self, session_id, content, None, None,
                )
                .await;
                cctui_server_sessions::cold_hold::folded(self, taken, sent.is_ok()).await;
                return sent
                    .map(|()| Delivery::Sent)
                    .map_err(|e| AppError::new(StatusCode::BAD_GATEWAY, e.to_string()));
            }
            Ok(Some(followed)) => Some(followed.followup_id),
            Err(AppError::Status(StatusCode::CONFLICT, _)) => None,
            Err(e) => return Err(e),
        };
        let kept = store(&self.pool, session_id, &content, op).await?;
        // Not in the voice socket: it may close before the follow-up is there.
        tokio::spawn(hand_over(self.clone(), kept));
        Ok(Delivery::Handed)
    }

    async fn dispatch_interrupt(&self, session_id: &str, user_id: Uuid) -> Result<Uuid, AppError> {
        cctui_server_sessions::routes::sessions::dispatch_interrupt(self, session_id, user_id).await
    }

    async fn voice_roster(&self, ctx: &AuthContext) -> Result<Vec<Named>, AppError> {
        Ok(roster(&self.pool, ctx.user_id).await?)
    }

    async fn voice_open_prompt(&self, session_id: &str) -> Option<bool> {
        let store = self.permission_store.read().await;
        if store.pending_plan(session_id).is_some() {
            return Some(true);
        }
        store.pending_ask(session_id).map(|_| false)
    }

    async fn voice_heir(&self, session_id: &str) -> Option<Heir> {
        heir(&self.pool, session_id).await.unwrap_or_else(|err| {
            tracing::warn!(%session_id, %err, "voice: could not look for a follow-up");
            None
        })
    }

    async fn set_daemon_text_watch(&self, session_id: &str, watch: bool) {
        cctui_server_sessions::ws::set_daemon_text_watch(self, session_id, watch).await;
    }

    async fn read_speech(&self) -> Result<(SpeechConfig, Option<String>), AppError> {
        crate::routes::server_settings::read_speech(&self.pool).await
    }

    async fn speech_client(&self) -> Result<SpeechClient, AppError> {
        crate::routes::server_settings::speech_client(self).await
    }
}

/// Where a message goes that a follow-up was to get.
#[derive(Debug, PartialEq, Eq)]
enum Destination {
    /// The follow-up has it as its first instruction.
    There,
    Session(String),
    /// The follow-up is still starting.
    Later,
}

/// `op` is the follow-up that took the message along; `None` when another one
/// was starting already.
async fn destination(
    pool: &sqlx::PgPool,
    session_id: &str,
    op: Option<Uuid>,
) -> Result<Destination, sqlx::Error> {
    let state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM session_followup_ops \
          WHERE source_session_id = $1 AND ($2::uuid IS NULL OR id = $2) \
          ORDER BY created_at DESC LIMIT 1",
    )
    .bind(session_id)
    .bind(op)
    .fetch_optional(pool)
    .await?;
    let here = || Destination::Session(session_id.to_owned());
    Ok(match state.as_deref() {
        Some("pending" | "queued") => Destination::Later,
        Some("registered") if op.is_some() => Destination::There,
        Some("registered") => {
            heir(pool, session_id).await?.map_or_else(here, |heir| Destination::Session(heir.to.id))
        }
        _ => here(),
    })
}

/// Keeps the message until the follow-up is there or has failed, in the
/// database: a restart in between must not lose it.
async fn store(
    pool: &sqlx::PgPool,
    session_id: &str,
    content: &str,
    op: Option<Uuid>,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO voice_handovers (session_id, followup_id, content) VALUES ($1, $2, $3) \
         RETURNING id",
    )
    .bind(session_id)
    .bind(op)
    .bind(content)
    .fetch_one(pool)
    .await
}

/// The words of a kept message, for one looker at a time. It stays kept until
/// it was sent: a looker that dies leaves it to the next one.
async fn lease(pool: &sqlx::PgPool, kept: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE voice_handovers SET leased_until = now() + interval '1 minute' \
          WHERE id = $1 AND (leased_until IS NULL OR leased_until < now()) RETURNING content",
    )
    .bind(kept)
    .fetch_optional(pool)
    .await
}

async fn unlease(pool: &sqlx::PgPool, kept: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE voice_handovers SET leased_until = NULL WHERE id = $1")
        .bind(kept)
        .execute(pool)
        .await
        .map(drop)
}

async fn forget(pool: &sqlx::PgPool, kept: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM voice_handovers WHERE id = $1")
        .bind(kept)
        .execute(pool)
        .await
        .map(drop)
}

#[derive(sqlx::FromRow)]
struct Kept {
    id: Uuid,
    session_id: String,
    followup_id: Option<Uuid>,
    overdue: bool,
    given_up: bool,
}

const KEPT_SQL: &str = "SELECT id, session_id, followup_id, \
     created_at < now() - $1::bigint * interval '1 second' AS overdue, \
     created_at < now() - interval '1 hour' AS given_up FROM voice_handovers";

/// A late message must not wake a session its user has closed in the meantime.
async fn archived(pool: &sqlx::PgPool, session_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND status = 'archived')",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
}

/// Delivers the message once its place is known. False while it is still kept:
/// the follow-up is starting, or nobody took the message yet.
async fn settle(state: &AppState, kept: &Kept) -> Result<bool, sqlx::Error> {
    let to = match destination(&state.pool, &kept.session_id, kept.followup_id).await? {
        Destination::Session(to) => Some(to),
        Destination::There => None,
        Destination::Later if !kept.overdue => return Ok(false),
        Destination::Later => {
            tracing::warn!(session_id = %kept.session_id, "voice: the follow-up is still not there");
            kept.followup_id.is_none().then(|| kept.session_id.clone())
        }
    };
    let Some(to) = to else {
        forget(&state.pool, kept.id).await?;
        return Ok(true);
    };
    if kept.given_up || archived(&state.pool, &to).await? {
        tracing::error!(session_id = %to, "voice: a kept message could not be delivered");
        forget(&state.pool, kept.id).await?;
        return Ok(true);
    }
    let Some(content) = lease(&state.pool, kept.id).await? else { return Ok(false) };
    if send(state, &to, kept.id, content).await? {
        forget(&state.pool, kept.id).await?;
        return Ok(true);
    }
    unlease(&state.pool, kept.id).await?;
    Ok(false)
}

/// Sends under the id of the kept message, so that a server that died between
/// [`turn_dedupe::confirm`] and [`forget`] does not make it two. One that died
/// before the confirmation does: twice is better than never.
async fn send(
    state: &AppState,
    to: &str,
    kept: Uuid,
    content: String,
) -> Result<bool, sqlx::Error> {
    use cctui_server_sessions::turn_dedupe::{self, Claim};
    let token = match turn_dedupe::claim(&state.pool, to, kept).await? {
        Claim::Granted { token } => token,
        Claim::AlreadyDispatched { .. } => return Ok(true),
        Claim::InFlight => return Ok(false),
    };
    let (command_id, sent) =
        cctui_server_sessions::ws::dispatch_reply(state, to, content, None, Some(kept)).await;
    match sent {
        Ok(()) => {
            turn_dedupe::confirm(&state.pool, to, kept, token, command_id).await?;
            Ok(true)
        }
        Err(BusError::Unanswered) => {
            tracing::warn!(session_id = %to, "voice: a kept message was sent, nobody confirmed it");
            turn_dedupe::confirm(&state.pool, to, kept, token, command_id).await?;
            Ok(true)
        }
        Err(err) => {
            tracing::warn!(session_id = %to, %err, "voice: a kept message was not delivered yet");
            turn_dedupe::release(&state.pool, to, kept, token).await?;
            Ok(false)
        }
    }
}

/// Sees to it that a message is delivered once, whatever becomes of the
/// follow-up. [`sweep`] goes on with it when this process ends first.
async fn hand_over(state: AppState, kept: Uuid) {
    loop {
        let row: Result<Option<Kept>, sqlx::Error> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("{KEPT_SQL} WHERE id = $2")))
                .bind(HAND_OVER_WAIT_SECS)
                .bind(kept)
                .fetch_optional(&state.pool)
                .await;
        let done = match row {
            Ok(Some(row)) => settle(&state, &row).await,
            Ok(None) => return,
            Err(err) => Err(err),
        };
        match done {
            Ok(true) => return,
            Ok(false) => {}
            Err(err) => tracing::warn!(%kept, %err, "voice: could not look for a follow-up"),
        }
        tokio::time::sleep(HAND_OVER_LOOK).await;
    }
}

/// The messages a server that is gone left behind.
pub async fn sweep(state: &AppState) {
    let left: Result<Vec<Kept>, sqlx::Error> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{KEPT_SQL} WHERE created_at < now() - interval '5 seconds' ORDER BY created_at LIMIT 100"
    )))
    .bind(HAND_OVER_WAIT_SECS)
    .fetch_all(&state.pool)
    .await;
    match left {
        Ok(left) => {
            for kept in &left {
                if let Err(err) = settle(state, kept).await {
                    tracing::warn!(kept = %kept.id, %err, "voice: a kept message stays kept");
                }
            }
        }
        Err(err) => tracing::warn!(%err, "voice: could not read the kept messages"),
    }
}

/// The newest registered follow-up of a session, and of that one, as long as
/// each was to replace the one before.
async fn heir(pool: &sqlx::PgPool, session_id: &str) -> Result<Option<Heir>, sqlx::Error> {
    let row: Option<(String, String, bool)> = sqlx::query_as(
        "WITH RECURSIVE line AS (\
           SELECT target_session_id AS id, 1 AS n FROM session_followup_ops \
            WHERE source_session_id = $1 AND state = 'registered' AND archive_source \
           UNION ALL \
           SELECT o.target_session_id, line.n + 1 FROM session_followup_ops o \
             JOIN line ON o.source_session_id = line.id \
            WHERE o.state = 'registered' AND o.archive_source AND line.n < 50) \
         SELECT s.id, COALESCE(s.session_name, ''), \
                (SELECT status = 'archived' FROM sessions WHERE id = $1) \
           FROM line JOIN sessions s ON s.id = line.id \
          WHERE s.status <> 'archived' ORDER BY line.n DESC, s.registered_at DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(id, name, archived)| Heir { to: Named { id, name, helper: false }, archived }))
}

/// The named sessions of a user a message can still reach.
async fn roster(pool: &sqlx::PgPool, user_id: Uuid) -> Result<Vec<Named>, sqlx::Error> {
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT id, session_name, EXISTS (SELECT 1 FROM sessions p WHERE p.id = s.parent_id \
                AND p.status NOT IN ('archived', 'ended', 'failed')) FROM sessions s \
          WHERE user_id = $1 AND btrim(COALESCE(session_name, '')) <> '' \
            AND status NOT IN ('archived', 'ended', 'failed', 'draft', 'queued') \
          ORDER BY last_heartbeat DESC NULLS LAST LIMIT 100",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id, name, helper)| Named { id, name, helper }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sweep sends the messages of the whole database through its own bus, other
    /// tests' included: tests that keep one run one at a time.
    static SWEEPS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn only_the_users_own_open_sessions_can_be_named() {
        let Some(url) = crate::routes::gateway::test_db_url("voice_roster") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let mut ids = Vec::new();
        for _ in 0..5 {
            let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
                &pool,
                "claude-code",
                "anthropic",
            )
            .await;
            ids.push(id);
        }
        let me: Uuid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
            .bind(&ids[0])
            .fetch_one(&pool)
            .await
            .unwrap();
        let rows =
            [("Backlog", "active"), ("Garden", "inactive"), ("Old", "archived"), (" ", "active")];
        for (i, (name, status)) in rows.into_iter().enumerate() {
            sqlx::query(
                "UPDATE sessions SET user_id = $2, session_name = $3, status = $4, \
                        last_heartbeat = now() - make_interval(mins => $5) WHERE id = $1",
            )
            .bind(&ids[i])
            .bind(me)
            .bind(name)
            .bind(status)
            .bind(i32::try_from(i).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "UPDATE sessions SET session_name = 'Not mine', status = 'active' WHERE id = $1",
        )
        .bind(&ids[4])
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE sessions SET parent_id = $2 WHERE id = $1")
            .bind(&ids[1])
            .bind(&ids[0])
            .execute(&pool)
            .await
            .unwrap();
        let named: Vec<(String, bool)> =
            roster(&pool, me).await.unwrap().into_iter().map(|s| (s.name, s.helper)).collect();
        assert_eq!(named, [("Backlog".to_owned(), false), ("Garden".to_owned(), true)]);
    }

    #[tokio::test]
    async fn a_voice_conversation_reaches_the_users_own_sessions_only() {
        use cctui_server_kernel::auth::Scope;
        use cctui_server_voice::VoiceBackend;
        use cctui_server_voice::desk::Desk;

        let Some(url) = crate::routes::gateway::test_db_url("voice_two_users") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let seed = async || {
            use cctui_server_sessions::routes::daemon::test_support::seed_session;
            let (_, id) = seed_session(&pool, "claude-code", "anthropic").await;
            let owner: Uuid = sqlx::query_scalar(
                "WITH m AS (INSERT INTO machines (id, user_id, name, key_hash) \
                            SELECT gen_random_uuid(), user_id, 'voice-two', 'voice-two-' || id \
                              FROM sessions WHERE id = $1 RETURNING id) \
                 UPDATE sessions SET machine_uuid = m.id FROM m WHERE sessions.id = $1 \
                 RETURNING sessions.user_id",
            )
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
            (owner, id)
        };
        let ((me, mine), (_, theirs)) = (seed().await, seed().await);
        let ctx = AuthContext {
            user_id: me,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read, Scope::Spawn].into_iter().collect(),
            expires_at: None,
        };
        let client = SpeechClient::new(reqwest::Client::new(), SpeechConfig::default(), None);
        let desk =
            Desk::new(Named { id: mine.clone(), name: "Mine".into(), helper: false }, Vec::new());
        let state = AppState::for_test(pool.clone());
        let (backend, _following) =
            cctui_server_voice::backend(state, mine.clone(), ctx, client, desk);

        assert!(backend.permits(&mine).await);
        assert!(!backend.permits(&theirs).await);
        let _ = backend.interrupt(Some(mine.clone())).await;
        assert!(backend.interrupt(Some(theirs.clone())).await.unwrap_err().contains("403"));
        assert!(backend.send_message(Some(theirs.clone()), "Hi".into()).await.is_err());
        let interrupted: Vec<String> = sqlx::query_scalar(
            "SELECT session_id FROM events WHERE kind = 'session.interrupted' \
                AND session_id = ANY($1)",
        )
        .bind([&mine, &theirs])
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(interrupted, std::slice::from_ref(&mine));
        // Nobody relays here, so a session that is followed is waited for.
        let brief = std::time::Duration::from_millis(500);
        assert!(tokio::time::timeout(brief, backend.follow(theirs)).await.is_ok());
        assert!(!backend.permits("another").await, "nor one that does not exist");
    }

    /// Nothing in this process waits for the message: it was kept by a server
    /// that restarted while the follow-up was starting.
    #[tokio::test]
    async fn a_message_kept_through_a_restart_is_delivered_once() {
        let _alone = SWEEPS.lock().await;
        let Some(url) = crate::routes::gateway::test_db_url("voice_kept") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let state = AppState::for_test(pool.clone());
        let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
            &pool,
            "claude-code",
            "anthropic",
        )
        .await;
        let machine: Uuid = sqlx::query_scalar(
            "WITH m AS (INSERT INTO machines (id, user_id, name, key_hash) \
                        SELECT gen_random_uuid(), user_id, 'voice-kept', 'voice-kept-' || id \
                          FROM sessions WHERE id = $1 RETURNING id) \
             UPDATE sessions SET machine_uuid = m.id FROM m WHERE sessions.id = $1 RETURNING m.id",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let op: Uuid = sqlx::query_scalar(
            "INSERT INTO session_followup_ops \
               (idempotency_key, command_id, source_session_id, reason, instruction, \
                archive_source, state) \
             VALUES ('k', gen_random_uuid(), $1, 'auto', '', true, 'pending') RETURNING id",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let kept = store(&pool, &id, "water the plants", Some(op)).await.unwrap();
        sqlx::query(
            "UPDATE voice_handovers SET created_at = now() - interval '1 minute' WHERE id = $1",
        )
        .bind(kept)
        .execute(&pool)
        .await
        .unwrap();
        let kept_still = async || -> bool {
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM voice_handovers WHERE id = $1)")
                .bind(kept)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        sweep(&state).await;
        assert!(kept_still().await, "it waits while the follow-up is starting");

        sqlx::query("UPDATE session_followup_ops SET state = 'failed' WHERE id = $1")
            .bind(op)
            .execute(&pool)
            .await
            .unwrap();
        sweep(&state).await;
        assert!(kept_still().await, "the machine is away: nothing is lost");
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.bus.register_daemon(machine, Uuid::new_v4(), tx);
        tokio::join!(sweep(&state), sweep(&state));
        let sent = format!("{:?}", rx.try_recv().expect("it goes back to the session"));
        assert!(sent.contains("water the plants"), "{sent}");
        assert!(rx.try_recv().is_err(), "sent once");
        assert!(!kept_still().await);
    }

    /// Another pod that got the frame and never answered.
    struct Unanswering(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl cctui_server_kernel::bus::Transport for Unanswering {
        async fn forward_daemon(
            &self,
            _: Uuid,
            _: cctui_proto::ws::DaemonFrameDown,
        ) -> Result<(), BusError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(BusError::Unanswered)
        }
        async fn forward_dispatcher(
            &self,
            d: Uuid,
            _: cctui_proto::ws::DispatcherFrameDown,
        ) -> Result<(), BusError> {
            Err(BusError::NoDispatcher(d))
        }
        async fn request_daemon(
            &self,
            m: Uuid,
            _: cctui_server_kernel::bus::DaemonRequest,
        ) -> Result<cctui_server_kernel::bus::DaemonResponse, BusError> {
            Err(BusError::NoDaemon(m))
        }
        async fn request_dispatcher(
            &self,
            d: Uuid,
            _: Uuid,
            _: cctui_proto::ws::DispatcherFrameDown,
        ) -> Result<cctui_proto::ws::DispatcherFrameUp, BusError> {
            Err(BusError::NoDispatcher(d))
        }
        fn relay(&self, _: &cctui_server_kernel::bus::BusEvent) {}
        async fn session_elsewhere(&self, _: &str) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn a_message_another_pod_took_without_answering_is_not_sent_again() {
        let _alone = SWEEPS.lock().await;
        let Some(url) = crate::routes::gateway::test_db_url("voice_unanswered") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
            &pool,
            "claude-code",
            "anthropic",
        )
        .await;
        sqlx::query(
            "WITH m AS (INSERT INTO machines (id, user_id, name, key_hash) \
                        SELECT gen_random_uuid(), user_id, 'voice-lost', 'voice-lost-' || id \
                          FROM sessions WHERE id = $1 RETURNING id) \
             UPDATE sessions SET machine_uuid = m.id FROM m WHERE sessions.id = $1",
        )
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut state = AppState::for_test(pool.clone());
        state.bus = cctui_server_kernel::bus::Bus::new(Box::new(Unanswering(sent.clone())));
        let id = store(&pool, &id, "water the plants", None).await.unwrap();
        hand_over(state.clone(), id).await;
        sweep(&state).await;
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_newest_follow_up_that_replaces_a_session_is_its_heir() {
        let Some(url) = crate::routes::gateway::test_db_url("voice_heir") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let mut ids = Vec::new();
        for _ in 0..4 {
            let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
                &pool,
                "claude-code",
                "anthropic",
            )
            .await;
            ids.push(id);
        }
        let follow = |from: usize, to: usize, replaces: bool, state: &'static str| {
            sqlx::query(
                "INSERT INTO session_followup_ops \
                   (idempotency_key, command_id, source_session_id, target_session_id, reason, instruction, \
                    archive_source, state) \
                 VALUES (gen_random_uuid()::text, gen_random_uuid(), $1, $2, 'manual', '', $3, $4)",
            )
            .bind(ids[from].clone())
            .bind(ids[to].clone())
            .bind(replaces)
            .bind(state)
            .execute(&pool)
        };
        assert_eq!(heir(&pool, &ids[0]).await.unwrap(), None);
        let here = Destination::Session(ids[3].clone());
        assert_eq!(destination(&pool, &ids[3], None).await.unwrap(), here);
        follow(3, 3, true, "pending").await.unwrap();
        let op: Uuid =
            sqlx::query_scalar("SELECT id FROM session_followup_ops WHERE source_session_id = $1")
                .bind(&ids[3])
                .fetch_one(&pool)
                .await
                .unwrap();
        for (state, given) in [("pending", Destination::Later), ("failed", here)] {
            sqlx::query("UPDATE session_followup_ops SET state = $2 WHERE id = $1")
                .bind(op)
                .bind(state)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(destination(&pool, &ids[3], Some(op)).await.unwrap(), given, "{state}");
        }
        follow(0, 1, true, "registered").await.unwrap();
        follow(1, 2, true, "registered").await.unwrap();
        follow(2, 3, false, "registered").await.unwrap();
        for i in [0, 1] {
            sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
                .bind(&ids[i])
                .execute(&pool)
                .await
                .unwrap();
        }
        let kept = Destination::Session(ids[2].clone());
        assert_eq!(destination(&pool, &ids[0], None).await.unwrap(), kept);
        let taken: Uuid =
            sqlx::query_scalar("SELECT id FROM session_followup_ops WHERE source_session_id = $1")
                .bind(&ids[0])
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(destination(&pool, &ids[0], Some(taken)).await.unwrap(), Destination::There);
        let newest = heir(&pool, &ids[0]).await.unwrap().expect("a follow-up");
        assert_eq!((newest.to.id, newest.archived), (ids[2].clone(), true));
        assert_eq!(heir(&pool, &ids[2]).await.unwrap(), None, "a second session, no successor");
        assert!(archived(&pool, &ids[0]).await.unwrap());
        assert!(!archived(&pool, &ids[2]).await.unwrap());
    }
}
