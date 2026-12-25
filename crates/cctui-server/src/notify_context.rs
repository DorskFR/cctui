use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use cctui_proto::api::ApiError;
use cctui_server_kernel::notify_types::PromptAnswered;
use cctui_server_notify::hooks::{NotifyDispatch, NotifySessions};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::state::AppState;

impl NotifySessions for AppState {
    fn wake_lane(&self, lane_id: Uuid) {
        cctui_server_sessions::inbox::deliver::wake_lane(self, lane_id);
    }
    async fn held_answered(&self) {
        Box::pin(cctui_server_sessions::cold_hold::answered(self)).await;
    }
    async fn answer_prompt(
        &self,
        session_id: &str,
        request_id: &str,
        seen_at: DateTime<Utc>,
        allow: bool,
    ) -> sqlx::Result<PromptAnswered> {
        cctui_server_sessions::open_prompts::answer(self, session_id, request_id, seen_at, allow)
            .await
    }
    async fn machine_user(
        &self,
        headers: &HeaderMap,
    ) -> Result<Uuid, (StatusCode, Json<ApiError>)> {
        cctui_server_sessions::routes::spawn_child::machine_user(self, headers).await
    }
}

impl NotifyDispatch for AppState {
    async fn dismiss_dispatch_record(
        &self,
        pool: &PgPool,
        viewer: Uuid,
        owner: Option<Uuid>,
        session_id: &str,
    ) -> Result<bool, sqlx::Error> {
        cctui_server_dispatch::store::dispatch_records::dismiss(pool, viewer, owner, session_id)
            .await
    }
}
