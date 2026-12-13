use std::cmp::Ordering;

use cctui_proto::api::FailedDispatch;
use cctui_proto::api::events::EventRecord;
use cctui_proto::api::notifications::Notification;
use cctui_server_dispatch::store::dispatch_records::Listing;
use cctui_server_sessions::inbox::store::Event as InboxEvent;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, QueryBuilder};

use super::{ActivityItem, ActivityKind, ActivityState, Filter, Key, Row, RowId, Viewer};

struct Shape {
    kind: ActivityKind,
    state: &'static str,
    at: &'static str,
    id: &'static str,
    text: &'static str,
    source: &'static str,
}

const INBOX: Shape = Shape {
    kind: ActivityKind::Inbox,
    state: "(CASE e.status WHEN 'dead' THEN 'failed' WHEN 'delivered' THEN 'ok' \
            WHEN 'cancelled' THEN 'cancelled' ELSE 'pending' END)",
    at: "e.created_at",
    id: "e.id",
    text: "concat_ws(' ', e.body, l.key, e.source, e.source_id, e.status, e.delivered_as, \
           e.last_error, p.name, s.session_name, h.name)",
    source: "l.key, e.source_id, e.delivered_session_id, l.session_id, l.preset_id::text, \
             e.payload->>'hook_id'",
};

const EVENTS: Shape = Shape {
    kind: ActivityKind::Event,
    state: "(CASE WHEN e.severity = 'error' THEN 'failed' ELSE 'ok' END)",
    at: "e.occurred_at",
    id: "e.id",
    text: "concat_ws(' ', e.summary, e.kind, e.actor, e.session_id, e.detail::text)",
    source: "e.session_id, e.machine_id::text, e.actor",
};

const NOTIFICATIONS: Shape = Shape {
    kind: ActivityKind::Notification,
    state: "(CASE WHEN n.state = 'expired' OR n.decision = 'dismissed' THEN 'cancelled' \
            WHEN n.state IN ('acted', 'resolved') THEN 'ok' ELSE 'pending' END)",
    at: "n.created_at",
    id: "n.id",
    text: "concat_ws(' ', n.title, n.body, n.kind, n.state, n.decision, n.session_id, \
           n.subject_id, s.session_name)",
    source: "n.session_id, n.subject_id, n.machine_id::text",
};

fn rank_sql(s: &Shape) -> String {
    format!("(CASE WHEN {} = 'failed' THEN 1 ELSE 0 END)", s.state)
}

fn push_after(qb: &mut QueryBuilder<Postgres>, s: &Shape, f: &Filter) {
    let Some(c) = &f.after else { return };
    let rank = if f.problems_first { format!("{}, ", rank_sql(s)) } else { String::new() };
    let (id, op) = match s.kind.cmp(&c.kind) {
        Ordering::Equal => (format!(", {}", s.id), "<"),
        Ordering::Greater => (String::new(), "<"),
        Ordering::Less => (String::new(), "<="),
    };
    qb.push(format!(" AND ({rank}{}{id}) {op} (", s.at));
    if f.problems_first {
        qb.push_bind(c.rank).push(", ");
    }
    qb.push_bind(c.at);
    if s.kind == c.kind {
        qb.push(", ");
        match &c.id {
            RowId::Num(n) => qb.push_bind(*n),
            RowId::Uuid(u) => qb.push_bind(*u),
            RowId::Text(t) => qb.push_bind(t.clone()),
        };
    }
    qb.push(")");
}

fn push_filters(qb: &mut QueryBuilder<Postgres>, s: &Shape, f: &Filter) {
    if !f.states.is_empty() {
        let states: Vec<String> = f.states.iter().map(|st| st.as_str().to_owned()).collect();
        qb.push(format!(" AND {} = ANY(", s.state)).push_bind(states).push(")");
    }
    if let Some(from) = f.from {
        qb.push(format!(" AND {} >= ", s.at)).push_bind(from);
    }
    if let Some(to) = f.to {
        qb.push(format!(" AND {} < ", s.at)).push_bind(to);
    }
    if let Some(source) = &f.source {
        qb.push(" AND ").push_bind(source.clone()).push(format!("::text IN ({})", s.source));
    }
    if let Some(like) = f.like() {
        qb.push(format!(" AND {} ILIKE ", s.text)).push_bind(like);
    }
    push_after(qb, s, f);
    qb.push(" ORDER BY ");
    if f.problems_first {
        qb.push(format!("{} DESC, ", rank_sql(s)));
    }
    qb.push(format!("{} DESC, {} DESC LIMIT ", s.at, s.id)).push_bind(f.limit + 1);
}

