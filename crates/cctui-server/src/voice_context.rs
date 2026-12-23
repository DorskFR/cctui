use cctui_server_voice::context::VoiceContext;
use cctui_server_voice::desk::Named;
use cctui_server_voice::speech::{SpeechClient, SpeechConfig};
use uuid::Uuid;

use crate::state::AppState;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::bus::BusError;
use cctui_server_kernel::error::AppError;

impl VoiceContext for AppState {
    async fn authorize_reply(&self, ctx: &AuthContext, session_id: &str) -> Result<(), AppError> {
        cctui_server_sessions::routes::sessions::authorize_reply(self, ctx, session_id).await
    }

    async fn dispatch_reply(
        &self,
        session_id: &str,
        content: String,
        ask_picks: Option<Vec<Vec<usize>>>,
        turn_id: Option<Uuid>,
    ) -> (Uuid, Result<(), BusError>) {
        cctui_server_sessions::ws::dispatch_reply(self, session_id, content, ask_picks, turn_id)
            .await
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
}
