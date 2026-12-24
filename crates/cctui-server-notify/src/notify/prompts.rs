//! Notices for the prompts agents are blocked on. `open_prompts` is the truth;
//! [`sync`] brings a session's notices in line with it and may run at any time.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::kind::NEEDS_INPUT;
use super::store::{self, Edge, NewNotification, NotificationRecord, Routing};
use cctui_proto::adapter::{PermissionChoice, WORKSPACE_TRUST_TOOL};

const SUBJECT_CLOSED: &str = "subject_closed";
pub const PERMISSION: &str = "permission";
pub const ALLOW: &str = "allow";
pub const DENY: &str = "deny";

#[derive(Debug, sqlx::FromRow)]
struct Open {
    kind: String,
    request_id: String,
    raised_at: DateTime<Utc>,
    tool: Option<String>,
    options: Option<Value>,
    label: String,
}

impl Open {
    fn subject<'a>(&'a self, session_id: &'a str) -> &'a str {
        if self.kind == PERMISSION { &self.request_id } else { session_id }
    }

    fn is_trust(&self) -> bool {
        self.tool.as_deref() == Some(WORKSPACE_TRUST_TOOL)
    }

    /// A notice raised before the prompt stands for an earlier one that had the
    /// same id.
    fn raised(&self, n: &NotificationRecord, session_id: &str) -> bool {
        n.subject_kind.as_deref() == Some(self.kind.as_str())
            && n.subject_id.as_deref() == Some(self.subject(session_id))
            && n.created_at >= self.raised_at
    }

    fn actions(&self) -> Value {
        let choices: Vec<PermissionChoice> =
            self.options.clone().and_then(|o| serde_json::from_value(o).ok()).unwrap_or_default();
        if self.kind != PERMISSION || self.is_trust() || !answerable(&choices) {
            return json!([]);
        }
        json!([
            { "id": ALLOW, "label": "Allow", "requires_login": true },
            { "id": DENY, "label": "Deny", "requires_login": true },
        ])
    }
}

/// Whether a plain yes and a plain no both exist among an agent's choices.
fn answerable(choices: &[PermissionChoice]) -> bool {
    choices.is_empty()
        || ["allow_once", "reject_once"].iter().all(|k| choices.iter().any(|c| c.kind == *k))
}

/// What the notice is about, in words that carry nothing the agent wrote.
#[must_use]
pub fn headline(kind: &str, trust: bool) -> &'static str {
    match kind {
        _ if trust => "Folder to trust",
        PERMISSION => "Approval needed",
        "question" => "Question waiting",
        "plan" => "Plan waiting",
        _ => "Input needed",
    }
}

const OPEN_SQL: &str = "\
    SELECT p.kind, p.request_id, p.raised_at, p.event ->> 'tool_name' AS tool, \
           p.event -> 'options' AS options, \
           COALESCE(NULLIF(s.session_name, ''), \
                    NULLIF(regexp_replace(rtrim(s.working_dir, '/'), '^.*/', ''), ''), \
                    left(s.id, 8)) AS label \
    FROM open_prompts p JOIN sessions s ON s.id = p.session_id \
    WHERE p.session_id = $1 AND s.status <> 'archived' \
    ORDER BY p.raised_at, p.kind, p.request_id";

/// One open notice at most speaks for a session: about its oldest prompt that
/// had none yet. A notice whose prompt was answered or went away is withdrawn.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "sync", session_id = %session_id),
)]
pub async fn sync(pool: &PgPool, routing: Routing, session_id: &str) -> sqlx::Result<()> {
    let open: Vec<Open> = sqlx::query_as(OPEN_SQL).bind(session_id).fetch_all(pool).await?;
    let oldest = open.first().map(|p| p.raised_at);
    let notices: Vec<NotificationRecord> = sqlx::query_as(
        "SELECT * FROM notifications WHERE session_id = $1 AND kind = $2 \
           AND (state IN ('pending', 'delivered', 'read') OR created_at >= $3)",
    )
    .bind(session_id)
    .bind(NEEDS_INPUT)
    .bind(oldest)
    .fetch_all(pool)
    .await?;
    let mut speaks = false;
    for n in notices.iter().filter(|n| store::is_open(n)) {
        if open.iter().any(|p| p.raised(n, session_id)) {
            speaks = true;
        } else {
            store::transition(pool, n.id, Edge::Resolve { reason: SUBJECT_CLOSED }).await?;
        }
    }
    let unheard = open.iter().find(|p| !notices.iter().any(|n| p.raised(n, session_id)));
    let (false, Some(prompt)) = (speaks, unheard) else { return Ok(()) };
    let Some(user_id) = super::producers::session_owner(pool, session_id).await? else {
        return Ok(());
    };
    let title = format!("{}: {}", headline(&prompt.kind, prompt.is_trust()), prompt.label);
    let mut n = NewNotification::new(user_id, NEEDS_INPUT, title);
    n.severity = "high";
    n.blocking = true;
    n.session_id = Some(session_id.to_owned());
    n.subject_kind = Some(prompt.kind.clone());
    n.subject_id = Some(prompt.subject(session_id).to_owned());
    n.collapse_key =
        Some(format!("{NEEDS_INPUT}:{session_id}:{}:{}", prompt.kind, prompt.request_id));
    n.actions = prompt.actions();
    store::emit(pool, routing, n).await?;
    Ok(())
}

/// What a notification has to say for a browser to answer the prompt itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptPush {
    pub title: &'static str,
    /// `None` when the prompt cannot be answered with a yes or a no.
    pub answer: Option<PromptAnswer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptAnswer {
    pub notification_id: Uuid,
    pub session_id: String,
    pub request_id: String,
}

#[cfg(test)]
#[path = "prompts_tests.rs"]
mod tests;
