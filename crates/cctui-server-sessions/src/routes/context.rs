//! `/api/v1/context` — reusable per-user context attached to a session:
//! always-on rules, durable memory notes and prompt templates.
//!
//! Skills are deliberately absent: a skill bundle is a plugin, delivered per
//! session by the plugin platform. See `docs/adr/0002-session-context.md`.
//!
//! Resolution ([`matching_memories`], [`resolve_rules`], [`resolve_for_spawn`]) is
//! pure over rows so it is unit-tested without a database, the way the prompt
//! resolver is.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

pub use cctui_proto::api::context::{
    AttachContextRequest, AttachContextResponse, AttachedContextRef, BulkContextOutcome,
    BulkContextResponse, BulkContextUpdate, ContextItem, ContextItemSpec, ContextMatch,
    ContextMatchLists, ContextMatchSet, ContextReach, ContextSource, ResolvedContextResponse,
    SavedContextItem, SessionContextResponse, SettlePendingRequest, UpdateContextItemRequest,
};

pub mod cap;
pub mod groups;
pub mod ownership;
pub mod reach;
pub mod revisions;
pub mod targets;
pub use ownership::StoredScope;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;

pub const KINDS: &[&str] = &["memory", "prompt", "rule"];
pub const SCOPES: &[&str] = &["user", "machine", "path", "label"];

/// A memory note is a note; anything larger belongs in the repo the agent can
/// already read.
const MAX_BODY: usize = 64 * 1024;
/// A rule rides inline into every matching launch, so it must stay short.
pub const MAX_RULE_BODY: usize = 4 * 1024;
/// Rule bytes one launch carries; [`cap`] names what does not fit.
pub const MAX_RULES_PER_LAUNCH: usize = 16 * 1024;
const MAX_ITEMS_PER_SPAWN: usize = 32;

const COLS: &str = "id, user_id, kind, name, title, body, scope, scope_ref, filters, tags, \
                    enabled, must_deliver, version, pending, created_by_session, updated_by_session, \
                    created_at, updated_at, \
                    (SELECT coalesce(array_agg(DISTINCT gm::text), '{}') \
                       FROM machine_groups g CROSS JOIN LATERAL unnest(g.machine_ids) AS gm \
                      WHERE g.user_id = context_items.user_id \
                        AND context_items.filters->'groups' ? g.id::text) AS group_machines";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    user_id: Uuid,
    kind: String,
    name: String,
    title: String,
    body: String,
    scope: String,
    scope_ref: Option<String>,
    filters: Jsonb<ContextMatch>,
    tags: Vec<String>,
    enabled: bool,
    must_deliver: bool,
    version: i32,
    pending: Option<Jsonb<ContextItemSpec>>,
    created_by_session: Option<String>,
    updated_by_session: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    group_machines: Vec<String>,
}

impl From<Row> for ContextItem {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            user_id: r.user_id,
            kind: r.kind,
            name: r.name,
            title: r.title,
            body: r.body,
            scope: r.scope,
            scope_ref: r.scope_ref,
            match_: ContextMatch { group_machines: r.group_machines, ..r.filters.0 },
            tags: r.tags,
            enabled: r.enabled,
            must_deliver: r.must_deliver,
            version: r.version,
            pending: r.pending.map(|p| p.0),
            created_by_session: r.created_by_session,
            updated_by_session: r.updated_by_session,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[must_use]
pub fn db_err(e: sqlx::Error) -> AppError {
    AppError::or_conflict(e, "an item of that kind and name already exists")
}

/// A slug safe as both a wire reference and a staged filename.
pub fn clean_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim().to_ascii_lowercase();
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !ok {
        return Err(AppError::bad_request(
            "name must be 1-64 chars of a-z, 0-9 and dashes, starting alphanumeric",
        ));
    }
    Ok(name)
}

fn clean_list(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> =
        raw.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
    out.sort();
    out.dedup();
    out
}

fn clean_path(raw: &str) -> Result<String, AppError> {
    if !raw.starts_with('/') {
        return Err(AppError::bad_request("a path filter must be absolute"));
    }
    let trimmed = raw.trim_end_matches('/');
    Ok(if trimmed.is_empty() { "/".to_owned() } else { trimmed.to_owned() })
}

fn clean_match(m: ContextMatch) -> Result<ContextMatch, AppError> {
    let paths = clean_list(m.paths).iter().map(|p| clean_path(p)).collect::<Result<_, _>>()?;
    Ok(ContextMatch {
        machines: clean_list(m.machines),
        groups: clean_list(m.groups),
        group_machines: Vec::new(),
        paths: clean_list(paths),
        labels: clean_list(m.labels),
        adapters: clean_list(m.adapters.into_iter().map(|a| a.to_ascii_lowercase()).collect()),
        reach: m.reach,
        dispatch: m.dispatch,
        dispatchers: clean_list(m.dispatchers),
        profiles: clean_list(m.profiles),
    })
}

/// The legacy scope a filter maps onto: exactly one value under one of the
/// scoped keys, else `user`. Kept so `scope`/`scope_ref` stay readable.
#[must_use]
pub fn scope_of(m: &ContextMatch) -> (String, Option<String>) {
    let keys = [("machine", &m.machines), ("path", &m.paths), ("label", &m.labels)];
    let set: Vec<_> = keys.iter().filter(|(_, v)| !v.is_empty()).collect();
    match set.as_slice() {
        [(scope, values)] if values.len() == 1 && m.adapters.is_empty() && m.groups.is_empty() => {
            ((*scope).to_owned(), Some(values[0].clone()))
        }
        _ => ("user".to_owned(), None),
    }
}

/// The filter a legacy scope stands for.
#[must_use]
pub fn match_of(scope: &str, scope_ref: Option<&str>) -> ContextMatch {
    let one = || scope_ref.map(|r| vec![r.to_owned()]).unwrap_or_default();
    match scope {
        "machine" => ContextMatch { machines: one(), ..ContextMatch::default() },
        "path" => ContextMatch { paths: one(), ..ContextMatch::default() },
        "label" => ContextMatch { labels: one(), ..ContextMatch::default() },
        _ => ContextMatch::default(),
    }
}

/// Validate and normalize a spec. A non-empty `match` wins over
/// `scope`/`scope_ref`; either way both are returned in step.
pub fn clean_spec(spec: ContextItemSpec) -> Result<ContextItemSpec, AppError> {
    let bad = |m: &'static str| AppError::bad_request(m);
    let kind = spec.kind.trim().to_owned();
    if !KINDS.contains(&kind.as_str()) {
        return Err(bad("kind must be memory, prompt or rule"));
    }
    let title = spec.title.trim().to_owned();
    if title.chars().count() > 120 {
        return Err(bad("title is too long (max 120)"));
    }
    if kind == "rule" && spec.body.len() > MAX_RULE_BODY {
        return Err(bad("a rule body is too long (max 4KiB)"));
    }
    if spec.body.len() > MAX_BODY {
        return Err(bad("body is too long (max 64KiB)"));
    }
    let (scope, scope_ref, match_) = if spec.match_.is_empty() {
        let scope = Some(spec.scope.trim()).filter(|s| !s.is_empty()).unwrap_or("user").to_owned();
        if !SCOPES.contains(&scope.as_str()) {
            return Err(bad("unknown scope"));
        }
        let scope_ref = spec.scope_ref.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let scope_ref = match (scope.as_str(), scope_ref) {
            ("user", _) => None,
            (_, None) => return Err(bad("this scope needs a target")),
            ("path", Some(p)) if !p.starts_with('/') => {
                return Err(bad("a path scope must be absolute"));
            }
            ("path", Some(p)) => Some(clean_path(&p)?),
            (_, Some(v)) => Some(v),
        };
        let m = match_of(&scope, scope_ref.as_deref());
        (scope, scope_ref, m)
    } else {
        let m = clean_match(spec.match_)?;
        let (scope, scope_ref) = scope_of(&m);
        (scope, scope_ref, m)
    };
    let mut tags: Vec<String> = spec
        .tags
        .into_iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty() && t.len() <= 32)
        .collect();
    tags.sort();
    tags.dedup();
    Ok(ContextItemSpec {
        kind,
        name: clean_name(&spec.name)?,
        title,
        body: spec.body,
        scope,
        scope_ref,
        match_,
        tags,
        enabled: spec.enabled,
        must_deliver: spec.must_deliver,
    })
}

/// The editable half of an existing item.
#[must_use]
pub fn spec_of(item: &ContextItem) -> ContextItemSpec {
    ContextItemSpec {
        kind: item.kind.clone(),
        name: item.name.clone(),
        title: item.title.clone(),
        body: item.body.clone(),
        scope: item.scope.clone(),
        scope_ref: item.scope_ref.clone(),
        match_: ContextMatch { group_machines: Vec::new(), ..item.match_.clone() },
        tags: item.tags.clone(),
        enabled: item.enabled,
        must_deliver: Some(item.must_deliver),
    }
}

/// The title an item is shown and delivered under: a blank title stands for
/// its slug, so a later rename of the slug carries through.
#[must_use]
pub fn shown_title(item: &ContextItem) -> &str {
    let title = item.title.trim();
    if title.is_empty() { &item.name } else { title }
}

/// `item` with [`shown_title`] written in, for whatever leaves the server
/// for a session or a daemon.
#[must_use]
pub fn titled(mut item: ContextItem) -> ContextItem {
    if item.title.trim().is_empty() {
        item.title.clone_from(&item.name);
    }
    item
}

/// SQL ordering by [`shown_title`].
const BY_TITLE: &str = "lower(coalesce(nullif(btrim(title), ''), name)), name";

/// What a launch is resolved against.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpawnScope {
    #[serde(default)]
    pub machine_id: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub label_ids: Vec<String>,
    #[serde(default)]
    pub adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_owner: Option<Uuid>,
    /// Set on a dispatched worker and its children, which run on no machine
    /// of their owner's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<DispatchCoords>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DispatchCoords {
    /// The user who dispatched the work.
    pub owner: Uuid,
    #[serde(default)]
    pub dispatcher: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
}

/// Whether `dir` is at or under `prefix`, comparing whole path components so
/// `/src/foobar` does not match a `/src/foo` scope.
#[must_use]
pub fn path_matches(prefix: &str, dir: &str) -> bool {
    let norm = |p: &str| {
        p.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).map(str::to_owned).collect()
    };
    let (prefix, dir): (Vec<String>, Vec<String>) = (norm(prefix), norm(dir));
    prefix.len() <= dir.len() && prefix.iter().zip(&dir).all(|(a, b)| a == b)
}

/// Whether an item owned by `owner` reaches this launch. AND across keys, OR
/// within one key, an empty key matches anything. A non-empty key never
/// matches a launch that lacks that coordinate.
///
/// A machine launch is reached on the owner's own machines, or on any machine
/// with [`ContextReach::AllUsers`]. A dispatched worker is reached only with
/// `dispatch`, only when the owner dispatched it, and the `machines` key does
/// not apply to it.
#[must_use]
pub fn filter_matches(m: &ContextMatch, owner: Uuid, scope: &SpawnScope) -> bool {
    let any = |list: &[String], hit: &dyn Fn(&str) -> bool| {
        list.is_empty() || list.iter().any(|v| hit(v.as_str()))
    };
    let reached = scope.dispatch.as_ref().map_or_else(
        || {
            scope.machine_owner.is_some_and(|o| o == owner || m.reach == ContextReach::AllUsers)
                && on_machine(m, scope.machine_id.as_deref())
        },
        |d| {
            m.dispatch
                && d.owner == owner
                && any(&m.dispatchers, &|v| d.dispatcher.as_deref() == Some(v))
                && any(&m.profiles, &|v| d.profile.as_deref() == Some(v))
        },
    );
    reached
        && any(&m.paths, &|p| scope.working_dir.as_deref().is_some_and(|d| path_matches(p, d)))
        && any(&m.labels, &|l| scope.label_ids.iter().any(|id| id == l))
        && any(&m.adapters, &|a| scope.adapter.as_deref() == Some(a))
}

/// An item naming no machine and no group runs on every machine in its reach;
/// otherwise on the machines it names and the members of its groups.
pub(crate) fn on_machine(m: &ContextMatch, machine: Option<&str>) -> bool {
    (m.machines.is_empty() && m.groups.is_empty())
        || machine.is_some_and(|id| m.machines.iter().chain(&m.group_machines).any(|v| v == id))
}

/// Whether an enabled item's filter matches this launch.
#[must_use]
pub fn scope_matches(item: &ContextItem, scope: &SpawnScope) -> bool {
    item.enabled && filter_matches(&item.match_, item.user_id, scope)
}

/// The memories a spawn suggests: every enabled `memory` whose filter
/// matches. A suggestion only attaches once picked; rules are resolved by
/// [`resolve_rules`].
#[must_use]
pub fn matching_memories(items: &[ContextItem], scope: &SpawnScope) -> Vec<ContextItem> {
    let mut chosen: Vec<ContextItem> =
        items.iter().filter(|i| i.kind == "memory" && scope_matches(i, scope)).cloned().collect();
    sort_for_delivery(&mut chosen);
    chosen
}

/// The rules of [`cap::fit`] that are delivered.
#[must_use]
pub fn resolve_rules(items: &[ContextItem], scope: &SpawnScope) -> Vec<ContextItem> {
    cap::fit(items, scope).kept
}

/// Memories first in title order, then the prompt template. The picker, the
/// preamble and the launch all show this set, so its order is fixed here rather
/// than inherited from whatever order the rows were read in.
fn sort_for_delivery(items: &mut [ContextItem]) {
    items.sort_by(|a, b| {
        (a.kind != "memory", shown_title(a).to_lowercase(), a.id).cmp(&(
            b.kind != "memory",
            shown_title(b).to_lowercase(),
            b.id,
        ))
    });
}

/// The matching rules, then the explicit picks (memories and prompts, by id or
/// by name). A name a memory and a prompt share means the one an earlier pick
/// chose by id, else the memory.
///
/// Enabling a rule is the consent; a memory attaches only when picked,
/// whatever its filter matches. Picks are capped and come from `items` alone;
/// `shared` adds other users' rules.
#[must_use]
pub fn resolve_for_spawn(
    items: &[ContextItem],
    shared: &[ContextItem],
    picks: &[String],
    scope: &SpawnScope,
) -> Vec<ContextItem> {
    let mut chosen: Vec<ContextItem> = Vec::new();
    for pick in picks {
        let mut pickable = items.iter().filter(|i| i.kind != "rule");
        let item = pickable.clone().find(|i| i.id.to_string() == *pick).or_else(|| {
            let known = chosen.iter().any(|c| c.name == *pick);
            pickable.find(|i| !known && i.name == *pick)
        });
        if let Some(item) = item
            && !chosen.iter().any(|c| c.id == item.id)
        {
            chosen.push(item.clone());
        }
    }
    sort_for_delivery(&mut chosen);
    chosen.truncate(MAX_ITEMS_PER_SPAWN);
    let mut out = resolve_rules(&with_shared(items, shared), scope);
    out.extend(chosen);
    out.into_iter().map(titled).collect()
}

fn with_shared(items: &[ContextItem], shared: &[ContextItem]) -> Vec<ContextItem> {
    items.iter().chain(shared).cloned().collect()
}

/// Expand a prompt template: `{{cwd}}`, `{{name}}`, `{{topic}}`. An unknown
/// placeholder is left verbatim rather than blanked, so a typo is visible in
/// the turn instead of silently deleting text.
#[must_use]
pub fn expand_template(body: &str, cwd: &str, name: &str, topic: &str) -> String {
    body.replace("{{cwd}}", cwd).replace("{{name}}", name).replace("{{topic}}", topic)
}

#[must_use]
pub fn attached_ref(item: &ContextItem) -> AttachedContextRef {
    AttachedContextRef {
        id: item.id.to_string(),
        kind: item.kind.clone(),
        name: item.name.clone(),
        title: shown_title(item).to_owned(),
        version: item.version,
        source: None,
    }
}

/// The memories as one markdown document, the shape the daemon stages at
/// launch.
#[must_use]
pub fn render_memories(items: &[ContextItem]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("# Session context\n");
    for note in items {
        let _ = write!(out, "\n## {}\n\n{}\n", shown_title(note), note.body.trim());
    }
    out
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn list_for_user(pool: &PgPool, user_id: Uuid) -> Result<Vec<ContextItem>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM context_items WHERE user_id = $1 ORDER BY kind, {BY_TITLE}"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(ContextItem::from).collect())
}

/// Other users' rules set to reach every user's machines, from owners who are
/// still admins.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn list_shared_rules(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<Vec<ContextItem>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM context_items \
          WHERE context_items.user_id <> $1 AND kind = 'rule' AND enabled \
            AND filters->>'reach' = 'all_users' \
            AND EXISTS (SELECT 1 FROM user_acls a \
                         WHERE a.user_id = context_items.user_id AND a.scope = 'admin') \
          ORDER BY {BY_TITLE}"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(ContextItem::from).collect())
}

/// The owner of a machine, by its id.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn machine_owner(pool: &PgPool, machine_id: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(machine_id).ok()?;
    let owner = sqlx::query_scalar("SELECT user_id FROM machines WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await;
    match owner {
        Ok(owner) => owner,
        Err(e) => {
            tracing::warn!(%machine_id, error = %e, "machine owner lookup failed");
            None
        }
    }
}

