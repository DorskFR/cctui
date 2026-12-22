//! `GET /waiting`: everything that waits for an answer from the caller.

use axum::extract::State;
use axum::{Extension, Json};
use cctui_proto::adapter::WORKSPACE_TRUST_TOOL;
use cctui_proto::api::waiting::{WaitingItem, WaitingKind, WaitingList};
use cctui_proto::features::Feature;
use cctui_proto::ws::ServerEvent;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use cctui_server_kernel::error::AppError;

const DETAIL_MAX: usize = 400;
/// Rows of one kind; a longer queue is read on its own page.
const PER_KIND: i64 = 200;

/// The session belongs to `$1` and can still take an answer.
const MINE: &str = "COALESCE(m.user_id, s.user_id) = $1 \
                    AND s.status NOT IN ('archived', 'ended', 'failed')";
const LABEL: &str = "COALESCE(NULLIF(s.session_name, ''), \
                     NULLIF(regexp_replace(rtrim(s.working_dir, '/'), '^.*/', ''), ''), \
                     left(s.id, 8))";

fn clip(text: &str) -> (Option<String>, bool) {
    let text = text.trim();
    if text.is_empty() {
        return (None, false);
    }
    let cut = text.chars().count() > DETAIL_MAX;
    (Some(text.chars().take(DETAIL_MAX).collect()), cut)
}

/// The part of a tool call a person decides on, else the raw input. The
/// preview is cut at a fixed length, so one that no longer parses is partial.
fn tool_detail(preview: &str) -> (Option<String>, bool) {
    let Ok(input) = serde_json::from_str::<serde_json::Value>(preview) else {
        return (clip(preview).0, !preview.trim().is_empty());
    };
    let shown = ["command", "file_path", "description", "url"]
        .into_iter()
        .find_map(|k| input.get(k).and_then(serde_json::Value::as_str));
    match (shown, &input) {
        (Some(text), _) => clip(text),
        (None, serde_json::Value::Null) => (None, false),
        (None, _) => clip(preview),
    }
}

fn plan_title(plan: &str) -> String {
    let line = plan.lines().map(|l| l.trim_start_matches('#').trim()).find(|l| !l.is_empty());
    line.unwrap_or_default().chars().take(DETAIL_MAX).collect()
}

const fn item(kind: WaitingKind, ref_id: String, title: String, at: DateTime<Utc>) -> WaitingItem {
    WaitingItem {
        kind,
        ref_id,
        session_id: None,
        session_label: None,
        title,
        detail: None,
        cut: false,
        blocking: false,
        options: Vec::new(),
        link_id: None,
        created_at: at,
    }
}

fn prompt(event: ServerEvent, label: String, at: DateTime<Utc>) -> Option<WaitingItem> {
    let (session, mut out) = match event {
        ServerEvent::PermissionRequest {
            session_id,
            request_id,
            tool_name,
            input_preview,
            options,
            ..
        } => {
            let trust = tool_name == WORKSPACE_TRUST_TOOL;
            let kind = if trust { WaitingKind::Trust } else { WaitingKind::Permission };
            let (detail, cut) = tool_detail(&input_preview);
            let out = item(kind, request_id, tool_name, at);
            (session_id, WaitingItem { detail, cut, options, ..out })
        }
        ServerEvent::AskQuestion { session_id, question, .. } => {
            let (title, cut) = clip(&question);
            let out =
                item(WaitingKind::Question, session_id.clone(), title.unwrap_or_default(), at);
            (session_id, WaitingItem { cut, ..out })
        }
        ServerEvent::PlanRequest { session_id, plan, .. } => {
            let out = item(WaitingKind::Plan, session_id.clone(), plan_title(&plan), at);
            (session_id, WaitingItem { cut: true, ..out })
        }
        _ => return None,
    };
    out.session_id = Some(session);
    out.session_label = Some(label);
    out.blocking = true;
    Some(out)
}

async fn prompts(pool: &PgPool, user: Uuid) -> sqlx::Result<Vec<WaitingItem>> {
    let rows: Vec<(serde_json::Value, String, DateTime<Utc>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT p.event, {LABEL}, p.raised_at FROM open_prompts p \
             JOIN sessions s ON s.id = p.session_id LEFT JOIN machines m ON m.id = s.machine_uuid \
             WHERE {MINE} ORDER BY p.raised_at LIMIT {PER_KIND}"
        )))
        .bind(user)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(event, label, at)| prompt(serde_json::from_value(event).ok()?, label, at))
        .collect())
}

type ActionRow = (Uuid, String, Option<String>, bool, String, String, DateTime<Utc>);