const fn item(kind: ActivityKind, state: ActivityState, at: DateTime<Utc>) -> ActivityItem {
    ActivityItem { kind, state, at, inbox: None, dispatch: None, event: None, notification: None }
}

fn key(f: &Filter, kind: ActivityKind, state: ActivityState, at: DateTime<Utc>, id: RowId) -> Key {
    Key { rank: f.rank(state), at, kind, id }
}

#[must_use]
pub fn inbox_state(status: &str) -> ActivityState {
    match status {
        "dead" => ActivityState::Failed,
        "delivered" => ActivityState::Ok,
        "cancelled" => ActivityState::Cancelled,
        _ => ActivityState::Pending,
    }
}

#[must_use]
pub fn event_state(severity: &str) -> ActivityState {
    if severity == "error" { ActivityState::Failed } else { ActivityState::Ok }
}

#[must_use]
pub fn notification_state(n: &Notification) -> ActivityState {
    if n.state == "expired" || n.decision.as_deref() == Some("dismissed") {
        ActivityState::Cancelled
    } else if matches!(n.state.as_str(), "acted" | "resolved") {
        ActivityState::Ok
    } else {
        ActivityState::Pending
    }
}

#[must_use]
pub const fn dispatch_state(d: &FailedDispatch) -> ActivityState {
    if d.dismissed {
        ActivityState::Cancelled
    } else if d.superseded_by.is_some() {
        ActivityState::Ok
    } else {
        ActivityState::Failed
    }
}

pub async fn inbox(pool: &PgPool, viewer: Viewer, f: &Filter, on: bool) -> sqlx::Result<Vec<Row>> {
    if !on || !f.wants(ActivityKind::Inbox) {
        return Ok(Vec::new());
    }
    let mut qb = QueryBuilder::new(
        "SELECT e.id, e.lane_id, l.key AS lane_key, e.source, e.source_id, e.body, \
                e.payload - 'raw' AS payload, \
                e.status, e.not_before, e.expires_at, e.attempts, e.last_error, e.batch_id, \
                e.delivered_session_id, e.delivered_as, e.created_at, e.delivered_at, \
                e.delivery_verdict \
         FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
         LEFT JOIN presets p ON p.id = l.preset_id \
         LEFT JOIN sessions s ON s.id = l.session_id \
         LEFT JOIN preset_hooks h ON h.id::text = e.payload->>'hook_id' \
         WHERE TRUE",
    );
    if let Some(owner) = viewer.owner {
        qb.push(" AND e.user_id = ").push_bind(owner);
    }
    push_filters(&mut qb, &INBOX, f);
    let rows: Vec<InboxEvent> = qb.build_query_as().fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|ev| {
            let state = inbox_state(&ev.status);
            let k = key(f, ActivityKind::Inbox, state, ev.created_at, RowId::Uuid(ev.id));
            let mut row = item(ActivityKind::Inbox, state, ev.created_at);
            row.inbox = serde_json::to_value(&ev).ok();
            (k, row)
        })
        .collect())
}

