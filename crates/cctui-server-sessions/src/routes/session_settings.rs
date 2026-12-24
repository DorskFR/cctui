//! `/sessions/{id}/settings` — the settings one session may have differently,
//! beside the ones it may not.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::session_settings::{
    LockedSetting, LockedState, SessionSettings, SessionSettingsRequest,
};
use cctui_server_kernel::execution_settings::secret_scrub_of;
use serde_json::Value;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::session_overrides::{self, blocks_worktrees};

const LOCKED: [(&str, LockedSetting); 3] = [
    ("hook_policy", LockedSetting::HookPolicy),
    ("soft_limits", LockedSetting::SoftLimits),
    ("secret_scrubbing", LockedSetting::SecretScrubbing),
];

/// The change `body` asks for: 403 for a safety setting, 400 for anything
/// that is not a session setting.
pub fn request(body: Value) -> Result<SessionSettingsRequest, AppError> {
    let safety = LOCKED.iter().find(|(key, _)| body.get(key).is_some());
    if let Some((key, _)) = safety {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            format!("`{key}` keeps sessions safe and cannot be changed for one session"),
        ));
    }
    serde_json::from_value(body).map_err(|e| AppError::new(StatusCode::BAD_REQUEST, e.to_string()))
}

const ACCOUNT_LIMITS_SQL: &str = "\
    SELECT EXISTS (SELECT 1 FROM session_tokens t JOIN account_providers p ON p.id = t.account_id \
     WHERE t.session_id = $1 AND t.revoked_at IS NULL \
       AND (COALESCE(p.soft_limits_json, '{}'::jsonb) NOT IN ('{}'::jsonb, 'null'::jsonb) \
            OR p.soft_limit_5h_pct IS NOT NULL OR p.soft_limit_7d_pct IS NOT NULL))";

const OWNER_SETTINGS_SQL: &str = "\
    SELECT u.data FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
      JOIN user_settings u ON u.user_id = COALESCE(s.user_id, m.user_id) WHERE s.id = $1";

async fn read<S: SessionsContext>(state: &S, id: &str) -> Result<SessionSettings, AppError> {
    let own = session_overrides::of(state.pool(), id).await?;
    let account = state.resolve_session_settings(id).await;
    let limits: bool =
        sqlx::query_scalar(ACCOUNT_LIMITS_SQL).bind(id).fetch_one(state.pool()).await?;
    let owner: Option<Value> =
        sqlx::query_scalar(OWNER_SETTINGS_SQL).bind(id).fetch_optional(state.pool()).await?;
    let hooks = state.hook_policy_for_session(id).await?;
    let on = |setting| match setting {
        LockedSetting::HookPolicy => !hooks.rules.is_empty(),
        LockedSetting::SoftLimits => limits,
        LockedSetting::SecretScrubbing => {
            owner.as_ref().is_none_or(|data| secret_scrub_of(data).enabled)
        }
    };
    Ok(SessionSettings {
        skip_rules: own.skip_rules,
        allow_worktrees: own.allow_worktrees,
        worktrees_blocked: blocks_worktrees(account.as_ref()),
        locked: LOCKED
            .iter()
            .map(|(_, setting)| LockedState { setting: *setting, on: on(*setting) })
            .collect(),
    })
}

/// `GET /sessions/{id}/settings`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "get_session_settings", session_id = %id))]
pub async fn get_session_settings<S: SessionsContext>(
    State(state): State<S>,
    Path(id): Path<String>,
) -> Result<Json<SessionSettings>, AppError> {
    Ok(Json(read(&state, &id).await?))
}

/// `PUT /sessions/{id}/settings`. A person only: an agent must not lift what
/// its own account blocks.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "put_session_settings", user_id = %ctx.user_id, session_id = %id))]
pub async fn put_session_settings<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<SessionSettings>, AppError> {
    let req = request(body)?;
    if !cctui_server_kernel::auth::is_human_credential(state.pool(), &ctx).await? {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "only a person can change a session's settings",
        ));
    }
    session_overrides::set(state.pool(), &id, req.allow_worktrees, req.skip_rules).await?;
    tracing::info!(session_id = %id, user_id = %ctx.user_id, ?req, "session settings changed");
    Ok(Json(read(&state, &id).await?))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_safety_setting_is_refused_whatever_comes_with_it() {
        for (key, _) in LOCKED {
            let err = request(json!({ key: false, "skip_rules": true })).unwrap_err();
            assert_eq!(err.status(), StatusCode::FORBIDDEN, "{key}");
            assert!(err.to_string().contains(key), "{err}");
        }
    }

    #[test]
    fn only_known_settings_are_taken() {
        let got = request(json!({ "allow_worktrees": true })).unwrap();
        assert_eq!(got, SessionSettingsRequest { skip_rules: None, allow_worktrees: Some(true) });
        for body in [json!({ "permission_mode": "yolo" }), json!("x"), json!({ "skip_rules": 1 })] {
            assert_eq!(request(body).unwrap_err().status(), StatusCode::BAD_REQUEST);
        }
    }
}
