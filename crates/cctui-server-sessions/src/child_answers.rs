//! A parent session answers a permission prompt of its own child.
//!
//! Off unless the owner allowed it twice: which kinds an agent may answer at
//! all (a user setting), and which session may do it (a grant on the parent).
//! Questions and plans are a person's to answer, always.

use std::collections::HashSet;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::adapter::{PermissionMode, WORKSPACE_TRUST_TOOL};
use cctui_proto::api::{AgentAnswersRequest, AnswerChildRequest};
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::notify_types::PromptAnswered;
use chrono::Utc;
use serde_json::Value;
use sqlx::PgPool;
use sqlx::types::Json as Stored;
use uuid::Uuid;

use crate::auth::KeyKind;
use crate::context::SessionsContext;
use crate::error::AppError;

/// `user_settings.data`: `{ "permission": bool, "trust": bool }`.
pub const SETTING_KEY: &str = "agentAnswers";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub tool: String,
    pub about: String,
}

impl Prompt {
    fn is_trust(&self) -> bool {
        self.tool == WORKSPACE_TRUST_TOOL
    }

    const fn kind(trust: bool) -> &'static str {
        if trust { "trust" } else { "permission" }
    }
}

/// What the answering session is and was granted.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Grants {
    pub settings: Option<Value>,
    pub granted: bool,
    pub permission_mode: Option<String>,
}

/// Why `parent` may not give this answer. A refusal to the child needs both
/// grants too, but not the mode: saying no opens nothing.
#[must_use]
pub fn refusal(grants: &Grants, prompt: &Prompt, allow: bool) -> Option<String> {
    let kind = Prompt::kind(prompt.is_trust());
    let kind_on = grants
        .settings
        .as_ref()
        .and_then(|data| data.get(SETTING_KEY)?.get(kind)?.as_bool())
        .unwrap_or(false);
    if !kind_on {
        return Some(format!(
            "the user does not let agents answer {kind} prompts. The prompt is still open: tell \
             them it waits."
        ));
    }
    if !grants.granted {
        return Some(
            "the user has not allowed this session to answer for its children. The prompt is \
             still open: tell them it waits."
                .to_owned(),
        );
    }
    let mode = grants.permission_mode.as_deref().and_then(PermissionMode::from_session_label);
    if allow && mode.is_none_or(|m| m.rank() < PermissionMode::Yolo.rank()) {
        return Some(
            "this session has to ask for permission itself, so it cannot give it to a child. The \
             prompt is still open: tell the user it waits."
                .to_owned(),
        );
    }
    None
}

async fn prompt_of<S: SessionsContext>(
    state: &S,
    child: &str,
    request_id: &str,
) -> sqlx::Result<Option<Prompt>> {
    let event: Option<Stored<ServerEvent>> = sqlx::query_scalar(
        "SELECT event FROM open_prompts \
          WHERE session_id = $1 AND kind = 'permission' AND request_id = $2",
    )
    .bind(child)
    .bind(request_id)
    .fetch_optional(state.pool())
    .await?;
    let Some(Stored(ServerEvent::PermissionRequest { tool_name, input_preview, .. })) = event
    else {
        return Ok(None);
    };
    Ok(Some(Prompt { tool: tool_name, about: input_preview.chars().take(300).collect() }))
}

/// The child's transcript says who answered.
async fn attribute<S: SessionsContext>(
    state: &S,
    child: &str,
    parent: &str,
    prompt: &Prompt,
    allow: bool,
) {
    let did = if allow { "Allowed" } else { "Denied" };
    let payload = serde_json::json!({
        "role": "system_marker",
        "text": format!("{did} by the parent session {parent}, not by you: {} {}", prompt.tool, prompt.about),
        "audit_id": Uuid::new_v4().to_string(),
    });
    let written = sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) VALUES ($1, 'message', $2)",
    )
    .bind(child)
    .bind(&payload)
    .execute(state.pool())
    .await;
    if let Err(e) = written {
        tracing::error!(%child, %parent, error = %e, "an agent's answer could not be recorded");
    }
}

/// Those of `sessions` that may answer for their children.
pub async fn granted(pool: &PgPool, sessions: &[String]) -> sqlx::Result<HashSet<String>> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT session_key FROM session_overrides \
          WHERE session_key = ANY($1) AND answers_children",
    )
    .bind(sessions)
    .fetch_all(pool)
    .await?;
    Ok(ids.into_iter().collect())
}

