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
use cctui_server_kernel::error::AppError;

const HAND_OVER_WAIT: std::time::Duration = std::time::Duration::from_mins(10);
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
                let (_, sent) = cctui_server_sessions::ws::dispatch_reply(
                    self, session_id, content, None, None,
                )
                .await;
                return sent
                    .map(|()| Delivery::Sent)
                    .map_err(|e| AppError::new(StatusCode::BAD_GATEWAY, e.to_string()));
            }
            Ok(Some(followed)) => Some(followed.followup_id),
            Err(AppError::Status(StatusCode::CONFLICT, _)) => None,
            Err(e) => return Err(e),
        };
        // Not in the voice socket: it may close before the follow-up is there.
        tokio::spawn(hand_over(self.clone(), session_id.to_owned(), content, op));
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

/// Sees to it that a message is delivered once, whatever becomes of the
/// follow-up.
async fn hand_over(state: AppState, session_id: String, content: String, op: Option<Uuid>) {
    let deadline = tokio::time::Instant::now() + HAND_OVER_WAIT;
    let to = loop {
        match destination(&state.pool, &session_id, op).await {
            Ok(Destination::There) => return,
            Ok(Destination::Session(to)) => break to,
            Ok(Destination::Later) if tokio::time::Instant::now() < deadline => {}
            Ok(Destination::Later) => {
                tracing::warn!(%session_id, "voice: the follow-up is still not there");
                if op.is_some() {
                    return;
                }
                break session_id.clone();
            }
            Err(err) => tracing::warn!(%session_id, %err, "voice: could not look for a follow-up"),
        }
        tokio::time::sleep(HAND_OVER_LOOK).await;
    };
    let (_, sent) =
        cctui_server_sessions::ws::dispatch_reply(&state, &to, content, None, None).await;
    if let Err(err) = sent {
        tracing::warn!(session_id = %to, %err, "voice: a message for a follow-up was not delivered");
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
    }
}