/// Fill what a scope recorded before reach existed: the machine's owner, and
/// the dispatch a dispatched session ran as.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn complete_scope(pool: &PgPool, mut scope: StoredScope) -> StoredScope {
    if scope.dispatched && scope.coords.dispatch.is_none() {
        scope.coords.dispatch =
            Some(DispatchCoords { owner: scope.user_id, dispatcher: None, profile: None });
    }
    if scope.coords.machine_owner.is_none()
        && let Some(machine) = scope.coords.machine_id.as_deref()
    {
        scope.coords.machine_owner = machine_owner(pool, machine).await;
    }
    scope
}

/// The rules a launch at `scope` carries, and the ones that do not fit.
#[tracing::instrument(target = "otel", skip_all)]
async fn launch_rules(pool: &PgPool, scope: &StoredScope) -> Result<cap::Fit, sqlx::Error> {
    let (own, shared) = tokio::try_join!(
        list_for_user(pool, scope.user_id),
        list_shared_rules(pool, scope.user_id)
    )?;
    let fit = cap::fit(own.iter().chain(&shared), &scope.coords);
    Ok(cap::Fit { kept: fit.kept.into_iter().map(titled).collect(), ..fit })
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn get_many(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<ContextItem>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM context_items WHERE id = ANY($1) ORDER BY kind, {BY_TITLE}"
    )))
    .bind(ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(ContextItem::from).collect())
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn get_one(
    pool: &PgPool,
    user_id: Uuid,
    id: Uuid,
) -> Result<Option<ContextItem>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM context_items WHERE id = $1 AND user_id = $2"
    )))
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(ContextItem::from))
}

/// Every user's items, for an admin.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn list_every_owner(pool: &PgPool) -> Result<Vec<ContextItem>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM context_items ORDER BY kind, {BY_TITLE}, user_id"
    )))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(ContextItem::from).collect())
}

/// The item `id` when the caller may edit it: their own, or any for an admin.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn editable(pool: &PgPool, ctx: &AuthContext, id: Uuid) -> Result<ContextItem, AppError> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM context_items WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)"
    )))
    .bind(id)
    .bind(ctx.owner_filter())
    .fetch_optional(pool)
    .await?;
    row.map(ContextItem::from).ok_or_else(|| AppError::not_found("context item not found"))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn count_for_user(pool: &PgPool, user_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM context_items WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await
}

/// `pending` is an agent's proposal awaiting approval; `by_session` records
/// the agent session that wrote the row.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn insert(
    pool: &PgPool,
    user_id: Uuid,
    spec: &ContextItemSpec,
    pending: Option<&ContextItemSpec>,
    by_session: Option<&str>,
) -> Result<ContextItem, sqlx::Error> {
    let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO context_items \
            (user_id, kind, name, title, body, scope, scope_ref, filters, tags, enabled, \
             pending, created_by_session, updated_by_session, must_deliver) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12, \
                 COALESCE($13, false)) RETURNING {COLS}"
    )))
    .bind(user_id)
    .bind(&spec.kind)
    .bind(&spec.name)
    .bind(&spec.title)
    .bind(&spec.body)
    .bind(&spec.scope)
    .bind(spec.scope_ref.as_deref())
    .bind(Jsonb(spec.match_.clone()))
    .bind(&spec.tags)
    .bind(spec.enabled)
    .bind(pending.cloned().map(Jsonb))
    .bind(by_session)
    .bind(spec.must_deliver)
    .fetch_one(pool)
    .await?;
    let item: ContextItem = row.into();
    if pending.is_none() {
        revisions::keep(pool, &item, by_session.is_none().then_some(user_id)).await;
    }
    Ok(item)
}

/// Replace the item's live spec. `version` advances on every edit so a session
/// card can name the revision it received. A human edit (`by_session` `None`)
/// clears the agent provenance of the last edit.
pub async fn update(
    pool: &PgPool,
    user_id: Uuid,
    id: Uuid,
    spec: &ContextItemSpec,
    by_session: Option<&str>,
) -> Result<Option<ContextItem>, sqlx::Error> {
    update_by(pool, user_id, id, spec, by_session, by_session.is_none().then_some(user_id)).await
}

/// [`update`] of `owner`'s item, saved by `by_user`; the owner never changes.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn update_by(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    spec: &ContextItemSpec,
    by_session: Option<&str>,
    by_user: Option<Uuid>,
) -> Result<Option<ContextItem>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE context_items SET kind = $3, name = $4, title = $5, body = $6, scope = $7, \
            scope_ref = $8, filters = $9, tags = $10, enabled = $11, updated_by_session = $12, \
            must_deliver = COALESCE($13, must_deliver), \
            version = version + 1, updated_at = now() \
         WHERE id = $1 AND user_id = $2 RETURNING {COLS}"
    )))
    .bind(id)
    .bind(owner)
    .bind(&spec.kind)
    .bind(&spec.name)
    .bind(&spec.title)
    .bind(&spec.body)
    .bind(&spec.scope)
    .bind(spec.scope_ref.as_deref())
    .bind(Jsonb(spec.match_.clone()))
    .bind(&spec.tags)
    .bind(spec.enabled)
    .bind(by_session)
    .bind(spec.must_deliver)
    .fetch_optional(pool)
    .await?;
    revisions::kept(pool, row.map(ContextItem::from), by_user).await
}

/// Park an agent's proposed spec beside the live one, which stays untouched.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn propose(
    pool: &PgPool,
    user_id: Uuid,
    id: Uuid,
    spec: &ContextItemSpec,
    by_session: &str,
) -> Result<Option<ContextItem>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE context_items SET pending = $3, updated_by_session = $4, updated_at = now() \
         WHERE id = $1 AND user_id = $2 RETURNING {COLS}"
    )))
    .bind(id)
    .bind(user_id)
    .bind(Jsonb(spec.clone()))
    .bind(by_session)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(ContextItem::from))
}

/// An agent's new item that was never approved: its live half is an empty,
/// disabled placeholder.
#[must_use]
pub const fn is_unborn_proposal(item: &ContextItem) -> bool {
    item.pending.is_some()
        && item.created_by_session.is_some()
        && item.version == 1
        && !item.enabled
        && item.body.is_empty()
}

/// Make `approved` live (bumping `version`), or with `None` drop the proposal.
///
/// Dropping an unborn proposal deletes the item. `None` when it has nothing
/// pending or changed since `item` was read.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn settle_pending(
    pool: &PgPool,
    by_user: Uuid,
    item: &ContextItem,
    approved: Option<&ContextItemSpec>,
) -> Result<Option<ContextItem>, sqlx::Error> {
    if item.pending.is_none() {
        return Ok(None);
    }
    let user_id = item.user_id;
    let row: Option<Row> = match approved {
        Some(spec) => {
            let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "UPDATE context_items SET title = $3, body = $4, scope = $5, scope_ref = $6, \
                    filters = $7, tags = $8, enabled = $9, pending = NULL, \
                    must_deliver = COALESCE($12, must_deliver), \
                    version = version + 1, updated_at = now() \
                 WHERE id = $1 AND user_id = $2 AND pending IS NOT NULL \
                   AND version = $10 AND updated_at = $11 RETURNING {COLS}"
            )))
            .bind(item.id)
            .bind(user_id)
            .bind(&spec.title)
            .bind(&spec.body)
            .bind(&spec.scope)
            .bind(spec.scope_ref.as_deref())
            .bind(Jsonb(spec.match_.clone()))
            .bind(&spec.tags)
            .bind(spec.enabled)
            .bind(item.version)
            .bind(item.updated_at)
            .bind(spec.must_deliver)
            .fetch_optional(pool)
            .await?;
            return revisions::kept(pool, row.map(ContextItem::from), Some(by_user)).await;
        }
        None if is_unborn_proposal(item) => {
            let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "DELETE FROM context_items \
                 WHERE id = $1 AND user_id = $2 AND pending IS NOT NULL AND version = 1 \
                   AND updated_at = $3 RETURNING {COLS}"
            )))
            .bind(item.id)
            .bind(user_id)
            .bind(item.updated_at)
            .fetch_optional(pool)
            .await?;
            return Ok(row.map(|r| ContextItem { pending: None, ..ContextItem::from(r) }));
        }
        None => {
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "UPDATE context_items SET pending = NULL, updated_at = now() \
                 WHERE id = $1 AND user_id = $2 AND pending IS NOT NULL \
                   AND version = $3 AND updated_at = $4 RETURNING {COLS}"
            )))
            .bind(item.id)
            .bind(user_id)
            .bind(item.version)
            .bind(item.updated_at)
            .fetch_optional(pool)
            .await?
        }
    };
    Ok(row.map(ContextItem::from))
}

/// Approve or reject `item`'s proposal. An approval passes the same reach
/// checks as a human edit.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn settle_item(
    pool: &PgPool,
    ctx: &AuthContext,
    item: &ContextItem,
    approve: bool,
) -> Result<ContextItem, AppError> {
    let Some(spec) = reach::approved_spec(item) else {
        return Err(AppError::conflict("this item has no pending change"));
    };
    let approved = if approve {
        let (spec, keep) = (clean_spec(spec)?, targets::kept(item));
        Some(reach::resolve_owned_spec(pool, ctx, item.user_id, spec, &keep).await?)
    } else {
        None
    };
    settle_pending(pool, ctx.user_id, item, approved.as_ref())
        .await
        .map_err(db_err)?
        .ok_or_else(|| AppError::conflict("the item changed; reload and retry"))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn delete(pool: &PgPool, user_id: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("DELETE FROM context_items WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Record what a spawn resolved, keyed by the launch key the daemon will pull
/// its gateway env with: the memories and prompt it picked, frozen, and the
/// coordinates its rules are re-resolved against at every launch.
///
/// Best-effort: a failure costs the session its context, never its launch.
#[allow(clippy::too_long_first_doc_paragraph)]
#[tracing::instrument(target = "otel", skip_all)]
pub async fn remember_intent(
    pool: &PgPool,
    spawn_key: &str,
    items: &[ContextItem],
    scope: &StoredScope,
) {
    let ids: Vec<Uuid> = items.iter().filter(|i| i.kind != "rule").map(|i| i.id).collect();
    let done = cctui_telemetry::db::traced(
        "INSERT INTO session_context (spawn_key, item_ids, scope) VALUES ($1, $2, $3) \
         ON CONFLICT (spawn_key) DO UPDATE SET item_ids = EXCLUDED.item_ids, \
             scope = EXCLUDED.scope, rules = '[]', memories = '[]', dropped = '[]'",
        |sql| sqlx::query(sql).bind(spawn_key).bind(&ids).bind(Jsonb(scope)).execute(pool),
    )
    .await;
    if let Err(e) = done {
        tracing::warn!(%spawn_key, error = %e, "could not record the session context set");
    }
}

/// Re-key the spawn's context set onto the id the harness actually registered
/// under, so a later resume — which pulls gateway env by the real session id,
/// not the launch key — still resolves the same kit.
///
/// Idempotent.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn claim_intent(pool: &PgPool, session_id: &str, spawn_key: Option<&str>) {
    let Some(spawn_key) = spawn_key.filter(|k| *k != session_id) else { return };
    let done = sqlx::query(
        "INSERT INTO session_context (spawn_key, item_ids, scope, rules, memories, dropped) \
         SELECT $1, item_ids, scope, rules, memories, dropped FROM session_context \
          WHERE spawn_key = $2 \
         ON CONFLICT (spawn_key) DO UPDATE SET item_ids = EXCLUDED.item_ids, \
             scope = EXCLUDED.scope, rules = EXCLUDED.rules, memories = EXCLUDED.memories, \
             dropped = EXCLUDED.dropped",
    )
    .bind(session_id)
    .bind(spawn_key)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "could not re-key the session context set");
    }
}

/// A fork carries on its parent's conversation, so it launches with the
/// parent's memories and re-resolves rules at the parent's coordinates.
pub async fn inherit_intent(pool: &PgPool, child_key: &str, parent_id: &str) {
    claim_intent(pool, child_key, Some(parent_id)).await;
}

/// Like [`claim_intent`], but nothing else vouches for a fork's key, so only a
/// set recorded for `user_id` is claimed, and only once: the fork re-announces
/// itself, and a later claim would drop what was granted since.
#[allow(clippy::too_long_first_doc_paragraph)]
pub async fn claim_fork_intent(pool: &PgPool, session_id: &str, context_key: &str, user_id: Uuid) {
    if context_key == session_id {
        return;
    }
    let done = sqlx::query(
        "INSERT INTO session_context (spawn_key, item_ids, scope, rules, memories, dropped) \
         SELECT $1, item_ids, scope, rules, memories, dropped FROM session_context \
          WHERE spawn_key = $2 AND scope->>'user_id' = $3 \
         ON CONFLICT (spawn_key) DO NOTHING",
    )
    .bind(session_id)
    .bind(context_key)
    .bind(user_id.to_string())
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "could not re-key the fork's context set");
    }
}

struct Intent {
    item_ids: Vec<Uuid>,
    scope: Option<StoredScope>,
    rules: Vec<AttachedContextRef>,
    memories: Vec<AttachedContextRef>,
    dropped: Vec<AttachedContextRef>,
}

type IntentRow = (
    Vec<Uuid>,
    Option<Jsonb<StoredScope>>,
    Jsonb<Vec<AttachedContextRef>>,
    Jsonb<Vec<AttachedContextRef>>,
    Jsonb<Vec<AttachedContextRef>>,
);

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn intent_of(pool: &PgPool, session_id: &str) -> Result<Option<Intent>, sqlx::Error> {
    let row: Option<IntentRow> = sqlx::query_as(
        "SELECT item_ids, scope, rules, memories, dropped FROM session_context \
          WHERE spawn_key = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(item_ids, scope, Jsonb(rules), Jsonb(memories), Jsonb(dropped))| Intent {
        item_ids,
        scope: scope.map(|s| s.0),
        rules,
        memories,
        dropped,
    }))
}

/// Coordinates for a session with none stored (spawned before scopes were
/// recorded, or adopted), read off its row and labels.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn scope_of_session(
    pool: &PgPool,
    session_id: &str,
) -> Result<Option<StoredScope>, sqlx::Error> {
    type SessionRow = (Option<Uuid>, Option<Uuid>, Option<String>, Option<String>);
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT user_id, machine_uuid, working_dir, adapter_id FROM sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    let Some((Some(user_id), machine, working_dir, adapter)) = row else { return Ok(None) };
    let label_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT label_id FROM session_labels WHERE session_id = $1 ORDER BY label_id",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await?;
    let text = |s: Option<String>| s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let machine_owner: Option<Uuid> = match machine {
        Some(m) => {
            sqlx::query_scalar("SELECT user_id FROM machines WHERE id = $1")
                .bind(m)
                .fetch_optional(pool)
                .await?
        }
        None => None,
    };
    Ok(Some(StoredScope {
        user_id,
        coords: SpawnScope {
            machine_id: machine.map(|m| m.to_string()),
            working_dir: text(working_dir),
            label_ids: label_ids.iter().map(ToString::to_string).collect(),
            adapter: text(adapter),
            machine_owner,
            dispatch: None,
        },
        dispatched: false,
    }))
}

/// Never overwrites a scope the spawn stored. A session without one was not
/// started by cctui, or before scopes were kept: it is long past its first turn.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn adopt_scope(pool: &PgPool, session_id: &str) -> Option<StoredScope> {
    let scope = match scope_of_session(pool, session_id).await {
        Ok(scope) => scope?,
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "session scope lookup failed");
            return None;
        }
    };
    let done = sqlx::query(
        "INSERT INTO session_context (spawn_key, scope) \
         VALUES ($1, $2::jsonb || '{\"started\": true}'::jsonb) \
         ON CONFLICT (spawn_key) DO UPDATE SET scope = EXCLUDED.scope \
          WHERE session_context.scope IS NULL",
    )
    .bind(session_id)
    .bind(Jsonb(&scope))
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "could not record the session scope");
    }
    Some(scope)
}

async fn skips_rules(pool: &PgPool, session_id: &str) -> bool {
    crate::session_overrides::of(pool, session_id).await.is_ok_and(|own| own.skip_rules)
}

/// What one launch of `session_id` carries: its rules, re-resolved now against
/// the owner's current set, then the memories and prompt frozen at spawn.
///
/// What was delivered, at which version, and what did not fit is recorded for
/// the session card; the session itself is told by [`cap::Fit::notice`]. A
/// daemon also pulls to renew a token or to resume, see [`repeats_context`].
///
/// `with_rules` is whether the launching daemon can deliver rules; one that
/// predates them drops them silently, so they are neither sent nor recorded.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn for_launch(pool: &PgPool, session_id: &str, with_rules: bool) -> Vec<ContextItem> {
    let (ids, scope) = match intent_of(pool, session_id).await {
        Ok(Some(intent)) => (intent.item_ids, intent.scope),
        Ok(None) => (Vec::new(), None),
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "context intent lookup failed");
            return Vec::new();
        }
    };
    let scope = match scope {
        Some(scope) => Some(scope),
        None => adopt_scope(pool, session_id).await,
    };
    let repeats = repeats_context(scope.as_ref());
    let mut fit = cap::Fit::default();
    if let Some(scope) = scope.filter(|_| with_rules) {
        let scope = complete_scope(pool, scope).await;
        match launch_rules(pool, &scope).await {
            Ok(found) if skips_rules(pool, session_id).await => {
                fit = found.marked();
            }
            Ok(found) => fit = found,
            Err(e) => tracing::warn!(%session_id, error = %e, "rule lookup failed"),
        }
    }
    let frozen = match get_many(pool, &ids).await {
        Ok(items) => items.into_iter().filter(|i| i.kind != "rule").map(titled).collect(),
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "context item lookup failed");
            Vec::new()
        }
    };
    if !fit.dropped.is_empty() {
        let dropped = fit.dropped_refs().into_iter().map(|r| r.name).collect::<Vec<_>>();
        tracing::warn!(%session_id, kept = fit.kept.len(), ?dropped, "rules past the launch cap");
    }
    record_delivery(pool, session_id, &fit, &frozen, repeats).await;
    let notice = fit.notice();
    fit.kept.into_iter().chain(notice).chain(frozen).collect()
}