/// `parent` answers prompt `request_id` of its direct child `child`. It must run
/// on `machine`, whose key speaks for it.
pub async fn answer<S: SessionsContext>(
    state: &S,
    (owner, machine): (Uuid, Uuid),
    parent: &str,
    req: &AnswerChildRequest,
) -> Result<(), AppError> {
    let child = req.session_id.trim();
    let grants: Option<Grants> = sqlx::query_as(
        "SELECT us.data AS settings, \
                COALESCE(o.answers_children, false) AS granted, p.permission_mode \
           FROM sessions p JOIN sessions c ON c.parent_id = p.id AND c.user_id = p.user_id \
           LEFT JOIN user_settings us ON us.user_id = p.user_id \
           LEFT JOIN session_overrides o ON o.session_key = p.id \
          WHERE p.id = $1 AND c.id = $2 AND p.user_id = $3 AND p.machine_uuid = $4 \
            AND COALESCE(c.metadata->>'relation', '') NOT IN ('fork', 'followup', 'detached')",
    )
    .bind(parent)
    .bind(child)
    .bind(owner)
    .bind(machine)
    .fetch_optional(state.pool())
    .await?;
    let Some(grants) = grants else {
        return Err(AppError::new(StatusCode::NOT_FOUND, "no such child of this session"));
    };
    let gone = || AppError::new(StatusCode::CONFLICT, "this prompt is no longer open");
    let prompt = prompt_of(state, child, req.request_id.trim()).await?.ok_or_else(gone)?;
    if let Some(why) = refusal(&grants, &prompt, req.allow) {
        tracing::info!(%parent, %child, tool = %prompt.tool, "a parent's answer was refused");
        return Err(AppError::new(StatusCode::FORBIDDEN, why));
    }
    let request = req.request_id.trim();
    let sent = if prompt.is_trust() {
        crate::open_prompts::answer_trust(state, child, request, req.allow).await?
    } else {
        crate::open_prompts::answer(state, child, request, Utc::now(), req.allow).await?
    };
    match sent {
        PromptAnswered::Sent => {
            attribute(state, child, parent, &prompt, req.allow).await;
            tracing::info!(
                %parent, %child, tool = %prompt.tool, allow = req.allow,
                "a parent answered its child's prompt"
            );
            Ok(())
        }
        PromptAnswered::Gone => Err(gone()),
        PromptAnswered::Undelivered => Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the answer did not reach the child's machine; the prompt is still open",
        )),
    }
}

/// `POST /api/v1/daemon/sessions/{id}/answer-child`.
pub async fn answer_child<S: SessionsContext>(
    State(state): State<S>,
    headers: axum::http::HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<AnswerChildRequest>,
) -> Result<Json<Value>, AppError> {
    let key = crate::routes::spawn_child::machine_key(&state, &headers)
        .await
        .map_err(|(code, Json(e))| AppError::new(code, e.error))?;
    answer(&state, key, &session_id, &req).await?;
    Ok(Json(serde_json::json!({ "answered": true })))
}

/// `PUT /sessions/{id}/agent-answers`. Only a person's own sign-in may grant it:
/// an agent that holds a key of its owner must not grant it to itself.
pub async fn put_grant<S: SessionsContext>(
    State(state): State<S>,
    kind: Option<Extension<KeyKind>>,
    Path(session_id): Path<String>,
    Json(req): Json<AgentAnswersRequest>,
) -> Result<StatusCode, AppError> {
    if !kind.is_some_and(|Extension(kind)| kind.is_human()) {
        return Err(AppError::new(StatusCode::FORBIDDEN, "only a person may grant this"));
    }
    let done = sqlx::query(
        "INSERT INTO session_overrides (session_key, answers_children) \
         SELECT id, $2 FROM sessions WHERE id = $1 \
         ON CONFLICT (session_key) DO UPDATE SET \
             answers_children = EXCLUDED.answers_children, updated_at = now()",
    )
    .bind(&session_id)
    .bind(req.enabled)
    .execute(state.pool())
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::new(StatusCode::NOT_FOUND, "session not found"));
    }
    tracing::info!(%session_id, enabled = req.enabled, "answers for its children");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(kinds: &[&str], granted: bool, mode: &str) -> Grants {
        let on: serde_json::Map<String, Value> =
            kinds.iter().map(|k| ((*k).to_owned(), Value::Bool(true))).collect();
        Grants {
            settings: Some(serde_json::json!({ SETTING_KEY: on })),
            granted,
            permission_mode: Some(mode.to_owned()),
        }
    }

    #[test]
    fn a_parent_answers_only_with_both_grants_and_never_more_than_it_may_do_itself() {
        let bash = Prompt { tool: "Bash".into(), about: "{}".into() };
        let trust = Prompt { tool: WORKSPACE_TRUST_TOOL.into(), about: "/repo".into() };
        let refused = |g: &Grants, p: &Prompt, allow| refusal(g, p, allow).is_some();
        assert!(refused(&Grants::default(), &bash, false), "off by default");
        assert!(refused(&grants(&[], true, "yolo"), &bash, true));
        assert!(refused(&grants(&["permission"], false, "yolo"), &bash, true));
        assert!(refused(&grants(&["permission"], true, "yolo"), &trust, true), "another kind");
        for mode in ["ask", "auto", "unheard-of"] {
            assert!(refused(&grants(&["permission"], true, mode), &bash, true), "{mode}");
        }
        assert!(!refused(&grants(&["permission"], true, "ask"), &bash, false), "it may say no");
        assert!(!refused(&grants(&["permission"], true, "yolo"), &bash, true));
        assert!(!refused(&grants(&["trust"], true, "bypassPermissions"), &trust, true));
    }
}
