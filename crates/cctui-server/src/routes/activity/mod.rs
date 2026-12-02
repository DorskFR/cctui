//! `GET /activity`: the four logs merged into one keyset-paginated list.
//!
//! Rows sort by `(rank, at, kind, id)` descending, where `rank` is 1 for a
//! failed row when problems come first and 0 otherwise. Each source returns
//! its first `limit + 1` rows after the cursor in that order, so the merged
//! page is exactly the head of the global list.

use std::cmp::Ordering;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

pub use cctui_proto::api::activity::{ActivityItem, ActivityKind, ActivityPage, ActivityState};
use cctui_proto::features::Feature;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::error::AppError;

use crate::state::AppState;

mod sources;
#[cfg(test)]
mod tests;

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

#[derive(Debug, Default, Deserialize)]
pub struct ActivityQuery {
    /// Comma-separated kinds; all when absent.
    #[serde(default)]
    pub kind: Option<String>,
    /// Comma-separated states; any when absent.
    #[serde(default)]
    pub state: Option<String>,
    /// Exact id of a session, machine, lane, preset, webhook or dispatcher.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    /// Inclusive.
    #[serde(default)]
    pub from: Option<DateTime<Utc>>,
    /// Exclusive.
    #[serde(default)]
    pub to: Option<DateTime<Utc>>,
    /// `time` (default) or `problems`.
    #[serde(default)]
    pub order: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowId {
    Num(i64),
    Uuid(Uuid),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub rank: i32,
    pub at: DateTime<Utc>,
    pub kind: ActivityKind,
    pub id: RowId,
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.rank, self.at, self.kind, &self.id)
            .cmp(&(other.rank, other.at, other.kind, &other.id))
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Key {
    #[must_use]
    pub fn encode(&self) -> String {
        let id = match &self.id {
            RowId::Num(n) => n.to_string(),
            RowId::Uuid(u) => u.to_string(),
            RowId::Text(t) => t.clone(),
        };
        format!("{}.{}.{}.{id}", self.rank, self.at.timestamp_micros(), self.kind.as_str())
    }

    #[must_use]
    pub fn decode(raw: &str) -> Option<Self> {
        let mut parts = raw.splitn(4, '.');
        let rank = parts.next()?.parse().ok()?;
        let at = DateTime::from_timestamp_micros(parts.next()?.parse().ok()?)?;
        let kind = ActivityKind::parse(parts.next()?)?;
        let raw_id = parts.next()?;
        let id = match kind {
            ActivityKind::Event => RowId::Num(raw_id.parse().ok()?),
            ActivityKind::Inbox | ActivityKind::Notification => RowId::Uuid(raw_id.parse().ok()?),
            ActivityKind::Dispatch => RowId::Text(raw_id.to_owned()),
        };
        Some(Self { rank, at, kind, id })
    }
}

#[derive(Debug, Clone)]
pub struct Filter {
    pub kinds: Vec<ActivityKind>,
    pub states: Vec<ActivityState>,
    pub source: Option<String>,
    /// Lowercased search text.
    pub q: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub problems_first: bool,
    pub after: Option<Key>,
    pub limit: i64,
}

fn list<T: Copy>(
    raw: Option<&str>,
    parse: fn(&str) -> Option<T>,
    what: &str,
) -> Result<Vec<T>, String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| parse(s).ok_or_else(|| format!("unknown {what} '{s}'")))
        .collect()
}

fn text(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

impl Filter {
    /// # Errors
    /// A message for the 400 when a parameter does not parse.
    pub fn parse(q: &ActivityQuery) -> Result<Self, String> {
        let mut kinds = list(q.kind.as_deref(), ActivityKind::parse, "kind")?;
        if kinds.is_empty() {
            kinds = ActivityKind::ALL.to_vec();
        }
        let problems_first = match q.order.as_deref().unwrap_or("time") {
            "time" => false,
            "problems" => true,
            other => return Err(format!("unknown order '{other}': time or problems")),
        };
        let after = q
            .cursor
            .as_deref()
            .filter(|c| !c.is_empty())
            .map(|c| Key::decode(c).ok_or_else(|| "malformed cursor".to_owned()))
            .transpose()?
            .map(|key| Key { rank: if problems_first { key.rank } else { 0 }, ..key });
        Ok(Self {
            kinds,
            states: list(q.state.as_deref(), ActivityState::parse, "state")?,
            source: text(q.source.as_deref()),
            q: text(q.q.as_deref()).map(|s| s.to_lowercase()),
            from: q.from,
            to: q.to,
            problems_first,
            after,
            limit: q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
        })
    }

    #[must_use]
    pub fn wants(&self, kind: ActivityKind) -> bool {
        self.kinds.contains(&kind)
    }

    #[must_use]
    pub fn rank(&self, state: ActivityState) -> i32 {
        i32::from(self.problems_first && state == ActivityState::Failed)
    }

    #[must_use]
    pub fn like(&self) -> Option<String> {
        self.q.as_ref().map(|q| {
            let escaped = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            format!("%{escaped}%")
        })
    }

    fn fetch(&self) -> usize {
        usize::try_from(self.limit).unwrap_or(usize::MAX).saturating_add(1)
    }
}

/// Which rows the caller reads: `owner` is `None` for an admin.
#[derive(Debug, Clone, Copy)]
pub struct Viewer {
    pub user: Uuid,
    pub owner: Option<Uuid>,
}

impl Viewer {
    #[must_use]
    pub fn of(ctx: &AuthContext) -> Self {
        Self { user: ctx.user_id, owner: ctx.owner_filter() }
    }
}

pub type Row = (Key, ActivityItem);

#[must_use]
pub fn merge(f: &Filter, parts: Vec<Vec<Row>>) -> ActivityPage {
    let mut rows: Vec<Row> = parts.into_iter().flatten().collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let limit = f.fetch() - 1;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = if more { rows.last().map(|(k, _)| k.encode()) } else { None };
    ActivityPage { items: rows.into_iter().map(|(_, item)| item).collect(), next }
}

/// # Errors
/// Database errors from any source.
pub async fn page(
    pool: &sqlx::PgPool,
    viewer: Viewer,
    f: &Filter,
    inbox_on: bool,
) -> sqlx::Result<ActivityPage> {
    let (inbox, dispatch, events, notices) = tokio::try_join!(
        sources::inbox(pool, viewer, f, inbox_on),
        sources::dispatch(pool, viewer, f),
        sources::events(pool, viewer, f),
        sources::notifications(pool, viewer, f),
    )?;
    Ok(merge(f, vec![inbox, dispatch, events, notices]))
}

pub async fn list_activity(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Query(query): Query<ActivityQuery>,
) -> Result<Json<ActivityPage>, AppError> {
    let filter = Filter::parse(&query).map_err(|e| AppError::new(StatusCode::BAD_REQUEST, e))?;
    let inbox_on = state.config.features.contains(Feature::Automation);
    Ok(Json(page(&state.pool, Viewer::of(&ctx), &filter, inbox_on).await?))
}
