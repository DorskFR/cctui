use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::{
    StorageLifecycleInfo, StorageLifecyclePreview, StorageLifecycleRules, StorageOverview,
};

use crate::storage_stats;
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::error::AppError;

fn admin(ctx: &AuthContext) -> Result<(), AppError> {
    ctx.requires(Scope::Admin).map_err(|s| AppError::new(s, "admin token required"))
}

fn valid(rules: StorageLifecycleRules) -> Result<StorageLifecycleRules, AppError> {
    storage_stats::validate(rules).map_err(|e| AppError::new(StatusCode::BAD_REQUEST, e))
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "overview", user_id = %ctx.user_id))]
pub async fn overview<S: KernelContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<StorageOverview>, AppError> {
    admin(&ctx)?;
    Ok(Json(storage_stats::overview(state.pool()).await?))
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "update_lifecycle", user_id = %ctx.user_id))]
pub async fn update_lifecycle<S: KernelContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(rules): Json<StorageLifecycleRules>,
) -> Result<Json<StorageLifecycleInfo>, AppError> {
    admin(&ctx)?;
    storage_stats::save_rules(state.pool(), valid(rules)?, ctx.user_id).await?;
    tracing::info!(user = %ctx.user_id, ?rules, "storage lifecycle rules saved");
    Ok(Json(storage_stats::info(state.pool(), storage_stats::NAME).await?))
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "preview_lifecycle", user_id = %ctx.user_id))]
pub async fn preview_lifecycle<S: KernelContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(rules): Json<StorageLifecycleRules>,
) -> Result<Json<StorageLifecyclePreview>, AppError> {
    admin(&ctx)?;
    Ok(Json(storage_stats::preview(state.pool(), valid(rules)?, None).await?))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use cctui_server_kernel::test_support::spans::SpanCapture;
    use cctui_server_kernel::test_support::{TestHost, unreachable_pool};
    use uuid::Uuid;

    use super::*;

    #[tokio::test]
    async fn overview_emits_an_otel_span() {
        let capture = SpanCapture::default();
        let _guard = capture.install();
        let user_id = Uuid::new_v4();
        let ctx = AuthContext {
            user_id,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: BTreeSet::new(),
            expires_at: None,
        };
        let result = overview(State(TestHost::new(unreachable_pool())), Extension(ctx)).await;
        assert!(result.is_err());
        let span = capture.find("overview").expect("span emitted");
        assert_eq!(span.target, "otel");
        assert_eq!(span.field("code.function.name"), Some("overview"));
        assert_eq!(span.field("user_id"), Some(user_id.to_string().as_str()));
    }
}