fn memory_refs(items: &[ContextItem]) -> Vec<AttachedContextRef> {
    items.iter().filter(|i| i.kind == "memory").map(attached_ref).collect()
}

/// Whether every launch of the session hands it its context anew. Codex takes
/// it as instructions of the thread, on a resume too. Every other harness reads
/// it once, in the first turn, and what a later pull resolves never reaches it.
fn repeats_context(scope: Option<&StoredScope>) -> bool {
    scope.and_then(|s| s.coords.adapter.as_deref()) == Some("codex")
}

/// Records the first delivery, and later ones only for a harness that
/// `repeats` them. The `started` mark lives in the scope, so it follows the set
/// onto the session's id and onto a fork, which holds what its parent holds.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn record_delivery(
    pool: &PgPool,
    session_id: &str,
    fit: &cap::Fit,
    frozen: &[ContextItem],
    repeats: bool,
) {
    let rules: Vec<AttachedContextRef> = fit.kept.iter().map(attached_ref).collect();
    let done = sqlx::query(
        "UPDATE session_context SET rules = $2, memories = $3, dropped = $4, \
             scope = scope || '{\"started\": true}'::jsonb \
          WHERE spawn_key = $1 \
            AND ($5 OR NOT (coalesce(scope ? 'started', false) OR rules <> '[]' \
                            OR memories <> '[]' OR dropped <> '[]'))",
    )
    .bind(session_id)
    .bind(Jsonb(rules))
    .bind(Jsonb(memory_refs(frozen)))
    .bind(Jsonb(fit.dropped_refs()))
    .bind(repeats)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "could not record the delivered context");
    }
}

#[must_use]
pub fn merge_delivered(
    delivered: Vec<AttachedContextRef>,
    fresh: &[AttachedContextRef],
) -> Vec<AttachedContextRef> {
    let mut out: Vec<AttachedContextRef> =
        delivered.into_iter().filter(|d| !fresh.iter().any(|f| f.id == d.id)).collect();
    out.extend(fresh.iter().cloned());
    out
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn record_attached(pool: &PgPool, session_id: &str, picked: &[ContextItem]) {
    let delivered = match intent_of(pool, session_id).await {
        Ok(intent) => intent.map(|i| i.memories).unwrap_or_default(),
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "could not read the delivered memories");
            return;
        }
    };
    let merged = merge_delivered(delivered, &memory_refs(picked));
    let done = sqlx::query("UPDATE session_context SET memories = $2 WHERE spawn_key = $1")
        .bind(session_id)
        .bind(Jsonb(merged))
        .execute(pool)
        .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "could not record the attached memories");
    }
}

/// The memories a session holds, at the version delivered. One with no
/// delivery on record shows its current version; one deleted since delivery
/// still shows, since the session still has it.
#[must_use]
pub fn held_memories(
    granted: &[Uuid],
    current: &[ContextItem],
    delivered: &[AttachedContextRef],
) -> Vec<AttachedContextRef> {
    let granted: Vec<String> = granted.iter().map(ToString::to_string).collect();
    let mut out: Vec<AttachedContextRef> = delivered
        .iter()
        .filter(|d| d.kind == "memory" && granted.contains(&d.id))
        .cloned()
        .collect();
    for item in current.iter().filter(|i| i.kind == "memory") {
        if !out.iter().any(|d| d.id == item.id.to_string()) {
            out.push(attached_ref(item));
        }
    }
    out.sort_by(|a, b| (a.title.to_lowercase(), &a.id).cmp(&(b.title.to_lowercase(), &b.id)));
    out
}

/// Add items to a live session's granted set, so a relaunch restages them.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn grant(pool: &PgPool, session_id: &str, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO session_context (spawn_key, item_ids) VALUES ($1, $2) \
         ON CONFLICT (spawn_key) DO UPDATE SET item_ids = ARRAY( \
             SELECT DISTINCT unnest(session_context.item_ids || EXCLUDED.item_ids))",
    )
    .bind(session_id)
    .bind(ids)
    .execute(pool)
    .await
    .map(|_| ())
}

/// The prompt template the launch under `spawn_key` was given, if any.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn template_of(
    pool: &PgPool,
    spawn_key: &str,
) -> Result<Option<ContextItem>, sqlx::Error> {
    let Some(intent) = intent_of(pool, spawn_key).await? else { return Ok(None) };
    let items = get_many(pool, &intent.item_ids).await?;
    Ok(items.into_iter().find(|i| i.kind == "prompt"))
}

/// The context a `CctuiAgent` child inherits: the pinned set of the profile it
/// names, by name, the way the tool takes it, plus the rules its coordinates
/// match.
///
/// The same [`resolve_for_spawn`] the webui path uses, so a profile means the
/// same thing from a browser and from the tool. Best-effort throughout: a
/// child launches without context rather than not at all.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn resolve_for_child(
    pool: &PgPool,
    user_id: Uuid,
    profile_name: Option<&str>,
    scope: &SpawnScope,
) -> Vec<ContextItem> {
    let (items, shared) =
        match tokio::try_join!(list_for_user(pool, user_id), list_shared_rules(pool, user_id)) {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(error = %e, "child context lookup failed; spawning without it");
                return Vec::new();
            }
        };
    let mut picks = Vec::new();
    if let Some(name) = profile_name.map(str::trim).filter(|n| !n.is_empty()) {
        let pinned: Option<Vec<Uuid>> = sqlx::query_scalar(
            "SELECT context_items FROM session_profiles WHERE user_id = $1 AND name = $2",
        )
        .bind(user_id)
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap_or_default();
        picks.extend(pinned.unwrap_or_default().iter().map(Uuid::to_string));
    }
    // A child inherits what its profile pins, never what its cwd happens to
    // match; its rules still apply, as on every launch.
    resolve_for_spawn(&items, &shared, &picks, scope)
}

/// Stage `names` (memories of `owner`) into a live session as one file and
/// grant them to it. Unknown names are reported, not fatal.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner, session_id = %session_id))]
pub async fn attach_memories<S: SessionsContext>(
    state: &S,
    session_id: &str,
    owner: Uuid,
    names: &[String],
) -> Result<(Option<String>, AttachContextResponse), AppError> {
    let items = list_for_user(state.pool(), owner).await?;
    let mut picked: Vec<ContextItem> = Vec::new();
    let mut out = AttachContextResponse::default();
    for raw in names {
        let name = raw.trim().to_ascii_lowercase();
        if name.is_empty() || out.attached.contains(&name) || out.unknown.contains(&name) {
            continue;
        }
        let Some(item) = items.iter().find(|i| i.kind == "memory" && i.name == name) else {
            out.unknown.push(name);
            continue;
        };
        out.attached.push(name);
        picked.push(item.clone());
    }
    if picked.is_empty() {
        return Ok((None, out));
    }
    let file = cctui_proto::adapter::BootstrapFile {
        name: format!("context-{}.md", Utc::now().format("%Y%m%d%H%M%S")),
        content_b64: base64::engine::general_purpose::STANDARD.encode(render_memories(&picked)),
        blob: None,
    };
    let paths =
        crate::bus::stage_files(state, session_id, vec![file]).await.map_err(staging_error)?;
    let ids: Vec<Uuid> = picked.iter().map(|i| i.id).collect();
    grant(state.pool(), session_id, &ids).await?;
    record_attached(state.pool(), session_id, &picked).await;
    Ok((paths.into_iter().next(), out))
}

fn staging_error(err: crate::bus::BusError) -> AppError {
    use crate::bus::BusError;
    match err {
        BusError::NotFound => AppError::not_found("session not found"),
        err @ (BusError::NoDaemon(_) | BusError::Closed) => AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{err} — the session's machine is offline; try again"),
        ),
        BusError::Timeout => AppError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "timed out staging context on the session's machine",
        ),
        err @ BusError::Staging(_) => AppError::new(StatusCode::BAD_GATEWAY, err.to_string()),
        err => {
            tracing::error!(%err, "staging context failed");
            AppError::new(StatusCode::INTERNAL_SERVER_ERROR, "could not stage context")
        }
    }
}

/// The title of the "needs you" card an agent's proposal files.
#[must_use]
pub fn approval_title(kind: &str, name: &str) -> String {
    format!("Approve {kind} `{name}`")
}

/// Close the proposal's card on the session that filed it. Best-effort.
#[tracing::instrument(target = "otel", skip_all)]
async fn close_approval_card<S: SessionsContext>(state: &S, item: &ContextItem, approved: bool) {
    use cctui_proto::api::{UserActionResolver, UserActionStatus};
    let Some(session_id) = item.updated_by_session.as_deref() else { return };
    let title = approval_title(&item.kind, &item.name);
    let Ok(list) = state.user_actions_list(session_id).await else {
        return;
    };
    for open in list.iter().filter(|a| a.status.is_open() && a.title == title) {
        let note = if approved { "approved" } else { "rejected" };
        let status = if approved { UserActionStatus::Done } else { UserActionStatus::Dropped };
        if let Err(e) = state
            .user_actions_tick(session_id, open.id, status, Some(note), UserActionResolver::User)
            .await
        {
            tracing::warn!(%session_id, error = ?e, "could not close the approval card");
        }
    }
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct ListQuery {
    /// `all` lists every user's items and needs an admin.
    #[serde(default)]
    pub owners: Option<String>,
}

/// `GET /context` — every item the caller owns, or with `owners=all` every
/// user's.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list_items<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<ContextItem>>, AppError> {
    match q.owners.as_deref().map(str::trim).unwrap_or_default() {
        "" | "me" => Ok(Json(list_for_user(state.pool(), ctx.user_id).await?)),
        "all" if ctx.is_admin() => Ok(Json(list_every_owner(state.pool()).await?)),
        "all" => Err(AppError::forbidden("only an admin can list every user's context")),
        _ => Err(AppError::bad_request("owners must be me or all")),
    }
}

/// `POST /context` — create; 409 on a duplicate `(kind, name)`, 422 when the
/// rules marked for delivery alone would no longer fit a launch.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create_item<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(spec): Json<ContextItemSpec>,
) -> Result<(StatusCode, Json<SavedContextItem>), AppError> {
    let spec =
        reach::resolve_owned_spec(state.pool(), &ctx, ctx.user_id, clean_spec(spec)?, &[]).await?;
    let overflow = cap::admit(state.pool(), ctx.user_id, None, &spec).await?;
    let item = insert(state.pool(), ctx.user_id, &spec, None, None).await.map_err(db_err)?;
    Ok((StatusCode::CREATED, Json(SavedContextItem { item, overflow })))
}

/// `PATCH /context/{id}` — replace the spec of the caller's own item, or for an
/// admin of anyone's, who stays its owner.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn update_item<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateContextItemRequest>,
) -> Result<Json<SavedContextItem>, AppError> {
    let spec =
        req.spec.ok_or_else(|| AppError::bad_request("spec is required")).and_then(clean_spec)?;
    let before = editable(state.pool(), &ctx, id).await?;
    let (owner, keep) = (before.user_id, targets::kept(&before));
    let spec = reach::resolve_owned_spec(state.pool(), &ctx, owner, spec, &keep).await?;
    let overflow = cap::admit(state.pool(), owner, Some(&before), &spec).await?;
    let row =
        update_by(state.pool(), owner, id, &spec, None, Some(ctx.user_id)).await.map_err(db_err)?;
    row.map(|item| Json(SavedContextItem { item, overflow }))
        .ok_or_else(|| AppError::not_found("context item not found"))
}

/// `DELETE /context/{id}` — the caller's own item, or for an admin anyone's.
/// Sessions already launched with it keep the copy they were staged.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn delete_item<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let owner = editable(state.pool(), &ctx, id).await?.user_id;
    if delete(state.pool(), owner, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::not_found("context item not found"))
    }
}

/// Refuses a settle aimed at a version of `item` other than the one the
/// client rendered.
fn check_rendered(item: &ContextItem, seen: &SettlePendingRequest) -> Result<(), AppError> {
    let stale = seen.version.is_some_and(|v| v != item.version)
        || seen.updated_at.is_some_and(|at| at != item.updated_at);
    if stale {
        return Err(AppError::conflict("the item changed; reload and retry"));
    }
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn settle<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    id: Uuid,
    approve: bool,
    seen: Option<Json<SettlePendingRequest>>,
) -> Result<Json<SavedContextItem>, AppError> {
    let before = editable(state.pool(), ctx, id).await?;
    check_rendered(&before, &seen.map(|Json(seen)| seen).unwrap_or_default())?;
    let item = settle_item(state.pool(), ctx, &before, approve).await?;
    close_approval_card(state, &before, approve).await;
    let overflow = if approve { cap::check(state.pool(), &item).await?.overflow } else { None };
    Ok(Json(SavedContextItem { item, overflow }))
}

/// `POST /context/{id}/pending/approve` — make an agent's proposal live.
pub async fn approve_pending<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    seen: Option<Json<SettlePendingRequest>>,
) -> Result<Json<SavedContextItem>, AppError> {
    settle(&state, &ctx, id, true, seen).await
}

/// `POST /context/{id}/pending/reject` — drop an agent's proposal; the live
/// spec is untouched.
pub async fn reject_pending<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    seen: Option<Json<SettlePendingRequest>>,
) -> Result<Json<SavedContextItem>, AppError> {
    settle(&state, &ctx, id, false, seen).await
}

/// Query for `GET /context/resolve`: what a launch into these coordinates
/// would carry. Backs the spawn modal's rule row and pre-checked memories.
#[derive(Debug, Default, serde::Deserialize)]
pub struct ResolveQuery {
    #[serde(default)]
    pub machine_id: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Comma-separated label ids.
    #[serde(default)]
    pub labels: Option<String>,
    #[serde(default)]
    pub adapter: Option<String>,
    /// Resolve as a worker the caller dispatches, on no machine.
    #[serde(default)]
    pub dispatch: bool,
    #[serde(default)]
    pub dispatcher: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
}

/// The user and coordinates a launch at `q` resolves against.
///
/// As the spawn and dispatch paths record them: an admin's spawn on another
/// user's machine belongs to that user, its labels are mapped onto that
/// user's, and a blank adapter is the one the spawn defaults to. With no
/// machine, a machine of the caller's.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn preview_scope(
    pool: &PgPool,
    ctx: &AuthContext,
    q: ResolveQuery,
) -> Result<StoredScope, AppError> {
    let blank = |s: Option<String>| s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let label_ids: Vec<String> = q
        .labels
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let mut coords = SpawnScope {
        machine_id: None,
        working_dir: blank(q.working_dir),
        label_ids,
        adapter: blank(q.adapter),
        machine_owner: None,
        dispatch: None,
    };
    if q.dispatch {
        coords.dispatch = Some(DispatchCoords {
            owner: ctx.user_id,
            dispatcher: blank(q.dispatcher),
            profile: blank(q.profile),
        });
        return Ok(StoredScope { user_id: ctx.user_id, coords, dispatched: true });
    }
    let Some(machine) = blank(q.machine_id) else {
        coords.machine_owner = Some(ctx.user_id);
        return Ok(StoredScope { user_id: ctx.user_id, coords, dispatched: false });
    };
    let no_machine = || AppError::not_found("no such machine");
    let machine = Uuid::parse_str(&machine).map_err(|_| no_machine())?;
    let owner = machine_owner(pool, &machine.to_string()).await.ok_or_else(no_machine)?;
    coords.label_ids = owner_labels(pool, &coords.label_ids, ctx.owner_filter(), owner).await;
    coords.machine_id = Some(machine.to_string());
    coords.machine_owner = Some(owner);
    coords.adapter =
        Some(coords.adapter.unwrap_or_else(|| cctui_proto::harness::HARNESS_CLAUDE_CODE.into()));
    Ok(StoredScope { user_id: ctx.owner_filter().unwrap_or(owner), coords, dispatched: false })
}