async fn user_actions(pool: &PgPool, user: Uuid) -> sqlx::Result<Vec<WaitingItem>> {
    let rows: Vec<ActionRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT a.id, a.title, a.detail, a.blocking, s.id, {LABEL}, a.created_at \
         FROM session_user_actions a JOIN sessions s ON s.id = a.session_id \
         LEFT JOIN machines m ON m.id = s.machine_uuid \
         WHERE a.status = 'open' AND COALESCE(m.user_id, s.user_id) = $1 \
           AND s.status <> 'archived' ORDER BY a.created_at LIMIT {PER_KIND}"
    )))
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, title, detail, blocking, session, label, at)| {
            let (detail, cut) = clip(&detail.unwrap_or_default());
            WaitingItem {
                session_id: Some(session),
                session_label: Some(label),
                detail,
                cut,
                blocking,
                ..item(WaitingKind::UserAction, id.to_string(), title, at)
            }
        })
        .collect())
}

type ApprovalRow = (Uuid, String, Option<String>, bool, String, String, DateTime<Utc>);

async fn approvals(pool: &PgPool, user: Uuid) -> sqlx::Result<Vec<WaitingItem>> {
    let rows: Vec<ApprovalRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT n.id, n.title, n.body, true, s.id, {LABEL}, n.created_at \
         FROM notifications n JOIN sessions s ON s.id = n.session_id \
         WHERE n.user_id = $1 AND n.kind = 'approval' \
           AND n.state IN ('pending', 'delivered', 'read') AND s.status <> 'archived' \
         ORDER BY n.created_at LIMIT {PER_KIND}"
    )))
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, title, detail, blocking, session, label, at)| {
            let (detail, cut) = clip(&detail.unwrap_or_default());
            WaitingItem {
                session_id: Some(session),
                session_label: Some(label),
                detail,
                cut,
                blocking,
                ..item(WaitingKind::Approval, id.to_string(), title, at)
            }
        })
        .collect())
}

async fn proposals(pool: &PgPool, user: Uuid) -> sqlx::Result<Vec<WaitingItem>> {
    let rows: Vec<(Uuid, String, String, DateTime<Utc>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT id, COALESCE(NULLIF(pending ->> 'title', ''), NULLIF(title, ''), name), \
                    COALESCE(pending ->> 'body', ''), updated_at \
             FROM context_items WHERE user_id = $1 AND pending IS NOT NULL \
             ORDER BY updated_at LIMIT {PER_KIND}"
        )))
        .bind(user)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, title, body, at)| {
            let (detail, cut) = clip(&body);
            WaitingItem { detail, cut, ..item(WaitingKind::Context, id.to_string(), title, at) }
        })
        .collect())
}

type LinkRow = (i64, Uuid, Option<String>, String, Jsonb<serde_json::Value>, DateTime<Utc>);

async fn link_messages(pool: &PgPool, user: Uuid) -> sqlx::Result<Vec<WaitingItem>> {
    let rows: Vec<LinkRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT c.id, l.id, l.session_id, COALESCE(NULLIF(l.peer_label, ''), l.label), c.body, \
                c.created_at \
         FROM cctuiverse_messages c JOIN cctuiverse_links l ON l.id = c.link_id \
         WHERE l.user_id = $1 AND l.closed_at IS NULL AND c.status IN ('held', 'review') \
         ORDER BY c.created_at LIMIT {PER_KIND}"
    )))
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, link, session_id, title, body, at)| {
            let (detail, cut) = clip(body.0["text"].as_str().unwrap_or_default());
            WaitingItem {
                session_id,
                detail,
                cut,
                link_id: Some(link),
                ..item(WaitingKind::LinkMessage, id.to_string(), title, at)
            }
        })
        .collect())
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "waiting", user_id = %ctx.user_id))]
pub async fn list<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<WaitingList>, AppError> {
    let (pool, user, on) = (state.pool(), ctx.user_id, state.config().features);
    let mut items = prompts(pool, user).await?;
    items.extend(user_actions(pool, user).await?);
    items.extend(approvals(pool, user).await?);
    if on.contains(Feature::Context) {
        items.extend(proposals(pool, user).await?);
    }
    if on.contains(Feature::Federation) {
        items.extend(link_messages(pool, user).await?);
    }
    items.sort_by_key(|i| i.created_at);
    Ok(Json(WaitingList { items }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_call_shows_what_it_would_do() {
        assert_eq!(
            tool_detail(r#"{"command":"git push","description":"Push"}"#),
            (Some("git push".into()), false)
        );
        assert_eq!(tool_detail("null"), (None, false));
        assert_eq!(tool_detail(""), (None, false));
        assert_eq!(tool_detail(r#"{"n":1}"#), (Some(r#"{"n":1}"#.into()), false));
    }

    #[test]
    fn a_call_too_long_to_show_whole_is_marked_cut() {
        let long = format!(r#"{{"command":"{}"}}"#, "x".repeat(DETAIL_MAX + 1));
        assert!(tool_detail(&long).1);
        assert!(tool_detail(r#"{"command":"rm -rf /ho"#).1, "a preview cut mid-JSON");
    }

    #[test]
    fn a_plan_is_named_by_its_first_line() {
        assert_eq!(plan_title("\n## Move the store\n\n1. …"), "Move the store");
        assert_eq!(plan_title(""), "");
    }
}