pub async fn events(pool: &PgPool, viewer: Viewer, f: &Filter) -> sqlx::Result<Vec<Row>> {
    if !f.wants(ActivityKind::Event) {
        return Ok(Vec::new());
    }
    let mut qb = QueryBuilder::new(
        "SELECT e.id, e.occurred_at, e.kind, e.severity, e.session_id, e.machine_id, e.user_id, \
                e.actor, e.summary, e.detail \
         FROM events e \
         LEFT JOIN sessions s ON s.id = e.session_id \
         LEFT JOIN machines m ON m.id = e.machine_id \
         WHERE TRUE",
    );
    if let Some(user) = viewer.owner {
        qb.push(" AND e.kind NOT LIKE 'system.%' AND (e.user_id = ")
            .push_bind(user)
            .push(" OR s.user_id = ")
            .push_bind(user)
            .push(" OR m.user_id = ")
            .push_bind(user)
            .push(")");
    }
    push_filters(&mut qb, &EVENTS, f);
    let rows: Vec<EventRecord> = qb.build_query_as().fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|ev| {
            let state = event_state(&ev.severity);
            let k = key(f, ActivityKind::Event, state, ev.occurred_at, RowId::Num(ev.id));
            let mut row = item(ActivityKind::Event, state, ev.occurred_at);
            row.event = Some(ev);
            (k, row)
        })
        .collect())
}

pub async fn notifications(pool: &PgPool, viewer: Viewer, f: &Filter) -> sqlx::Result<Vec<Row>> {
    if !f.wants(ActivityKind::Notification) {
        return Ok(Vec::new());
    }
    let mut qb = QueryBuilder::new(
        "SELECT n.* FROM notifications n LEFT JOIN sessions s ON s.id = n.session_id \
         WHERE n.user_id = ",
    );
    qb.push_bind(viewer.user);
    push_filters(&mut qb, &NOTIFICATIONS, f);
    let rows: Vec<Notification> = qb.build_query_as().fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|n| {
            let state = notification_state(&n);
            let k = key(f, ActivityKind::Notification, state, n.created_at, RowId::Uuid(n.id));
            let mut row = item(ActivityKind::Notification, state, n.created_at);
            row.notification = Some(n);
            (k, row)
        })
        .collect())
}

fn reason(d: &FailedDispatch) -> String {
    serde_json::to_value(d.reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn dispatch_matches(f: &Filter, d: &FailedDispatch) -> bool {
    let source = f.source.as_deref().is_none_or(|s| {
        [
            Some(d.session_id.as_str()),
            d.superseded_by.as_deref(),
            Some(d.dispatcher.as_str()),
            d.name.as_deref(),
        ]
        .contains(&Some(s))
    });
    let text = f.q.as_deref().is_none_or(|q| {
        let reason = reason(d);
        [
            Some(d.session_id.as_str()),
            Some(d.dispatcher.as_str()),
            Some(reason.as_str()),
            d.name.as_deref(),
            d.repo.as_deref(),
            d.profile.as_deref(),
            d.model.as_deref(),
            d.adapter.as_deref(),
            d.prompt_head.as_deref(),
            d.detail.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|field| field.to_lowercase().contains(q))
    });
    source
        && text
        && f.from.is_none_or(|from| d.dispatched_at >= from)
        && f.to.is_none_or(|to| d.dispatched_at < to)
}

/// The failed-dispatch list is bounded (one week, capped), so it is read whole
/// and filtered here.
pub async fn dispatch(pool: &PgPool, viewer: Viewer, f: &Filter) -> sqlx::Result<Vec<Row>> {
    if !f.wants(ActivityKind::Dispatch) {
        return Ok(Vec::new());
    }
    let listing =
        Listing { owner: viewer.owner, viewer: Some(viewer.user), include_dismissed: true };
    let all = cctui_server_dispatch::execution_failures::list(pool, listing).await?;
    let mut rows: Vec<Row> = all
        .into_iter()
        .filter(|d| dispatch_matches(f, d))
        .filter_map(|d| {
            let state = dispatch_state(&d);
            let k = key(
                f,
                ActivityKind::Dispatch,
                state,
                d.dispatched_at,
                RowId::Text(d.session_id.clone()),
            );
            let wanted = (f.states.is_empty() || f.states.contains(&state))
                && f.after.as_ref().is_none_or(|c| k < *c);
            wanted.then(|| {
                let mut row = item(ActivityKind::Dispatch, state, d.dispatched_at);
                row.dispatch = Some(d);
                (k, row)
            })
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    rows.truncate(f.fetch());
    Ok(rows)
}