/// The labels a spawn would carry, in `owner`'s vocabulary.
///
/// As [`crate::spawn_labels::for_spawn`] maps them, without creating the
/// owner's copies: a label the owner lacks matches none of its rules yet.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn owner_labels(
    pool: &PgPool,
    label_ids: &[String],
    visible_to: Option<Uuid>,
    owner: Uuid,
) -> Vec<String> {
    let requested = crate::spawn_labels::parse_label_ids(label_ids);
    if requested.is_empty() {
        return Vec::new();
    }
    let mapped: Result<Vec<Uuid>, sqlx::Error> = sqlx::query_scalar(
        "SELECT DISTINCT o.id FROM labels r \
           JOIN labels o ON o.user_id = $2 AND lower(o.name) = lower(r.name) \
          WHERE r.id = ANY($1) AND ($3::uuid IS NULL OR r.user_id = $3)",
    )
    .bind(&requested)
    .bind(owner)
    .bind(visible_to)
    .fetch_all(pool)
    .await;
    match mapped {
        Ok(ids) => ids.iter().map(ToString::to_string).collect(),
        Err(e) => {
            tracing::warn!(error = %e, "could not map the preview labels");
            Vec::new()
        }
    }
}

/// `GET /context/resolve`.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn resolve_items<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(q): Query<ResolveQuery>,
) -> Result<Json<ResolvedContextResponse>, AppError> {
    let organising = state.config().features.contains(cctui_proto::features::Feature::Organising);
    let q = ResolveQuery { labels: q.labels.filter(|_| organising), ..q };
    let scope = preview_scope(state.pool(), &ctx, q).await?;
    let own = list_for_user(state.pool(), scope.user_id).await?;
    let fit = launch_rules(state.pool(), &scope).await?;
    Ok(Json(ResolvedContextResponse {
        dropped: fit.dropped_refs(),
        total_bytes: fit.total_bytes(),
        max_bytes: u32::try_from(MAX_RULES_PER_LAUNCH).unwrap_or(u32::MAX),
        rules: fit.kept,
        memories: matching_memories(&own, &scope.coords).into_iter().map(titled).collect(),
    }))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
async fn require_session_owner<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
) -> Result<Uuid, AppError> {
    match crate::authz::session_owner(session_id, state.pool()).await? {
        Some(owner) if owner == ctx.user_id => Ok(owner),
        Some(_) => Err(AppError::forbidden("not your session")),
        None => Err(AppError::not_found("no such session")),
    }
}

/// `GET /sessions/{id}/context` — the rules the latest launch delivered and
/// the memories the session holds, each at the version it received.
pub async fn session_context<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionContextResponse>, AppError> {
    Ok(Json(received_context(state.pool(), &session_id).await?))
}

/// What `session_id` received, each entry with its [`ContextSource`].
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn received_context(
    pool: &PgPool,
    session_id: &str,
) -> Result<SessionContextResponse, sqlx::Error> {
    let Some(intent) = intent_of(pool, session_id).await? else {
        return Ok(SessionContextResponse::default());
    };
    let rule_ids = intent.rules.iter().filter_map(|r| Uuid::parse_str(&r.id).ok());
    let ids: Vec<Uuid> = intent.item_ids.iter().copied().chain(rule_ids).collect();
    let current = get_many(pool, &ids).await?;
    let memories = held_memories(&intent.item_ids, &current, &intent.memories)
        .into_iter()
        .map(|m| AttachedContextRef { source: Some(ContextSource::Attached), ..m })
        .collect();
    Ok(SessionContextResponse {
        rules: sourced_rules(intent.rules, &current),
        memories,
        dropped: intent.dropped,
    })
}

/// A rule naming no machine and no group reached the session as an
/// all-machines rule; one naming either reached it on this machine.
#[must_use]
pub const fn rule_source(m: &ContextMatch) -> ContextSource {
    if m.machines.is_empty() && m.groups.is_empty() {
        ContextSource::AllMachines
    } else {
        ContextSource::ThisMachine
    }
}

#[must_use]
pub fn sourced_rules(
    delivered: Vec<AttachedContextRef>,
    current: &[ContextItem],
) -> Vec<AttachedContextRef> {
    delivered
        .into_iter()
        .map(|r| {
            let source = current
                .iter()
                .find(|i| i.kind == "rule" && i.id.to_string() == r.id)
                .map(|i| rule_source(&i.match_));
            AttachedContextRef { source, ..r }
        })
        .collect()
}

/// `POST /sessions/{id}/context` — stage memories into a live session and tell
/// it, in one turn, where they are.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn attach_to_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Json(req): Json<AttachContextRequest>,
) -> Result<Json<AttachContextResponse>, AppError> {
    let owner = require_session_owner(&state, &ctx, &session_id).await?;
    if req.names.iter().all(|n| n.trim().is_empty()) {
        return Err(AppError::bad_request("names is required"));
    }
    let (path, out) = attach_memories(&state, &session_id, owner, &req.names).await?;
    if let Some(path) = path {
        announce_attached(&state, &session_id, &out.attached, &path).await;
    }
    Ok(Json(out))
}

/// The one turn naming the staged file. A failure leaves the file staged and
/// granted, so it is logged rather than unwinding the attach.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn announce_attached<S: SessionsContext>(
    state: &S,
    session_id: &str,
    names: &[String],
    path: &str,
) {
    let text = format!(
        "[cctui] context attached: {}. Read `{path}` now and follow it for the rest of this \
         session.",
        names.join(", ")
    );
    let env = state.resume_env_for_session(session_id).await;
    let command_id = Uuid::new_v4();
    crate::lending::others_speak(state.bus(), session_id, Some(command_id));
    let sent = crate::ws::send_tracked(
        state,
        session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::Reply {
            local_id: session_id.to_owned(),
            recover_auth: false,
            text,
            ask_picks: None,
            env,
            command_id: Some(command_id),
            turn_id: None,
            prompt_id: None,
        },
    )
    .await;
    if let Err(err) = sent {
        tracing::warn!(%session_id, %err, "context staged but the announcing turn was not sent");
    }
}

#[cfg(test)]
pub mod test_items {
    use super::{ContextItem, ContextMatch, Uuid};

    #[must_use]
    pub fn rule(owner: Uuid, name: &str, m: ContextMatch) -> ContextItem {
        ContextItem {
            id: Uuid::new_v4(),
            user_id: owner,
            kind: "rule".to_owned(),
            name: name.to_owned(),
            title: name.to_owned(),
            body: format!("body of {name}"),
            scope: "user".to_owned(),
            scope_ref: None,
            match_: m,
            tags: Vec::new(),
            enabled: true,
            must_deliver: false,
            version: 1,
            pending: None,
            created_by_session: None,
            updated_by_session: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[must_use]
    pub fn names(items: &[ContextItem]) -> Vec<&str> {
        items.iter().map(|i| i.name.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn item(kind: &str, name: &str, scope: &str, scope_ref: Option<&str>) -> ContextItem {
        ContextItem {
            id: Uuid::new_v4(),
            user_id: Uuid::nil(),
            kind: kind.to_owned(),
            name: name.to_owned(),
            title: name.to_owned(),
            body: format!("body of {name}"),
            scope: scope.to_owned(),
            scope_ref: scope_ref.map(str::to_owned),
            match_: match_of(scope, scope_ref),
            tags: Vec::new(),
            enabled: true,
            must_deliver: false,
            version: 1,
            pending: None,
            created_by_session: None,
            updated_by_session: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn rule(name: &str, m: ContextMatch) -> ContextItem {
        let mut r = item("rule", name, "user", None);
        r.match_ = m;
        r
    }

    fn names(items: &[ContextItem]) -> Vec<&str> {
        items.iter().map(|i| i.name.as_str()).collect()
    }

    /// Admins' all-users rules from tests running beside this one on the same
    /// database reach every launch; an assertion counts only its own users'.
    fn only(items: Vec<ContextItem>, users: &[Uuid]) -> Vec<ContextItem> {
        items.into_iter().filter(|i| users.contains(&i.user_id)).collect()
    }

    fn own_refs(refs: Vec<AttachedContextRef>, ids: &[Uuid]) -> Vec<AttachedContextRef> {
        refs.into_iter().filter(|r| ids.iter().any(|id| id.to_string() == r.id)).collect()
    }

    fn at(adapter: &str, dir: &str) -> SpawnScope {
        SpawnScope {
            machine_id: Some("m-1".into()),
            working_dir: Some(dir.into()),
            label_ids: Vec::new(),
            adapter: Some(adapter.into()),
            machine_owner: Some(Uuid::nil()),
            dispatch: None,
        }
    }

    fn owned_at(owner: Uuid, adapter: &str, dir: &str) -> SpawnScope {
        SpawnScope { machine_owner: Some(owner), ..at(adapter, dir) }
    }

    fn home() -> SpawnScope {
        SpawnScope { machine_owner: Some(Uuid::nil()), ..SpawnScope::default() }
    }

    #[test]
    fn a_path_scope_matches_whole_components_only() {
        assert!(path_matches("/src/foo", "/src/foo"));
        assert!(path_matches("/src/foo", "/src/foo/bar"));
        assert!(path_matches("/src/foo/", "/src/foo/bar"));
        assert!(!path_matches("/src/foo", "/src/foobar"), "a prefix is not a parent");
        assert!(!path_matches("/src/foo", "/src"));
        assert!(!path_matches("/src/foo", "/other/foo"));
        assert!(path_matches("/", "/anything/at/all"));
    }

    #[test]
    fn every_scope_resolves_against_the_spawn_coordinates() {
        let items = vec![
            item("memory", "always", "user", None),
            item("memory", "this-box", "machine", Some("m-1")),
            item("memory", "other-box", "machine", Some("m-2")),
            item("memory", "in-repo", "path", Some("/w/repo")),
            item("memory", "elsewhere", "path", Some("/w/other")),
            item("memory", "tagged", "label", Some("lab-1")),
            item("memory", "untagged", "label", Some("lab-9")),
        ];
        let scope = SpawnScope {
            machine_id: Some("m-1".into()),
            working_dir: Some("/w/repo/crates".into()),
            label_ids: vec!["lab-1".into()],
            adapter: None,
            machine_owner: Some(Uuid::nil()),
            dispatch: None,
        };
        assert_eq!(
            names(&matching_memories(&items, &scope)),
            ["always", "in-repo", "tagged", "this-box"],
            "one per scope kind, in title order and never in row order"
        );
    }

    #[test]
    fn filter_keys_are_anded_values_ored_and_empty_means_any() {
        let nil = Uuid::nil();
        let m = ContextMatch {
            machines: vec!["m-1".into(), "m-2".into()],
            paths: vec!["/w/repo".into()],
            ..ContextMatch::default()
        };
        assert!(filter_matches(&m, nil, &at("codex", "/w/repo")));
        let other_box = SpawnScope { machine_id: Some("m-2".into()), ..at("codex", "/w/repo/x") };
        assert!(filter_matches(&m, nil, &other_box), "either machine");
        let third_box = SpawnScope { machine_id: Some("m-3".into()), ..at("codex", "/w/repo") };
        assert!(!filter_matches(&m, nil, &third_box), "machine AND path");
        assert!(!filter_matches(&m, nil, &at("codex", "/w/elsewhere")));
        assert!(filter_matches(&ContextMatch::default(), nil, &home()));

        let labelled = ContextMatch { labels: vec!["lab-1".into()], ..ContextMatch::default() };
        assert!(!filter_matches(&labelled, nil, &home()), "a missing coordinate");
        let with_label = SpawnScope { label_ids: vec!["lab-1".into()], ..home() };
        assert!(filter_matches(&labelled, nil, &with_label));
    }

    #[test]
    fn a_path_and_adapter_rule_attaches_only_to_that_adapter_under_that_path() {
        let items = vec![rule(
            "codex-repo",
            ContextMatch {
                paths: vec!["/w/repo".into()],
                adapters: vec!["codex".into()],
                ..ContextMatch::default()
            },
        )];
        assert_eq!(names(&resolve_rules(&items, &at("codex", "/w/repo/sub"))), ["codex-repo"]);
        assert!(resolve_rules(&items, &at("claude-code", "/w/repo/sub")).is_empty());
        assert!(resolve_rules(&items, &at("codex", "/w/repo2")).is_empty());
        assert!(
            resolve_rules(&items, &SpawnScope { adapter: None, ..at("codex", "/w/repo") })
                .is_empty(),
            "an adapter filter never matches a launch with no adapter"
        );
    }

    #[test]
    fn a_disabled_item_is_never_resolved() {
        let mut off = item("memory", "off", "user", None);
        off.enabled = false;
        assert!(matching_memories(&[off], &SpawnScope::default()).is_empty());

        let mut off_rule = rule("off-rule", ContextMatch::default());
        off_rule.enabled = false;
        assert!(resolve_rules(std::slice::from_ref(&off_rule), &at("codex", "/w")).is_empty());
        assert!(
            resolve_for_spawn(&[off_rule], &[], &["off-rule".to_owned()], &at("codex", "/w"))
                .is_empty(),
            "a pick never brings back a disabled rule"
        );
    }

    /// An agent's new rule is created disabled with its spec parked in
    /// `pending`, so it reaches no launch until the owner approves it.
    #[test]
    fn a_pending_rule_is_not_resolved_until_approved() {
        let mut proposed = rule("proposed", ContextMatch::default());
        proposed.enabled = false;
        proposed.body = String::new();
        proposed.pending = Some(ContextItemSpec {
            kind: "rule".into(),
            name: "proposed".into(),
            title: "proposed".into(),
            body: "do the thing".into(),
            enabled: true,
            ..ContextItemSpec::default()
        });
        assert!(resolve_rules(&[proposed.clone()], &at("codex", "/w")).is_empty());

        let pending = proposed.pending.take().expect("pending");
        proposed.body = pending.body;
        proposed.enabled = pending.enabled;
        assert_eq!(names(&resolve_rules(&[proposed], &at("codex", "/w"))), ["proposed"]);
    }

    #[test]
    fn rules_attach_unpicked_and_come_first() {
        let items = vec![
            item("memory", "note", "user", None),
            rule("zeta", ContextMatch::default()),
            rule("alpha", ContextMatch::default()),
            item("prompt", "reviewer", "user", None),
        ];
        let scope = at("claude-code", "/w");
        assert_eq!(names(&resolve_for_spawn(&items, &[], &[], &scope)), ["alpha", "zeta"]);
        let picks = ["reviewer".to_owned(), "note".to_owned()];
        assert_eq!(
            names(&resolve_for_spawn(&items, &[], &picks, &scope)),
            ["alpha", "zeta", "note", "reviewer"],
            "rules, then memories, then the prompt"
        );
        assert_eq!(
            names(&resolve_for_spawn(&items, &[], &["alpha".to_owned()], &scope)),
            ["alpha", "zeta"],
            "naming a rule never duplicates it"
        );
    }

    #[test]
    fn rules_past_the_launch_cap_are_dropped_from_the_tail() {
        let big = |name: &str| {
            let mut r = rule(name, ContextMatch::default());
            r.body = "x".repeat(MAX_RULE_BODY);
            r
        };
        let items: Vec<ContextItem> = ["a", "b", "c", "d", "e"].into_iter().map(big).collect();
        let kept = resolve_rules(&items, &at("codex", "/w"));
        assert_eq!(names(&kept), ["a", "b", "c", "d"], "16KiB holds four 4KiB rules");

        let mut small = rule("f", ContextMatch::default());
        small.body = "y".into();
        let mut items = items;
        items.push(small);
        assert_eq!(
            names(&resolve_rules(&items, &at("codex", "/w"))),
            ["a", "b", "c", "d"],
            "the cut is the tail in order, not a best fit"
        );
        let mut reversed = items.clone();
        reversed.reverse();
        assert_eq!(
            names(&resolve_rules(&reversed, &at("codex", "/w"))),
            ["a", "b", "c", "d"],
            "row order never changes the cut"
        );
    }

    /// A prompt template replaces the first turn, so it only ever arrives by
    /// an explicit pick.
    #[test]
    fn prompt_templates_are_never_auto_resolved() {
        let items = vec![item("prompt", "reviewer", "user", None)];
        assert!(matching_memories(&items, &SpawnScope::default()).is_empty());
        let picked =
            resolve_for_spawn(&items, &[], &["reviewer".to_owned()], &SpawnScope::default());
        assert_eq!(names(&picked), ["reviewer"]);
    }

    #[test]
    fn only_explicit_picks_attach_without_duplicating() {
        let items = vec![
            item("memory", "always", "user", None),
            item("memory", "hand-picked", "machine", Some("elsewhere")),
            item("prompt", "reviewer", "user", None),
        ];
        let picks = ["reviewer".to_owned(), "hand-picked".to_owned(), "hand-picked".to_owned()];
        let got = resolve_for_spawn(&items, &[], &picks, &home());
        assert_eq!(names(&got), ["hand-picked", "reviewer"], "memories first, prompt last");

        let manual = resolve_for_spawn(&items, &[], &["hand-picked".to_owned()], &home());
        assert_eq!(names(&manual), ["hand-picked"], "a matching memory is only a suggestion");
        assert!(resolve_for_spawn(&items, &[], &[], &home()).is_empty());
    }

    /// Profile parity: both spawn paths funnel into `resolve_for_spawn` with
    /// the profile's pinned names and the same coordinates, adapter included,
    /// so a webui spawn and a `CctuiAgent` child resolve the same kit — rules
    /// too. Both key the machine filter on the machine's uuid, never on the
    /// name a request happened to use.
    #[test]
    fn a_profile_resolves_the_same_kit_from_the_webui_and_from_the_tool() {
        let machine = Uuid::new_v4().to_string();
        let items = vec![
            item("memory", "always", "user", None),
            item("memory", "this-box", "machine", Some(&machine)),
            item("memory", "in-repo", "path", Some("/w/repo")),
            item("memory", "pinned", "machine", Some("somewhere-else")),
            item("prompt", "reviewer", "user", None),
            rule("everywhere", ContextMatch::default()),
            rule(
                "codex-here",
                ContextMatch {
                    machines: vec![machine.clone()],
                    adapters: vec!["codex".into()],
                    ..ContextMatch::default()
                },
            ),
            rule(
                "claude-only",
                ContextMatch { adapters: vec!["claude-code".into()], ..ContextMatch::default() },
            ),
        ];
        let pinned = ["pinned".to_owned(), "reviewer".to_owned()];
        let scope = SpawnScope {
            machine_id: Some(machine),
            working_dir: Some("/w/repo/crates".into()),
            label_ids: Vec::new(),
            adapter: Some("codex".into()),
            machine_owner: Some(Uuid::nil()),
            dispatch: None,
        };

        let from_webui = resolve_for_spawn(&items, &[], &pinned, &scope);
        let from_tool = resolve_for_spawn(&items, &[], &pinned, &scope);
        assert_eq!(names(&from_webui), names(&from_tool));
        assert_eq!(
            names(&from_webui),
            ["codex-here", "everywhere", "pinned", "reviewer"],
            "the matching rules plus the pins; a memory the profile did not pin stays out"
        );

        let elsewhere = SpawnScope { machine_id: Some(Uuid::new_v4().to_string()), ..scope };
        let got = resolve_for_spawn(&items, &[], &pinned, &elsewhere);
        assert_eq!(names(&got), ["everywhere", "pinned", "reviewer"], "pins attach anywhere");
    }

    /// Only the rules, which need no consent per spawn, attach unpicked. An
    /// old client's `auto: true` brings back no memory.
    #[test]
    fn a_spawn_that_asks_for_nothing_gets_only_its_rules() {
        let asked = cctui_proto::api::SpawnContext::default();
        assert!(!asked.auto);
        assert!(asked.items.is_empty());

        let items = vec![
            item("memory", "always", "user", None),
            item("memory", "in-repo", "path", Some("/w/repo")),
            rule("house", ContextMatch::default()),
        ];
        let scope = at("claude-code", "/w/repo");
        assert_eq!(
            names(&resolve_for_spawn(&items, &[], &asked.items, &scope)),
            ["house"],
            "a matching memory is not consent; a rule is"
        );
        let decoded: cctui_proto::api::SpawnContext =
            serde_json::from_str(r#"{"items":["always"]}"#).expect("decodes");
        assert!(!decoded.auto);
        assert_eq!(
            names(&resolve_for_spawn(&items, &[], &decoded.items, &scope)),
            ["house", "always"]
        );
        let legacy: cctui_proto::api::SpawnContext =
            serde_json::from_str(r#"{"items":[],"auto":true}"#).expect("decodes");
        assert!(legacy.auto);
        assert_eq!(names(&resolve_for_spawn(&items, &[], &legacy.items, &scope)), ["house"]);
    }

    #[test]
    fn a_pick_by_id_tells_a_note_from_a_template_of_the_same_name() {
        let note = item("memory", "review", "user", None);
        let template = item("prompt", "review", "user", None);
        let items = vec![note.clone(), template.clone()];
        let kinds = |picks: &[String]| -> Vec<String> {
            resolve_for_spawn(&items, &[], picks, &home()).into_iter().map(|i| i.kind).collect()
        };
        assert_eq!(kinds(&[template.id.to_string()]), ["prompt"]);
        assert_eq!(kinds(&[note.id.to_string(), template.id.to_string()]), ["memory", "prompt"]);
        assert_eq!(
            kinds(&[template.id.to_string(), "review".to_owned()]),
            ["prompt"],
            "the page sends a profile's pins by name too"
        );
        assert_eq!(kinds(&["review".to_owned()]), ["memory"]);
    }

    #[test]
    fn an_unknown_pick_is_ignored_rather_than_failing_the_spawn() {
        let items = vec![item("memory", "known", "user", None)];
        let got = resolve_for_spawn(&items, &[], &["ghost".to_owned()], &SpawnScope::default());
        assert!(got.is_empty());
    }

    #[test]
    fn the_resolved_set_is_capped() {
        let items: Vec<ContextItem> =
            (0..50).map(|i| item("memory", &format!("m{i:02}"), "user", None)).collect();
        let picks: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        assert_eq!(matching_memories(&items, &home()).len(), 50);
        assert_eq!(resolve_for_spawn(&items, &[], &picks, &home()).len(), MAX_ITEMS_PER_SPAWN);
    }

    #[test]
    fn templates_expand_known_placeholders_and_leave_typos_visible() {
        let out = expand_template("in {{cwd}} as {{name}} on {{topic}}", "/w", "rev", "auth");
        assert_eq!(out, "in /w as rev on auth");
        assert_eq!(expand_template("{{nope}}", "/w", "n", "t"), "{{nope}}");
    }

    #[test]
    fn names_are_slugs() {
        assert_eq!(clean_name(" House-Style ").unwrap(), "house-style");
        for bad in ["", "-leading", "has space", "has_underscore", "héllo", &"x".repeat(65)] {
            assert!(clean_name(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    fn spec(kind: &str, scope: &str, scope_ref: Option<&str>) -> ContextItemSpec {
        ContextItemSpec {
            kind: kind.to_owned(),
            name: "note".to_owned(),
            title: " House style ".to_owned(),
            body: "be terse".to_owned(),
            scope: scope.to_owned(),
            scope_ref: scope_ref.map(str::to_owned),
            match_: ContextMatch::default(),
            tags: vec![" Rust ".to_owned(), "rust".to_owned(), String::new()],
            enabled: true,
            must_deliver: None,
        }
    }

    #[test]
    fn a_spec_is_normalized_and_validated() {
        let ok = clean_spec(spec("memory", "path", Some("/w/repo/"))).expect("valid");
        assert_eq!(ok.title, "House style");
        assert_eq!(ok.scope_ref.as_deref(), Some("/w/repo"), "trailing slash normalized away");
        assert_eq!(ok.match_.paths, ["/w/repo"], "a legacy scope fills the filter");
        assert_eq!(ok.tags, ["rust"], "tags lowercased, deduped, blanks dropped");

        let user_scoped = clean_spec(spec("memory", "user", Some("ignored"))).expect("valid");
        assert!(user_scoped.scope_ref.is_none(), "user scope carries no target");
        assert!(user_scoped.match_.is_empty());

        assert!(clean_spec(spec("skill", "user", None)).is_err(), "skills are plugins");
        assert!(clean_spec(spec("rule", "user", None)).is_ok());
        assert!(clean_spec(spec("memory", "nonsense", None)).is_err());
        assert_eq!(clean_spec(spec("memory", " ", None)).expect("blank is user").scope, "user");
        assert!(clean_spec(spec("memory", "machine", None)).is_err(), "needs a target");
        assert!(clean_spec(spec("memory", "path", Some("relative"))).is_err());

        let mut huge = spec("memory", "user", None);
        huge.body = "x".repeat(MAX_BODY + 1);
        assert!(clean_spec(huge).is_err());

        let mut blank = spec("memory", "user", None);
        blank.title = "   ".to_owned();
        assert_eq!(clean_spec(blank).expect("a title is optional").title, "");
        let mut long = spec("memory", "user", None);
        long.title = "t".repeat(121);
        assert!(clean_spec(long).is_err(), "a title keeps its 120-char cap");
    }

    #[test]
    fn a_blank_title_shows_delivers_and_sorts_as_its_slug() {
        let mut untitled = rule("zeta", ContextMatch::default());
        untitled.title = String::new();
        let mut titled_rule = rule("alpha", ContextMatch::default());
        titled_rule.title = "Middle".into();
        assert_eq!(shown_title(&untitled), "zeta");
        assert_eq!(shown_title(&titled_rule), "Middle");
        assert_eq!(attached_ref(&untitled).title, "zeta");

        let mut early = rule("aardvark", ContextMatch::default());
        early.title = "  ".into();
        let got = resolve_for_spawn(&[untitled, titled_rule, early], &[], &[], &home());
        assert_eq!(names(&got), ["aardvark", "alpha", "zeta"], "sorted by the shown title");
        assert!(got.iter().all(|r| r.title == shown_title(r)), "delivered with the slug filled");

        let mut note = item("memory", "ops", "user", None);
        note.title = String::new();
        let doc = render_memories(&[note]);
        assert!(doc.contains("## ops\n\nbody of ops\n"), "{doc}");
    }

    #[test]
    fn a_rule_body_is_capped_at_4kib() {
        let mut at_cap = spec("rule", "user", None);
        at_cap.body = "x".repeat(MAX_RULE_BODY);
        assert!(clean_spec(at_cap).is_ok());

        let mut over = spec("rule", "user", None);
        over.body = "x".repeat(MAX_RULE_BODY + 1);
        let err = clean_spec(over).expect_err("over the rule cap");
        assert!(format!("{err:?}").contains("4KiB"), "{err:?}");

        let mut memory = spec("memory", "user", None);
        memory.body = "x".repeat(MAX_RULE_BODY + 1);
        assert!(clean_spec(memory).is_ok(), "the rule cap is for rules only");
    }

    #[test]
    fn a_match_wins_over_the_legacy_scope_and_keeps_it_in_step() {
        let mut s = spec("rule", "machine", Some("m-ignored"));
        s.match_ = ContextMatch {
            paths: vec!["/w/repo/".into(), " /w/repo".into()],
            adapters: vec![" Codex ".into()],
            ..ContextMatch::default()
        };
        let ok = clean_spec(s).expect("valid");
        assert_eq!(ok.match_.paths, ["/w/repo"], "normalized and deduped");
        assert_eq!(ok.match_.adapters, ["codex"]);
        assert_eq!((ok.scope.as_str(), ok.scope_ref), ("user", None), "two keys are no scope");

        let mut one = spec("memory", "user", None);
        one.match_ = ContextMatch { machines: vec!["m-1".into()], ..ContextMatch::default() };
        let ok = clean_spec(one).expect("valid");
        assert_eq!((ok.scope.as_str(), ok.scope_ref.as_deref()), ("machine", Some("m-1")));

        let mut relative = spec("memory", "user", None);
        relative.match_ = ContextMatch { paths: vec!["w/repo".into()], ..ContextMatch::default() };
        assert!(clean_spec(relative).is_err());

        let mut root = spec("memory", "user", None);
        root.match_ = ContextMatch { paths: vec!["/".into()], ..ContextMatch::default() };
        assert_eq!(clean_spec(root).expect("valid").match_.paths, ["/"]);
    }

    #[test]
    fn a_stored_scope_round_trips_through_its_column() {
        let stored = StoredScope {
            user_id: Uuid::new_v4(),
            coords: at("codex", "/w/repo"),
            dispatched: true,
        };
        let json = serde_json::to_value(&stored).expect("encodes");
        assert_eq!(json["adapter"], "codex", "coordinates are flat: {json}");
        let back: StoredScope = serde_json::from_value(json).expect("decodes");
        assert_eq!(back, stored);
        let legacy: StoredScope =
            serde_json::from_value(serde_json::json!({ "user_id": Uuid::nil() })).expect("decodes");
        assert!(!legacy.dispatched);
        assert_eq!(legacy.coords, SpawnScope::default());
    }

    #[test]
    fn attached_memories_render_as_one_titled_document() {
        let doc = render_memories(&[item("memory", "ops", "user", None)]);
        assert!(doc.starts_with("# Session context\n"), "{doc}");
        assert!(doc.contains("## ops\n\nbody of ops\n"), "{doc}");
    }

    async fn test_pool(tag: &str) -> Option<PgPool> {
        let url = cctui_server_kernel::test_support::db_url(tag)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    async fn seed_user(pool: &PgPool) -> Uuid {
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("ctx-{uid}"))
            .bind(format!("hctx-{uid}"))
            .execute(pool)
            .await
            .expect("seed user");
        uid
    }

    fn rule_spec(name: &str, body: &str, m: ContextMatch) -> ContextItemSpec {
        clean_spec(ContextItemSpec {
            kind: "rule".into(),
            name: name.into(),
            title: name.into(),
            body: body.into(),
            match_: m,
            ..ContextItemSpec::default()
        })
        .expect("valid rule")
    }

    /// Rules are re-resolved at every launch against the owner's current set,
    /// so an edit reaches the next launch of a running session and a resume
    /// under the re-keyed id; memories stay as the spawn froze them.
    #[tokio::test]
    async fn every_launch_re_resolves_rules_and_records_what_it_delivered() {
        let Some(pool) = test_pool("context_rules_per_launch").await else { return };
        let uid = seed_user(&pool).await;
        let codex = ContextMatch { adapters: vec!["codex".into()], ..ContextMatch::default() };
        let r = insert(&pool, uid, &rule_spec("house", "v1 body", codex), None, None)
            .await
            .expect("rule");
        let memory = clean_spec(ContextItemSpec {
            kind: "memory".into(),
            name: "note".into(),
            title: "Note".into(),
            body: "remember".into(),
            ..ContextItemSpec::default()
        })
        .expect("valid memory");
        let m = insert(&pool, uid, &memory, None, None).await.expect("memory");

        let key = format!("ctx-key-{}", Uuid::new_v4());
        let stored =
            StoredScope { user_id: uid, coords: owned_at(uid, "codex", "/w"), dispatched: false };
        remember_intent(&pool, &key, &[r.clone(), m.clone()], &stored).await;

        let first = only(for_launch(&pool, &key, true).await, &[uid]);
        assert_eq!(names(&first), ["house", "note"]);
        assert_eq!(first[0].body, "v1 body");

        let mut edited = spec_of(&r);
        edited.body = "v2 body".into();
        update(&pool, uid, r.id, &edited, None).await.expect("edit").expect("found");

        let session = format!("ctx-session-{}", Uuid::new_v4());
        claim_intent(&pool, &session, Some(&key)).await;
        let resumed = only(for_launch(&pool, &session, true).await, &[uid]);
        assert_eq!(names(&resumed), ["house", "note"], "the resume keeps the kit");
        assert_eq!(resumed[0].body, "v2 body", "the edit reaches the next launch");

        let Some(Intent { rules, memories, .. }) = intent_of(&pool, &session).await.expect("row")
        else {
            panic!("the re-keyed row exists");
        };
        let rules = own_refs(rules, &[r.id]);
        assert_eq!(rules.len(), 1);
        assert_eq!(memories.len(), 1);
        assert_eq!((memories[0].name.as_str(), memories[0].version), ("note", 1));
        assert_eq!((rules[0].name.as_str(), rules[0].version), ("house", 2));

        let legacy = only(for_launch(&pool, &session, false).await, &[uid]);
        assert_eq!(names(&legacy), ["note"], "a daemon that predates rules is not sent them");
        let Some(Intent { rules, .. }) = intent_of(&pool, &session).await.expect("row") else {
            panic!("the re-keyed row exists");
        };
        assert!(
            own_refs(rules, &[r.id]).is_empty(),
            "rules a daemon cannot deliver are not recorded as delivered"
        );

        let claude = StoredScope { coords: owned_at(uid, "claude-code", "/w"), ..stored };
        let other = format!("ctx-key-{}", Uuid::new_v4());
        remember_intent(&pool, &other, &[], &claude).await;
        assert!(
            only(for_launch(&pool, &other, true).await, &[uid]).is_empty(),
            "a codex rule skips claude"
        );

        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(vec![key, session, other])
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    /// A daemon pulls the context again to renew a token and to resume. Only
    /// codex hands it to the agent again, so only its record moves on.
    #[tokio::test]
    async fn a_later_pull_never_changes_what_a_first_turn_delivered() {
        let Some(pool) = test_pool("context_first_turn_record").await else { return };
        let uid = seed_user(&pool).await;
        let everywhere = ContextMatch::default();
        let rule = insert(&pool, uid, &rule_spec("house", "v1", everywhere), None, None)
            .await
            .expect("rule");
        let mut keys = Vec::new();
        for adapter in ["claude-code", "opencode", "gemini", "codex"] {
            let key = format!("ctx-key-{}", Uuid::new_v4());
            let scope = StoredScope {
                user_id: uid,
                coords: owned_at(uid, adapter, "/w"),
                dispatched: false,
            };
            remember_intent(&pool, &key, &[], &scope).await;
            for_launch(&pool, &key, true).await;
            keys.push(key);
        }
        let mut edited = spec_of(&rule);
        edited.body = "v2".into();
        update(&pool, uid, rule.id, &edited, None).await.expect("edit").expect("found");
        let held = async |key: &str| -> Vec<i32> {
            let got = received_context(&pool, key).await.expect("read");
            own_refs(got.rules, &[rule.id]).into_iter().map(|r| r.version).collect()
        };

        for (key, version) in keys.iter().zip([1, 1, 1, 2]) {
            let pulled = only(for_launch(&pool, key, true).await, &[uid]);
            assert_eq!(pulled[0].body, "v2", "the daemon is sent today's rules all the same");
            assert_eq!(held(key).await, [version], "{key}");
        }

        let fork = format!("ctx-key-{}", Uuid::new_v4());
        inherit_intent(&pool, &fork, &keys[0]).await;
        for_launch(&pool, &fork, true).await;
        assert_eq!(held(&fork).await, [1], "a fork holds its parent's first turn");
        keys.push(fork);

        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(keys)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn a_rule_made_after_the_first_turn_is_not_listed_as_received() {
        let Some(pool) = test_pool("context_rule_after_start").await else { return };
        let uid = seed_user(&pool).await;
        let key = format!("ctx-key-{}", Uuid::new_v4());
        let scope = StoredScope {
            user_id: uid,
            coords: owned_at(uid, "claude-code", "/w"),
            dispatched: false,
        };
        remember_intent(&pool, &key, &[], &scope).await;
        for_launch(&pool, &key, true).await;
        let session = format!("ctx-session-{}", Uuid::new_v4());
        claim_intent(&pool, &session, Some(&key)).await;

        let late = insert(&pool, uid, &rule_spec("late", "b", ContextMatch::default()), None, None)
            .await
            .expect("rule");
        for_launch(&pool, &session, true).await;
        let got = received_context(&pool, &session).await.expect("read");
        assert!(own_refs(got.rules, &[late.id]).is_empty(), "the agent never saw it");

        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(vec![key, session])
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[test]
    fn a_rule_naming_no_machine_is_an_all_machines_rule() {
        let all = rule("all", ContextMatch::default());
        let pathed =
            rule("pathed", ContextMatch { paths: vec!["/w".into()], ..ContextMatch::default() });
        let here =
            rule("here", ContextMatch { machines: vec!["m-1".into()], ..ContextMatch::default() });
        let grouped =
            rule("grouped", ContextMatch { groups: vec!["g".into()], ..ContextMatch::default() });
        let gone = AttachedContextRef { id: Uuid::new_v4().to_string(), ..attached_ref(&all) };
        let delivered: Vec<AttachedContextRef> =
            [&all, &pathed, &here, &grouped].into_iter().map(attached_ref).chain([gone]).collect();
        let got: Vec<Option<ContextSource>> =
            sourced_rules(delivered, &[all, pathed, here, grouped])
                .into_iter()
                .map(|r| r.source)
                .collect();
        assert_eq!(
            got,
            [
                Some(ContextSource::AllMachines),
                Some(ContextSource::AllMachines),
                Some(ContextSource::ThisMachine),
                Some(ContextSource::ThisMachine),
                None,
            ]
        );
    }

    /// An all-machines rule reaches every machine in its reach: the owner's
    /// own, and another user's only with an admin's all-users reach. The
    /// session lists every rule its launch received, with its source.
    #[tokio::test]
    async fn session_context_lists_all_machines_entries() {
        let Some(pool) = test_pool("session_context_all_machines").await else { return };
        let (owner, other) = (seed_user(&pool).await, seed_user(&pool).await);
        let everywhere = insert(
            &pool,
            owner,
            &rule_spec("everywhere", "b", ContextMatch::default()),
            None,
            None,
        )
        .await
        .expect("rule");
        let here = ContextMatch { machines: vec!["m-1".into()], ..ContextMatch::default() };
        let pinned =
            insert(&pool, owner, &rule_spec("pinned", "b", here), None, None).await.expect("rule");
        let note = note_spec("note", "remember", ContextMatch::default());
        let memory = insert(&pool, owner, &note, None, None).await.expect("memory");
        let ids = [everywhere.id, pinned.id, memory.id];
        let received = async |key: &str| {
            let got = received_context(&pool, key).await.expect("read");
            let mut all: Vec<(String, Option<ContextSource>)> = own_refs(got.rules, &ids)
                .into_iter()
                .chain(own_refs(got.memories, &ids))
                .map(|r| (r.name, r.source))
                .collect();
            all.sort_by(|a, b| a.0.cmp(&b.0));
            all
        };

        let mine = format!("ctx-session-{}", Uuid::new_v4());
        let home = StoredScope {
            user_id: owner,
            coords: owned_at(owner, "claude-code", "/w"),
            dispatched: false,
        };
        remember_intent(&pool, &mine, std::slice::from_ref(&memory), &home).await;
        for_launch(&pool, &mine, true).await;
        assert_eq!(
            received(&mine).await,
            [
                ("everywhere".to_owned(), Some(ContextSource::AllMachines)),
                ("note".to_owned(), Some(ContextSource::Attached)),
                ("pinned".to_owned(), Some(ContextSource::ThisMachine)),
            ]
        );

        let theirs = format!("ctx-session-{}", Uuid::new_v4());
        let away = StoredScope {
            user_id: other,
            coords: owned_at(other, "claude-code", "/w"),
            dispatched: false,
        };
        remember_intent(&pool, &theirs, &[], &away).await;
        assert!(
            only(for_launch(&pool, &theirs, true).await, &[owner]).is_empty(),
            "an owner-reach rule is not delivered on another user's machine"
        );
        assert!(received(&theirs).await.is_empty(), "so the session lists none");

        sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'admin')")
            .bind(owner)
            .execute(&pool)
            .await
            .expect("owner is an admin");
        let mut wide = spec_of(&everywhere);
        wide.match_.reach = ContextReach::AllUsers;
        update(&pool, owner, everywhere.id, &wide, None).await.expect("edit").expect("found");
        remember_intent(&pool, &theirs, &[], &away).await;
        let delivered = only(for_launch(&pool, &theirs, true).await, &[owner]);
        assert_eq!(names(&delivered), ["everywhere"]);
        assert_eq!(
            received(&theirs).await,
            [("everywhere".to_owned(), Some(ContextSource::AllMachines))],
            "a delivered all-users rule is listed with its source"
        );

        assert!(received_context(&pool, "never-launched").await.expect("read").rules.is_empty());

        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(vec![mine, theirs])
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM user_acls WHERE user_id = $1")
            .bind(owner)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(vec![owner, other])
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn a_proposal_leaves_the_live_rule_until_approved() {
        let Some(pool) = test_pool("context_rule_proposal").await else { return };
        let uid = seed_user(&pool).await;
        let live = rule_spec("house", "live", ContextMatch::default());
        let r = insert(&pool, uid, &live, None, None).await.expect("rule");

        let mut proposal = live.clone();
        proposal.body = "proposed".into();
        let parked =
            propose(&pool, uid, r.id, &proposal, "agent-1").await.expect("propose").expect("row");
        assert_eq!(parked.body, "live");
        assert_eq!(parked.version, r.version, "a proposal is not an edit");
        assert_eq!(parked.updated_by_session.as_deref(), Some("agent-1"));
        assert_eq!(parked.pending.as_ref().map(|p| p.body.as_str()), Some("proposed"));

        let me = human(uid, false);
        let approved = decide(&pool, &me, r.id, true).await.expect("approve");
        assert_eq!(approved.body, "proposed");
        assert_eq!(approved.version, r.version + 1);
        assert!(approved.pending.is_none());
        let again = decide(&pool, &me, r.id, true).await.expect_err("nothing pending");
        assert_eq!(again.status(), StatusCode::CONFLICT);

        propose(&pool, uid, r.id, &live, "agent-1").await.expect("propose").expect("row");
        let rejected = decide(&pool, &me, r.id, false).await.expect("reject");
        assert_eq!(rejected.body, "proposed", "a rejection leaves the live body");
        assert!(rejected.pending.is_none());

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    fn human(user_id: Uuid, admin: bool) -> AuthContext {
        let mut scopes = vec![crate::auth::Scope::Read, crate::auth::Scope::Dispatch];
        if admin {
            scopes.push(crate::auth::Scope::Admin);
        }
        AuthContext {
            user_id,
            key_id: Uuid::nil(),
            machine_id: None,
            scopes: scopes.into_iter().collect(),
            expires_at: None,
        }
    }

    async fn decide(
        pool: &PgPool,
        ctx: &AuthContext,
        id: Uuid,
        approve: bool,
    ) -> Result<ContextItem, AppError> {
        let item = get_one(pool, ctx.user_id, id).await.expect("lookup").expect("item");
        settle_item(pool, ctx, &item, approve).await
    }

    fn note_spec(name: &str, body: &str, m: ContextMatch) -> ContextItemSpec {
        clean_spec(ContextItemSpec {
            kind: "memory".into(),
            name: name.into(),
            title: name.into(),
            body: body.into(),
            match_: m,
            enabled: true,
            ..ContextItemSpec::default()
        })
        .expect("valid memory")
    }

    #[tokio::test]
    async fn approving_a_proposal_keeps_the_dispatch_toggle_set_since() {
        let Some(pool) = test_pool("context_approve_keeps_toggle").await else { return };
        let uid = seed_user(&pool).await;
        let live = note_spec("note", "live", ContextMatch::default());
        let r = insert(&pool, uid, &live, None, None).await.expect("memory");
        let proposal = ContextItemSpec { body: "proposed".into(), ..live.clone() };
        propose(&pool, uid, r.id, &proposal, "agent-1").await.expect("propose").expect("row");

        let mut toggled = live.clone();
        toggled.match_.dispatch = true;
        update(&pool, uid, r.id, &toggled, None).await.expect("toggle").expect("row");

        let approved = decide(&pool, &human(uid, false), r.id, true).await.expect("approve");
        assert_eq!(approved.body, "proposed", "the proposal's content goes live");
        assert!(approved.match_.dispatch, "the toggle set after the proposal stands");
        assert!(approved.pending.is_none());

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn approving_a_proposal_refuses_another_users_machine() {
        let Some(pool) = test_pool("context_approve_foreign_machine").await else { return };
        let (uid, other) = (seed_user(&pool).await, seed_user(&pool).await);
        let theirs = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(theirs)
            .bind(other)
            .bind(format!("m-{theirs}"))
            .bind(format!("mk-{theirs}"))
            .execute(&pool)
            .await
            .expect("seed machine");
        let live = note_spec("note", "live", ContextMatch::default());
        let r = insert(&pool, uid, &live, None, None).await.expect("memory");
        let foreign =
            ContextMatch { machines: vec![theirs.to_string()], ..ContextMatch::default() };
        let stale = note_spec("note", "proposed", foreign);
        propose(&pool, uid, r.id, &stale, "agent-1").await.expect("propose").expect("row");

        let err = decide(&pool, &human(uid, false), r.id, true).await.expect_err("foreign");
        assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let after = get_one(&pool, uid, r.id).await.expect("lookup").expect("row");
        assert_eq!(after.body, "live", "nothing went live");
        assert!(after.match_.machines.is_empty());
        assert!(after.pending.is_some(), "the proposal stays for the human to reject");

        sqlx::query("DELETE FROM machines WHERE id = $1").bind(theirs).execute(&pool).await.ok();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(vec![uid, other])
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn approving_an_all_users_item_needs_an_admin() {
        let Some(pool) = test_pool("context_approve_all_users").await else { return };
        let uid = seed_user(&pool).await;
        let wide = ContextMatch { reach: ContextReach::AllUsers, ..ContextMatch::default() };
        let live = note_spec("wide", "live", wide);
        let r = insert(&pool, uid, &live, None, None).await.expect("memory");
        let proposal = ContextItemSpec { body: "proposed".into(), ..live.clone() };
        propose(&pool, uid, r.id, &proposal, "agent-1").await.expect("propose").expect("row");

        let err = decide(&pool, &human(uid, false), r.id, true).await.expect_err("not admin");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        let after = get_one(&pool, uid, r.id).await.expect("lookup").expect("row");
        assert_eq!((after.body.as_str(), after.pending.is_some()), ("live", true));

        let approved = decide(&pool, &human(uid, true), r.id, true).await.expect("admin");
        assert_eq!(approved.body, "proposed");
        assert_eq!(approved.match_.reach, ContextReach::AllUsers);

        let narrow = note_spec("narrow", "live", ContextMatch::default());
        let n = insert(&pool, uid, &narrow, None, None).await.expect("memory");
        let widened = ContextItemSpec { body: "proposed".into(), ..live };
        propose(&pool, uid, n.id, &widened, "agent-1").await.expect("propose").expect("row");
        let approved = decide(&pool, &human(uid, false), n.id, true).await.expect("approve");
        assert_eq!(approved.body, "proposed");
        assert_eq!(
            approved.match_.reach,
            ContextReach::Owner,
            "a stored all-users reach is dropped"
        );

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    fn memory_ref(id: Uuid, title: &str, version: i32) -> AttachedContextRef {
        AttachedContextRef {
            id: id.to_string(),
            kind: "memory".into(),
            name: title.to_lowercase(),
            title: title.into(),
            version,
            source: None,
        }
    }

    #[test]
    fn a_session_shows_the_memory_version_it_received() {
        let mut note = item("memory", "note", "user", None);
        note.version = 5;
        let fresh = item("memory", "fresh", "user", None);
        let gone = Uuid::new_v4();
        let granted = [note.id, fresh.id, gone];
        let delivered = [memory_ref(note.id, "note", 3), memory_ref(gone, "gone", 2)];
        let held = held_memories(&granted, &[note, fresh.clone()], &delivered);
        let got: Vec<(&str, i32)> = held.iter().map(|r| (r.title.as_str(), r.version)).collect();
        assert_eq!(
            got,
            [("fresh", 1), ("gone", 2), ("note", 3)],
            "delivered versions win; undelivered show current; a deleted one stays"
        );

        let revoked = held_memories(&[fresh.id], &[fresh], &delivered);
        assert_eq!(revoked.len(), 1, "a delivery no longer granted is not held");
    }

    #[test]
    fn an_attach_lays_the_new_versions_over_the_delivered_ones() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let merged = merge_delivered(
            vec![memory_ref(a, "a", 1), memory_ref(b, "b", 1)],
            &[memory_ref(b, "b", 4)],
        );
        let got: Vec<(String, i32)> = merged.into_iter().map(|r| (r.title, r.version)).collect();
        assert_eq!(got, [("a".to_owned(), 1), ("b".to_owned(), 4)]);
    }

    #[test]
    fn only_a_never_approved_agent_item_is_unborn() {
        let mut unborn = rule("new", ContextMatch::default());
        unborn.enabled = false;
        unborn.body = String::new();
        unborn.created_by_session = Some("agent-1".into());
        unborn.pending = Some(ContextItemSpec { body: "proposed".into(), ..Default::default() });
        assert!(is_unborn_proposal(&unborn));

        let approved_once = ContextItem { version: 2, ..unborn.clone() };
        assert!(!is_unborn_proposal(&approved_once));
        let human_made = ContextItem { created_by_session: None, ..unborn.clone() };
        assert!(!is_unborn_proposal(&human_made), "a human's empty item is theirs to keep");
        let live = ContextItem { body: "live".into(), enabled: true, ..unborn.clone() };
        assert!(!is_unborn_proposal(&live));
        let settled = ContextItem { pending: None, ..unborn };
        assert!(!is_unborn_proposal(&settled));
    }

    #[tokio::test]
    async fn rejecting_a_brand_new_agent_rule_deletes_it() {
        let Some(pool) = test_pool("context_reject_unborn").await else { return };
        let uid = seed_user(&pool).await;
        let proposed = rule_spec("fresh", "do the thing", ContextMatch::default());
        let placeholder =
            ContextItemSpec { body: String::new(), enabled: false, ..proposed.clone() };
        let r = insert(&pool, uid, &placeholder, Some(&proposed), Some("agent-1"))
            .await
            .expect("insert");

        let me = human(uid, false);
        let gone = decide(&pool, &me, r.id, false).await.expect("reject");
        assert_eq!(gone.id, r.id);
        assert!(gone.pending.is_none());
        assert!(get_one(&pool, uid, r.id).await.expect("lookup").is_none(), "no empty husk");

        let kept = insert(&pool, uid, &placeholder, Some(&proposed), Some("agent-1"))
            .await
            .expect("insert");
        decide(&pool, &me, kept.id, true).await.expect("approve");
        propose(&pool, uid, kept.id, &proposed, "agent-1").await.expect("propose");
        decide(&pool, &me, kept.id, false).await.expect("reject");
        let after = get_one(&pool, uid, kept.id).await.expect("lookup").expect("still there");
        assert_eq!(after.body, "do the thing", "an approved rule survives a later rejection");

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn rejecting_a_superseded_proposal_keeps_the_newer_one() {
        let Some(pool) = test_pool("context_reject_stale").await else { return };
        let uid = seed_user(&pool).await;
        let v1 = rule_spec("fresh", "first idea", ContextMatch::default());
        let v2 = rule_spec("fresh", "second idea", ContextMatch::default());
        let placeholder = ContextItemSpec { body: String::new(), enabled: false, ..v1.clone() };

        let unborn =
            insert(&pool, uid, &placeholder, Some(&v1), Some("agent-1")).await.expect("insert");
        propose(&pool, uid, unborn.id, &v2, "agent-1").await.expect("propose").expect("row");
        let stale = settle_pending(&pool, uid, &unborn, None).await.expect("reject");
        assert!(stale.is_none(), "a reject of v1 must not delete the item carrying v2");
        let kept = get_one(&pool, uid, unborn.id).await.expect("lookup").expect("still there");
        assert_eq!(kept.pending.expect("v2 pending").body, "second idea");

        let me = human(uid, false);
        decide(&pool, &me, unborn.id, true).await.expect("approve");
        let seen =
            propose(&pool, uid, unborn.id, &v1, "agent-1").await.expect("propose").expect("row");
        propose(&pool, uid, unborn.id, &v2, "agent-1").await.expect("propose").expect("row");
        let stale = settle_pending(&pool, uid, &seen, None).await.expect("reject");
        assert!(stale.is_none(), "a reject of v1 must not drop v2");
        let after = get_one(&pool, uid, unborn.id).await.expect("lookup").expect("still there");
        assert_eq!(after.pending.expect("v2 pending").body, "second idea");

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn a_settle_of_what_the_client_rendered_refuses_a_newer_proposal() {
        let Some(pool) = test_pool("context_settle_rendered").await else { return };
        let uid = seed_user(&pool).await;
        let v1 = rule_spec("rendered", "first idea", ContextMatch::default());
        let v2 = rule_spec("rendered", "second idea", ContextMatch::default());
        let placeholder = ContextItemSpec { body: String::new(), enabled: false, ..v1.clone() };
        let rendered =
            insert(&pool, uid, &placeholder, Some(&v1), Some("agent-1")).await.expect("insert");
        let current =
            propose(&pool, uid, rendered.id, &v2, "agent-1").await.expect("propose").expect("row");

        let seen = |item: &ContextItem| SettlePendingRequest {
            version: Some(item.version),
            updated_at: Some(item.updated_at),
        };
        let err = check_rendered(&current, &seen(&rendered)).expect_err("v1 was rendered");
        assert!(matches!(err, AppError::Status(StatusCode::CONFLICT, _)), "{err:?}");
        let newer_version =
            SettlePendingRequest { version: Some(current.version + 1), updated_at: None };
        assert!(check_rendered(&current, &newer_version).is_err());
        assert!(check_rendered(&current, &seen(&current)).is_ok());
        assert!(check_rendered(&current, &SettlePendingRequest::default()).is_ok(), "old clients");
        let kept = get_one(&pool, uid, rendered.id).await.expect("lookup").expect("still there");
        assert_eq!(kept.pending.expect("v2 pending").body, "second idea");

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    async fn seed_session(pool: &PgPool, uid: Uuid, dir: &str, adapter: &str) -> (Uuid, String) {
        let mid = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(mid)
            .bind(uid)
            .bind(format!("m-{mid}"))
            .bind(format!("mk-{mid}"))
            .execute(pool)
            .await
            .expect("seed machine");
        let sid = format!("ctx-legacy-{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO sessions \
                 (id, machine_id, machine_uuid, working_dir, status, user_id, adapter_id) \
             VALUES ($1, $2, $3, $4, 'active', $5, $6)",
        )
        .bind(&sid)
        .bind(mid.to_string())
        .bind(mid)
        .bind(dir)
        .bind(uid)
        .bind(adapter)
        .execute(pool)
        .await
        .expect("seed session");
        (mid, sid)
    }

    /// A session with no stored scope resolves its rules against its own row
    /// and labels, and keeps those coordinates from then on.
    #[tokio::test]
    async fn a_session_without_a_stored_scope_still_gets_its_rules() {
        let Some(pool) = test_pool("context_legacy_scope").await else { return };
        let uid = seed_user(&pool).await;
        let (mid, sid) = seed_session(&pool, uid, "/w/repo", "codex").await;
        let label: Uuid = sqlx::query_scalar(
            "INSERT INTO labels (user_id, name, color) VALUES ($1, $2, '#888') RETURNING id",
        )
        .bind(uid)
        .bind(format!("lab-{sid}"))
        .fetch_one(&pool)
        .await
        .expect("seed label");
        sqlx::query("INSERT INTO session_labels (session_id, label_id) VALUES ($1, $2)")
            .bind(&sid)
            .bind(label)
            .execute(&pool)
            .await
            .expect("label the session");
        let here = ContextMatch {
            machines: vec![mid.to_string()],
            paths: vec!["/w".into()],
            labels: vec![label.to_string()],
            adapters: vec!["codex".into()],
            ..ContextMatch::default()
        };
        let here =
            insert(&pool, uid, &rule_spec("here", "b", here), None, None).await.expect("rule");
        let claude = ContextMatch { adapters: vec!["claude-code".into()], ..Default::default() };
        insert(&pool, uid, &rule_spec("claude", "b", claude), None, None).await.expect("rule");

        assert_eq!(names(&only(for_launch(&pool, &sid, true).await, &[uid])), ["here"]);
        let stored = ownership::launch_scope(&pool, &sid).await.expect("adopted");
        assert_eq!(stored.user_id, uid);
        assert_eq!(stored.coords.working_dir.as_deref(), Some("/w/repo"));
        assert_eq!(stored.coords.label_ids, [label.to_string()]);
        assert!(!stored.dispatched);
        let Some(Intent { rules, .. }) = intent_of(&pool, &sid).await.expect("row") else {
            panic!("the adopted row exists");
        };
        assert_eq!(own_refs(rules, &[here.id]).len(), 1, "the delivery is recorded for the card");

        let granted = format!("ctx-granted-{}", Uuid::new_v4());
        grant(&pool, &granted, &[]).await.expect("grant-only row");
        assert!(
            only(for_launch(&pool, &granted, true).await, &[uid]).is_empty(),
            "no session row, no scope"
        );

        let elsewhere = StoredScope {
            user_id: uid,
            coords: owned_at(uid, "claude-code", "/elsewhere"),
            dispatched: false,
        };
        sqlx::query("UPDATE session_context SET scope = $2 WHERE spawn_key = $1")
            .bind(&sid)
            .bind(Jsonb(&elsewhere))
            .execute(&pool)
            .await
            .expect("store a scope");
        assert_eq!(
            names(&only(for_launch(&pool, &sid, true).await, &[uid])),
            ["claude"],
            "a stored scope wins"
        );

        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(vec![sid.clone(), granted])
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&sid).execute(&pool).await.ok();
        sqlx::query("DELETE FROM machines WHERE id = $1").bind(mid).execute(&pool).await.ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn a_fork_claims_its_own_set_once_and_only_its_owners() {
        let Some(pool) = test_pool("context_fork_claim").await else { return };
        let uid = seed_user(&pool).await;
        let stranger = seed_user(&pool).await;
        let codex = ContextMatch { adapters: vec!["codex".into()], ..Default::default() };
        insert(&pool, uid, &rule_spec("house", "b", codex), None, None).await.expect("rule");

        let parent = format!("ctx-parent-{}", Uuid::new_v4());
        let stored =
            StoredScope { user_id: uid, coords: owned_at(uid, "codex", "/w"), dispatched: false };
        remember_intent(&pool, &parent, &[], &stored).await;
        let command_id = Uuid::new_v4().to_string();
        inherit_intent(&pool, &command_id, &parent).await;

        let thread = format!("ctx-fork-{}", Uuid::new_v4());
        claim_fork_intent(&pool, &thread, &command_id, stranger).await;
        assert!(intent_of(&pool, &thread).await.expect("lookup").is_none(), "not theirs");

        claim_fork_intent(&pool, &thread, &command_id, uid).await;
        assert_eq!(names(&only(for_launch(&pool, &thread, true).await, &[uid])), ["house"]);

        let note = clean_spec(ContextItemSpec {
            kind: "memory".into(),
            name: "note".into(),
            title: "Note".into(),
            body: "remember".into(),
            ..ContextItemSpec::default()
        })
        .expect("valid memory");
        let m = insert(&pool, uid, &note, None, None).await.expect("memory");
        grant(&pool, &thread, &[m.id]).await.expect("grant");
        claim_fork_intent(&pool, &thread, &command_id, uid).await;
        let kept = intent_of(&pool, &thread).await.expect("lookup").expect("row");
        assert_eq!(kept.item_ids, [m.id], "a re-announce never drops a later grant");

        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(vec![parent, command_id, thread])
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(vec![uid, stranger])
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn an_attach_records_the_version_it_staged() {
        let Some(pool) = test_pool("context_attach_version").await else { return };
        let uid = seed_user(&pool).await;
        let note = clean_spec(ContextItemSpec {
            kind: "memory".into(),
            name: "note".into(),
            title: "Note".into(),
            body: "v1".into(),
            ..ContextItemSpec::default()
        })
        .expect("valid memory");
        let m = insert(&pool, uid, &note, None, None).await.expect("memory");
        let sid = format!("ctx-attach-{}", Uuid::new_v4());
        grant(&pool, &sid, &[m.id]).await.expect("grant");
        record_attached(&pool, &sid, std::slice::from_ref(&m)).await;

        let edited = ContextItemSpec { body: "v2".into(), ..spec_of(&m) };
        update(&pool, uid, m.id, &edited, None).await.expect("edit").expect("found");

        let intent = intent_of(&pool, &sid).await.expect("lookup").expect("row");
        let current = get_many(&pool, &intent.item_ids).await.expect("items");
        assert_eq!(current[0].version, 2);
        let held = held_memories(&intent.item_ids, &current, &intent.memories);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].version, 1, "the session still holds what it was staged");

        sqlx::query("DELETE FROM session_context WHERE spawn_key = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn migration_175_adds_and_drops_the_delivered_memories() {
        let Some(pool) = test_pool("migration_175").await else { return };
        let mut conn = pool.acquire().await.expect("acquire");
        sqlx::raw_sql(
            "CREATE TEMP TABLE session_context ( \
                 spawn_key TEXT PRIMARY KEY, item_ids UUID[] NOT NULL DEFAULT '{}', \
                 scope JSONB, rules JSONB NOT NULL DEFAULT '[]'::jsonb, \
                 created_at TIMESTAMPTZ NOT NULL DEFAULT now()); \
             INSERT INTO session_context (spawn_key) VALUES ('old');",
        )
        .execute(&mut *conn)
        .await
        .expect("shadow table");
        let up = include_str!("../../../../migrations/175_session_context_delivered.up.sql");
        let down = include_str!("../../../../migrations/175_session_context_delivered.down.sql");
        sqlx::raw_sql(up).execute(&mut *conn).await.expect("175 up");
        sqlx::raw_sql(up).execute(&mut *conn).await.expect("175 up is idempotent");
        let memories: serde_json::Value =
            sqlx::query_scalar("SELECT memories FROM session_context WHERE spawn_key = 'old'")
                .fetch_one(&mut *conn)
                .await
                .expect("an existing row reads an empty delivery");
        assert_eq!(memories, serde_json::json!([]));
        sqlx::raw_sql(down).execute(&mut *conn).await.expect("175 down");
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM session_context")
            .fetch_one(&mut *conn)
            .await
            .expect("count");
        assert_eq!(rows, 1, "the down keeps every row");
    }

    /// Migration 174 runs against temp tables that shadow `context_items`,
    /// `session_context` and `context_tool_saves` on this connection, shaped as
    /// before 174.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one migration replayed up and down
    async fn migration_174_backfills_match_and_its_down_restores_the_old_shape() {
        let Some(pool) = test_pool("migration_174").await else { return };
        let mut conn = pool.acquire().await.expect("acquire");
        sqlx::raw_sql(
            "CREATE TEMP TABLE context_items ( \
                 id UUID PRIMARY KEY DEFAULT gen_random_uuid(), user_id UUID NOT NULL, \
                 kind TEXT NOT NULL, name TEXT NOT NULL, title TEXT NOT NULL, \
                 body TEXT NOT NULL DEFAULT '', scope TEXT NOT NULL DEFAULT 'user', \
                 scope_ref TEXT, tags TEXT[] NOT NULL DEFAULT '{}', \
                 enabled BOOLEAN NOT NULL DEFAULT TRUE, version INTEGER NOT NULL DEFAULT 1, \
                 created_at TIMESTAMPTZ NOT NULL DEFAULT now(), \
                 updated_at TIMESTAMPTZ NOT NULL DEFAULT now(), \
                 UNIQUE (user_id, kind, name), \
                 CHECK (kind IN ('memory', 'prompt')), \
                 CHECK (scope IN ('user', 'machine', 'path', 'label')), \
                 CHECK ((scope = 'user') = (scope_ref IS NULL))); \
             CREATE TEMP TABLE session_context ( \
                 spawn_key TEXT PRIMARY KEY, item_ids UUID[] NOT NULL DEFAULT '{}', \
                 created_at TIMESTAMPTZ NOT NULL DEFAULT now()); \
             CREATE TEMP TABLE context_tool_saves ( \
                 id BIGSERIAL PRIMARY KEY, session_id TEXT NOT NULL, \
                 created_at TIMESTAMPTZ NOT NULL DEFAULT now());",
        )
        .execute(&mut *conn)
        .await
        .expect("shadow tables");

        let uid = Uuid::new_v4();
        for (name, scope, scope_ref) in [
            ("u", "user", None),
            ("m", "machine", Some("m-1")),
            ("p", "path", Some("/w/repo")),
            ("l", "label", Some("lab-1")),
        ] {
            sqlx::query(
                "INSERT INTO context_items (user_id, kind, name, title, scope, scope_ref) \
                 VALUES ($1, 'memory', $2, $2, $3, $4)",
            )
            .bind(uid)
            .bind(name)
            .bind(scope)
            .bind(scope_ref)
            .execute(&mut *conn)
            .await
            .expect("seed");
        }

        let up = include_str!("../../../../migrations/174_context_rules.up.sql");
        let down = include_str!("../../../../migrations/174_context_rules.down.sql");
        sqlx::raw_sql(up).execute(&mut *conn).await.expect("174 up");

        let filters: Vec<(String, serde_json::Value)> =
            sqlx::query_as("SELECT name, filters FROM context_items ORDER BY name")
                .fetch_all(&mut *conn)
                .await
                .expect("filters");
        let by = |n: &str| filters.iter().find(|(name, _)| name == n).expect("row").1.clone();
        assert_eq!(by("u"), serde_json::json!({}));
        assert_eq!(by("m"), serde_json::json!({ "machines": ["m-1"] }));
        assert_eq!(by("p"), serde_json::json!({ "paths": ["/w/repo"] }));
        assert_eq!(by("l"), serde_json::json!({ "labels": ["lab-1"] }));

        sqlx::query(
            "INSERT INTO context_items (user_id, kind, name, title) VALUES ($1, 'rule', 'r', 'R')",
        )
        .bind(uid)
        .execute(&mut *conn)
        .await
        .expect("a rule fits after 174");
        sqlx::query("INSERT INTO session_context (spawn_key, scope) VALUES ('k', '{}')")
            .execute(&mut *conn)
            .await
            .expect("session_context gained scope");

        sqlx::raw_sql(down).execute(&mut *conn).await.expect("174 down");
        let kinds: Vec<String> = sqlx::query_scalar("SELECT DISTINCT kind FROM context_items")
            .fetch_all(&mut *conn)
            .await
            .expect("kinds");
        assert_eq!(kinds, ["memory"], "rules do not survive the down");
        let scopes: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT scope, scope_ref FROM context_items WHERE name = 'p'")
                .fetch_all(&mut *conn)
                .await
                .expect("scope readable");
        assert_eq!(scopes, [("path".to_owned(), Some("/w/repo".to_owned()))]);
        let has_filters: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
              WHERE table_schema LIKE 'pg_temp%' AND table_name = 'context_items' \
                AND column_name = 'filters')",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("columns");
        assert!(!has_filters);
        let rule_after_down = sqlx::query(
            "INSERT INTO context_items (user_id, kind, name, title) VALUES ($1, 'rule', 'r2', 'R')",
        )
        .bind(uid)
        .execute(&mut *conn)
        .await;
        assert!(rule_after_down.is_err(), "the kind check is restored");
    }

    fn dispatch(owner: Uuid, dispatcher: &str, profile: Option<&str>) -> SpawnScope {
        SpawnScope {
            working_dir: Some("/w".into()),
            adapter: Some("claude-code".into()),
            dispatch: Some(DispatchCoords {
                owner,
                dispatcher: Some(dispatcher.into()),
                profile: profile.map(str::to_owned),
            }),
            ..SpawnScope::default()
        }
    }

    #[test]
    fn an_item_reaches_only_its_owners_machines_by_default() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let open = ContextMatch::default();
        assert!(filter_matches(&open, a, &owned_at(a, "codex", "/w")));
        assert!(!filter_matches(&open, a, &owned_at(b, "codex", "/w")), "another user's machine");
        assert!(!filter_matches(&open, a, &SpawnScope::default()), "no machine, no owner");
        let listed = ContextMatch { machines: vec!["m-1".into()], ..ContextMatch::default() };
        assert!(!filter_matches(&listed, a, &owned_at(b, "codex", "/w")), "listed is no excuse");

        let wide = ContextMatch { reach: ContextReach::AllUsers, ..ContextMatch::default() };
        assert!(filter_matches(&wide, a, &owned_at(b, "codex", "/w")), "all users' machines");
        assert!(!filter_matches(&wide, a, &SpawnScope::default()), "still a machine");
        let wide_listed = ContextMatch { machines: vec!["m-2".into()], ..wide };
        assert!(
            !filter_matches(&wide_listed, a, &owned_at(b, "codex", "/w")),
            "machines still AND"
        );
    }

    #[test]
    fn a_dispatch_gets_no_item_without_the_opt_in_and_only_its_owners() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let worker = dispatch(a, "kube", Some("rev"));
        let open = ContextMatch::default();
        assert!(!filter_matches(&open, a, &worker), "no opt-in, no item");
        let wide = ContextMatch { reach: ContextReach::AllUsers, ..ContextMatch::default() };
        assert!(!filter_matches(&wide, a, &worker), "all users' machines are not dispatches");

        let opted = ContextMatch { dispatch: true, ..ContextMatch::default() };
        assert!(filter_matches(&opted, a, &worker));
        assert!(!filter_matches(&opted, b, &worker), "another user's dispatch");
        assert!(filter_matches(&opted, a, &owned_at(a, "codex", "/w")), "and the owner's machines");
        let pinned = ContextMatch { machines: vec!["m-9".into()], ..opted.clone() };
        assert!(filter_matches(&pinned, a, &worker), "machines do not apply to a worker");

        let kube = ContextMatch { dispatchers: vec!["kube".into()], ..opted.clone() };
        assert!(filter_matches(&kube, a, &worker));
        assert!(!filter_matches(&kube, a, &dispatch(a, "docker", Some("rev"))));
        let rev = ContextMatch { profiles: vec!["rev".into()], ..opted };
        assert!(filter_matches(&rev, a, &worker));
        assert!(!filter_matches(&rev, a, &dispatch(a, "kube", None)), "a profile is required");
        let narrow_only = ContextMatch { dispatchers: vec!["kube".into()], ..open };
        assert!(!filter_matches(&narrow_only, a, &worker), "narrowing is no opt-in");
    }

    #[test]
    fn shared_rules_join_the_launch_but_never_the_picks() {
        let (me, admin) = (Uuid::new_v4(), Uuid::new_v4());
        let mut theirs = item("memory", "note", "user", None);
        theirs.user_id = admin;
        let wide = ContextMatch { reach: ContextReach::AllUsers, ..ContextMatch::default() };
        let shared = [test_items::rule(admin, "house", wide), theirs];
        let scope = owned_at(me, "codex", "/w");
        let got = resolve_for_spawn(&[], &shared, &["note".to_owned()], &scope);
        assert_eq!(names(&got), ["house"], "a pick never takes another user's memory");
    }

    async fn seed_machine(pool: &PgPool, uid: Uuid) -> Uuid {
        let mid = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(mid)
            .bind(uid)
            .bind(format!("m-{mid}"))
            .bind(format!("mk-{mid}"))
            .execute(pool)
            .await
            .expect("seed machine");
        mid
    }

    async fn seed_session_on(pool: &PgPool, uid: Uuid, machine: Uuid) -> String {
        let sid = format!("ctx-reach-{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO sessions \
                 (id, machine_id, machine_uuid, working_dir, status, user_id, adapter_id) \
             VALUES ($1, $2, $3, '/w', 'active', $4, 'codex')",
        )
        .bind(&sid)
        .bind(machine.to_string())
        .bind(machine)
        .bind(uid)
        .execute(pool)
        .await
        .expect("seed session");
        sid
    }

    async fn drop_reach_seed(pool: &PgPool, users: &[Uuid], keys: &[String]) {
        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(keys)
            .execute(pool)
            .await
            .ok();
        sqlx::query("DELETE FROM sessions WHERE id = ANY($1)").bind(keys).execute(pool).await.ok();
        for table in ["context_items", "machines", "user_acls"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE user_id = ANY($1)"
            )))
            .bind(users)
            .execute(pool)
            .await
            .ok();
        }
        sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind(users).execute(pool).await.ok();
    }

    /// An adopted session resolves against its own row: its user's items, on
    /// its machine, whose owner may be someone else.
    #[tokio::test]
    async fn an_adopted_session_on_another_users_machine_gets_none_of_its_users_default_rules() {
        let Some(pool) = test_pool("context_reach_adopted").await else { return };
        let (a, b) = (seed_user(&pool).await, seed_user(&pool).await);
        let (ma, mb) = (seed_machine(&pool, a).await, seed_machine(&pool, b).await);
        insert(&pool, a, &rule_spec("house", "b", ContextMatch::default()), None, None)
            .await
            .expect("rule");
        let (home, away) =
            (seed_session_on(&pool, a, ma).await, seed_session_on(&pool, a, mb).await);

        assert_eq!(names(&only(for_launch(&pool, &home, true).await, &[a, b])), ["house"]);
        assert!(only(for_launch(&pool, &away, true).await, &[a, b]).is_empty(), "B's machine");
        let adopted = ownership::launch_scope(&pool, &away).await.expect("adopted");
        assert_eq!((adopted.user_id, adopted.coords.machine_owner), (a, Some(b)));

        drop_reach_seed(&pool, &[a, b], &[home, away]).await;
    }

    /// A scope recorded before reach existed carries no machine owner; the
    /// launch reads it off the machine.
    #[tokio::test]
    async fn a_scope_recorded_before_reach_learns_its_machines_owner_at_launch() {
        let Some(pool) = test_pool("context_reach_legacy_scope").await else { return };
        let (a, b) = (seed_user(&pool).await, seed_user(&pool).await);
        let (ma, mb) = (seed_machine(&pool, a).await, seed_machine(&pool, b).await);
        insert(&pool, a, &rule_spec("house", "b", ContextMatch::default()), None, None)
            .await
            .expect("rule");
        let at_machine = |m: Uuid| StoredScope {
            user_id: a,
            coords: SpawnScope { machine_id: Some(m.to_string()), ..SpawnScope::default() },
            dispatched: false,
        };
        let (mine, theirs) = (
            format!("ctx-legacy-a-{}", Uuid::new_v4()),
            format!("ctx-legacy-b-{}", Uuid::new_v4()),
        );
        remember_intent(&pool, &mine, &[], &at_machine(ma)).await;
        remember_intent(&pool, &theirs, &[], &at_machine(mb)).await;

        assert_eq!(names(&only(for_launch(&pool, &mine, true).await, &[a, b])), ["house"]);
        assert!(only(for_launch(&pool, &theirs, true).await, &[a, b]).is_empty());

        drop_reach_seed(&pool, &[a, b], &[mine, theirs]).await;
    }

    #[tokio::test]
    async fn a_dispatched_worker_gets_only_its_owners_opted_in_rules() {
        let Some(pool) = test_pool("context_reach_dispatch").await else { return };
        let (a, b) = (seed_user(&pool).await, seed_user(&pool).await);
        sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'admin')")
            .bind(b)
            .execute(&pool)
            .await
            .expect("b is an admin");
        let opted = ContextMatch { dispatch: true, ..ContextMatch::default() };
        for (name, m) in [
            ("plain", ContextMatch::default()),
            ("opted", opted.clone()),
            ("kube", ContextMatch { dispatchers: vec!["kube".into()], ..opted.clone() }),
            ("docker", ContextMatch { dispatchers: vec!["docker".into()], ..opted.clone() }),
            ("rev", ContextMatch { profiles: vec!["rev".into()], ..opted.clone() }),
        ] {
            insert(&pool, a, &rule_spec(name, "b", m), None, None).await.expect("rule");
        }
        let wide = ContextMatch { reach: ContextReach::AllUsers, ..opted.clone() };
        insert(&pool, b, &rule_spec("admins", "b", wide), None, None).await.expect("rule");

        let worker = format!("ctx-dispatch-{}", Uuid::new_v4());
        let scope =
            StoredScope { user_id: a, coords: dispatch(a, "kube", Some("rev")), dispatched: true };
        remember_intent(&pool, &worker, &[], &scope).await;
        assert_eq!(
            names(&only(for_launch(&pool, &worker, true).await, &[a, b])),
            ["kube", "opted", "rev"]
        );

        let legacy = format!("ctx-dispatch-legacy-{}", Uuid::new_v4());
        let old = StoredScope {
            user_id: a,
            coords: SpawnScope { adapter: Some("claude-code".into()), ..SpawnScope::default() },
            dispatched: true,
        };
        remember_intent(&pool, &legacy, &[], &old).await;
        assert_eq!(
            names(&only(for_launch(&pool, &legacy, true).await, &[a, b])),
            ["opted"],
            "unnarrowed only"
        );

        drop_reach_seed(&pool, &[a, b], &[worker, legacy]).await;
    }

    #[tokio::test]
    async fn an_admins_all_users_rule_reaches_every_users_machine_while_they_are_admin() {
        let Some(pool) = test_pool("context_reach_all_users").await else { return };
        let (admin, b) = (seed_user(&pool).await, seed_user(&pool).await);
        sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'admin')")
            .bind(admin)
            .execute(&pool)
            .await
            .expect("an admin");
        let mb = seed_machine(&pool, b).await;
        let wide = ContextMatch { reach: ContextReach::AllUsers, ..ContextMatch::default() };
        insert(&pool, admin, &rule_spec("everyone", "b", wide), None, None).await.expect("rule");
        insert(&pool, admin, &rule_spec("mine", "b", ContextMatch::default()), None, None)
            .await
            .expect("rule");
        let sid = seed_session_on(&pool, b, mb).await;

        assert_eq!(names(&only(for_launch(&pool, &sid, true).await, &[admin, b])), ["everyone"]);
        sqlx::query("DELETE FROM user_acls WHERE user_id = $1 AND scope = 'admin'")
            .bind(admin)
            .execute(&pool)
            .await
            .expect("demote");
        assert!(
            only(for_launch(&pool, &sid, true).await, &[admin, b]).is_empty(),
            "no longer an admin's decision"
        );

        drop_reach_seed(&pool, &[admin, b], &[sid]).await;
    }

    fn caller(user_id: Uuid, admin: bool) -> AuthContext {
        use crate::auth::Scope;
        let mut scopes = vec![Scope::Read, Scope::Dispatch];
        if admin {
            scopes.push(Scope::Admin);
        }
        AuthContext {
            user_id,
            key_id: Uuid::nil(),
            machine_id: None,
            scopes: scopes.into_iter().collect(),
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn the_preview_resolves_as_the_launch_it_previews() {
        let Some(pool) = test_pool("context_reach_preview").await else { return };
        let (a, b) = (seed_user(&pool).await, seed_user(&pool).await);
        let mb = seed_machine(&pool, b).await;
        let on =
            |m: Uuid| ResolveQuery { machine_id: Some(m.to_string()), ..ResolveQuery::default() };

        let admin_on_b = preview_scope(&pool, &caller(a, true), on(mb)).await.expect("preview");
        assert_eq!((admin_on_b.user_id, admin_on_b.coords.machine_owner), (b, Some(b)));
        let grantee_on_b = preview_scope(&pool, &caller(a, false), on(mb)).await.expect("preview");
        assert_eq!((grantee_on_b.user_id, grantee_on_b.coords.machine_owner), (a, Some(b)));

        let nowhere = preview_scope(&pool, &caller(a, false), ResolveQuery::default()).await;
        assert_eq!(nowhere.expect("preview").coords.machine_owner, Some(a), "a machine of mine");

        let q = ResolveQuery {
            dispatch: true,
            dispatcher: Some(" kube ".into()),
            machine_id: Some(mb.to_string()),
            ..ResolveQuery::default()
        };
        let worker = preview_scope(&pool, &caller(a, true), q).await.expect("preview");
        assert!(worker.dispatched && worker.coords.machine_id.is_none());
        let d = worker.coords.dispatch.expect("dispatch coords");
        assert_eq!((d.owner, d.dispatcher.as_deref()), (a, Some("kube")));

        let ghost = preview_scope(&pool, &caller(a, true), on(Uuid::new_v4())).await;
        assert!(ghost.is_err(), "an unknown machine");

        drop_reach_seed(&pool, &[a, b], &[]).await;
    }

    /// The create and update routes' write path, with no title.
    #[tokio::test]
    async fn an_item_saves_without_a_title_and_launches_under_its_slug() {
        let Some(pool) = test_pool("context_untitled").await else { return };
        let uid = seed_user(&pool).await;
        let me = caller(uid, false);
        let blank = |kind: &str, name: &str| ContextItemSpec {
            kind: kind.into(),
            name: name.into(),
            title: String::new(),
            body: format!("{name} body"),
            enabled: true,
            ..ContextItemSpec::default()
        };
        let create = |spec: ContextItemSpec| {
            let (pool, me) = (pool.clone(), me.clone());
            async move {
                let spec =
                    reach::resolve_owned_spec(&pool, &me, uid, clean_spec(spec)?, &[]).await?;
                insert(&pool, me.user_id, &spec, None, None).await.map_err(db_err)
            }
        };
        let rule_item = create(blank("rule", "house-style")).await.expect("create untitled rule");
        let note = create(blank("memory", "ops-notes")).await.expect("create untitled memory");
        assert_eq!((rule_item.title.as_str(), note.title.as_str()), ("", ""), "stored blank");

        let mut edit = spec_of(&rule_item);
        edit.body = "edited".into();
        let edit = clean_spec(edit).expect("an update with no title is valid");
        let edited = update(&pool, uid, rule_item.id, &edit, None).await.expect("update");
        assert_eq!(edited.expect("found").title, "");

        let key = format!("ctx-key-{}", Uuid::new_v4());
        let stored =
            StoredScope { user_id: uid, coords: owned_at(uid, "codex", "/w"), dispatched: false };
        remember_intent(&pool, &key, std::slice::from_ref(&note), &stored).await;
        let launched = only(for_launch(&pool, &key, true).await, &[uid]);
        let headings: Vec<(&str, &str)> =
            launched.iter().map(|i| (i.name.as_str(), i.title.as_str())).collect();
        assert_eq!(headings, [("house-style", "house-style"), ("ops-notes", "ops-notes")]);
        assert!(render_memories(&launched[1..]).contains("## ops-notes\n"));

        drop_reach_seed(&pool, &[uid], &[key]).await;
    }

    async fn seed_label(pool: &PgPool, owner: Uuid, name: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO labels (name, color, user_id) VALUES ($1, '#abcdef', $2) RETURNING id",
        )
        .bind(name)
        .bind(owner)
        .fetch_one(pool)
        .await
        .expect("seed label")
    }

    /// The spawn dialog's "N rules apply" lists exactly what the launch delivers.
    ///
    /// An admin previews a launch on another user's machine, as the spawn
    /// route records it.
    #[tokio::test]
    async fn the_preview_lists_exactly_the_rules_the_launch_delivers() {
        let Some(pool) = test_pool("context_preview_parity").await else { return };
        let (a, b) = (seed_user(&pool).await, seed_user(&pool).await);
        let (mb, elsewhere) = (seed_machine(&pool, b).await, seed_machine(&pool, b).await);
        let group: Uuid = sqlx::query_scalar(
            "INSERT INTO machine_groups (user_id, name, machine_ids) VALUES ($1, 'fleet', $2) \
             RETURNING id",
        )
        .bind(b)
        .bind(vec![mb])
        .fetch_one(&pool)
        .await
        .expect("seed group");
        let label = format!("lbl-{}", Uuid::new_v4());
        let (la, lb) = (seed_label(&pool, a, &label).await, seed_label(&pool, b, &label).await);

        let rules = [
            ("all-machines", ContextMatch::default()),
            (
                "on-group",
                ContextMatch { groups: vec![group.to_string()], ..ContextMatch::default() },
            ),
            (
                "on-machine",
                ContextMatch { machines: vec![mb.to_string()], ..ContextMatch::default() },
            ),
            (
                "other-machine",
                ContextMatch { machines: vec![elsewhere.to_string()], ..ContextMatch::default() },
            ),
            ("in-dir", ContextMatch { paths: vec!["/w/repo".into()], ..ContextMatch::default() }),
            (
                "other-dir",
                ContextMatch { paths: vec!["/w/else".into()], ..ContextMatch::default() },
            ),
            ("labelled", ContextMatch { labels: vec![lb.to_string()], ..ContextMatch::default() }),
            (
                "claude-only",
                ContextMatch { adapters: vec!["claude-code".into()], ..ContextMatch::default() },
            ),
            (
                "codex-only",
                ContextMatch { adapters: vec!["codex".into()], ..ContextMatch::default() },
            ),
        ];
        for (name, filter) in rules {
            insert(&pool, b, &rule_spec(name, "body", filter), None, None).await.expect("rule");
        }

        let admin = caller(a, true);
        let q = ResolveQuery {
            machine_id: Some(mb.to_string().to_uppercase()),
            working_dir: Some("/w/repo/sub".into()),
            labels: Some(la.to_string()),
            ..ResolveQuery::default()
        };
        let preview = launch_rules(&pool, &preview_scope(&pool, &admin, q).await.expect("preview"))
            .await
            .expect("preview rules");

        let launch = StoredScope {
            user_id: admin.owner_filter().unwrap_or(b),
            coords: SpawnScope {
                machine_id: Some(mb.to_string()),
                working_dir: Some("/w/repo/sub".into()),
                label_ids: crate::spawn_labels::for_spawn(&pool, &[la.to_string()], None, b).await,
                adapter: Some(cctui_proto::harness::HARNESS_CLAUDE_CODE.into()),
                machine_owner: Some(b),
                dispatch: None,
            },
            dispatched: false,
        };
        let key = format!("ctx-key-{}", Uuid::new_v4());
        remember_intent(&pool, &key, &[], &launch).await;
        let launched = for_launch(&pool, &key, true).await;

        let want = ["all-machines", "claude-only", "in-dir", "labelled", "on-group", "on-machine"];
        assert_eq!(names(&only(launched, &[b])), want, "what the launch delivers");
        assert_eq!(names(&only(preview.kept, &[b])), want, "the preview lists the same rules");

        sqlx::query("DELETE FROM machine_groups WHERE user_id = $1")
            .bind(b)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM labels WHERE user_id = ANY($1)")
            .bind(vec![a, b])
            .execute(&pool)
            .await
            .ok();
        drop_reach_seed(&pool, &[a, b], &[key]).await;
    }
}
