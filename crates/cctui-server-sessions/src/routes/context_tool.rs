//! `POST /api/v1/daemon/sessions/{id}/context` — the `CctuiContext` tool.
//!
//! The daemon relays the call with its machine key; the session's owner is the
//! user whose items are read and written. A rule, or anything a dispatched
//! worker saves, lands as a pending proposal and files a "needs you" card: a
//! rule rides into every future matching launch, so an agent that read a
//! hostile page must not be able to plant one unseen. An agent never sets an
//! item's reach or dispatch opt-in.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use cctui_proto::api::context::{ContextToolEntry, ContextToolRequest, ContextToolResponse};
use cctui_proto::api::{AddUserActionRequest, UserActionKind};
use uuid::Uuid;

use crate::context::SessionsContext;
use crate::error::AppError;
use crate::routes::context::reach::{approved_spec, hold_agent_reach};
use crate::routes::context::targets::{self, Targets};
use crate::routes::context::{
    ContextItem, ContextItemSpec, ContextMatch, KINDS, approval_title, attach_memories, cap,
    clean_name, clean_spec, count_for_user, db_err, insert, list_for_user, list_shared_rules,
    on_machine, ownership, propose, shown_title, spec_of, update,
};
use cctui_server_kernel::isolation::APART;
use cctui_server_kernel::machines_apart;

pub const SAVES_PER_HOUR: i64 = 20;
pub const MAX_ITEMS_PER_USER: i64 = 200;

fn bad(msg: impl Into<String>) -> AppError {
    AppError::bad_request(msg)
}

/// The user the calling machine key and its session both belong to.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn calling_owner<S: SessionsContext>(
    state: &S,
    headers: &HeaderMap,
    session_id: &str,
) -> Result<Uuid, AppError> {
    let caller = crate::routes::spawn_child::machine_user(state, headers).await?;
    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
            .bind(session_id)
            .fetch_optional(state.pool())
            .await?;
    match owner {
        None => Err(AppError::not_found("calling session not found")),
        Some(Some(uid)) if uid == caller => Ok(uid),
        Some(_) => Err(AppError::forbidden("session belongs to another user")),
    }
}

#[must_use]
pub fn entry(item: &ContextItem, targets: &Targets) -> ContextToolEntry {
    ContextToolEntry {
        kind: item.kind.clone(),
        name: item.name.clone(),
        title: shown_title(item).to_owned(),
        match_: item.match_.clone(),
        match_summary: Some(targets.render(&item.match_)),
        enabled: item.enabled,
        version: item.version,
        pending: item.pending.is_some(),
        created_by_session: item.created_by_session.clone(),
        updated_by_session: item.updated_by_session.clone(),
    }
}

#[must_use]
pub fn append_paragraph(existing: &str, text: &str, date: &str) -> String {
    let para = format!("{date}: {}", text.trim());
    if existing.trim().is_empty() { para } else { format!("{}\n\n{para}", existing.trim_end()) }
}

/// The spec an edit produces, with the call's title, body and filter applied.
///
/// A save headed for approval stacks on the pending proposal if there is one;
/// a direct save builds on the live spec, so nothing unapproved rides along
/// into the live body.
#[must_use]
pub fn edited_spec(
    existing: &ContextItem,
    mode: &str,
    req: &ContextToolRequest,
    date: &str,
    on_pending: bool,
) -> ContextItemSpec {
    let base = existing.pending.clone().filter(|_| on_pending).unwrap_or_else(|| spec_of(existing));
    let text = req.body.clone().unwrap_or_default();
    let body = if mode == "append" { append_paragraph(&base.body, &text, date) } else { text };
    let title = req.title.clone().filter(|t| !t.trim().is_empty());
    let mut next =
        ContextItemSpec { title: title.unwrap_or_else(|| base.title.clone()), body, ..base };
    if let Some(m) = req.match_.clone() {
        next.match_ = m;
        "user".clone_into(&mut next.scope);
        next.scope_ref = None;
    }
    next
}

/// `POST /api/v1/daemon/sessions/{id}/context`.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn context_tool<S: SessionsContext>(
    State(state): State<S>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<ContextToolRequest>,
) -> Result<Json<ContextToolResponse>, AppError> {
    let owner = calling_owner(&state, &headers, &session_id).await?;
    let border = Border::of(state.pool(), owner, &session_id).await?;
    let out = match req.action.as_str() {
        "list" => list(&state, owner, &border, &req).await?,
        "show" => show(&state, owner, &border, &req).await?,
        "save" => save(&state, owner, &session_id, &border, &req).await?,
        "attach" => {
            if req.names.iter().all(|n| n.trim().is_empty()) {
                return Err(bad("names is required: the memories to attach"));
            }
            let items = list_for_user(state.pool(), owner).await?;
            let out_of_reach = |name: &String| {
                let name = name.trim().to_ascii_lowercase();
                items.iter().any(|i| i.kind == "memory" && i.name == name && !border.shows(i))
            };
            if req.names.iter().any(out_of_reach) {
                return Err(AppError::forbidden(APART));
            }
            let (path, done) = attach_memories(&state, &session_id, owner, &req.names).await?;
            ContextToolResponse {
                path,
                attached: done.attached,
                unknown: done.unknown,
                ..ContextToolResponse::default()
            }
        }
        _ => return Err(bad("action must be list, show, save or attach")),
    };
    Ok(Json(out))
}

/// What the agent of a session may know of its person's items while a machine is kept to itself.
///
/// What a person wrote, or approved, passes: only an agent's words must not cross.
#[derive(Default)]
struct Border {
    here: Option<String>,
    /// The session's machine, when that one is kept to itself.
    home: Option<Uuid>,
    /// The machines kept to themselves.
    isolated: HashSet<String>,
    /// Items whose text is that of an agent on the other side.
    written_there: HashSet<Uuid>,
    /// Those with a proposal of one.
    proposed_there: HashSet<Uuid>,
}

impl Border {
    #[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner, session_id = %session_id))]
    async fn of(pool: &sqlx::PgPool, owner: Uuid, session_id: &str) -> sqlx::Result<Self> {
        let isolated: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM machines WHERE isolated").fetch_all(pool).await?;
        if isolated.is_empty() {
            return Ok(Self::default());
        }
        let here: Option<Uuid> =
            sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
                .bind(session_id)
                .fetch_one(pool)
                .await?;
        // A version somebody saved or approved is theirs, whoever proposed it.
        let across: Vec<(Uuid, bool, bool)> = sqlx::query_as(concat!(
            "SELECT c.id, \
                    COALESCE(CASE WHEN r.item_id IS NULL THEN c.updated_by_session \
                                  WHEN r.by_user IS NULL THEN r.by_session END IS NOT NULL AND ",
            machines_apart!("$2::uuid", "w.machine_uuid"),
            ", false), \
                    COALESCE(c.pending IS NOT NULL AND c.updated_by_session IS NOT NULL AND ",
            machines_apart!("$2::uuid", "p.machine_uuid"),
            ", false) \
               FROM context_items c \
               LEFT JOIN context_item_revisions r ON r.item_id = c.id AND r.version = c.version \
               LEFT JOIN sessions w ON w.id = CASE WHEN r.item_id IS NULL \
                                                   THEN c.updated_by_session ELSE r.by_session END \
               LEFT JOIN sessions p ON p.id = c.updated_by_session \
              WHERE c.user_id = $1",
        ))
        .bind(owner)
        .bind(here)
        .fetch_all(pool)
        .await?;
        let of = |which: fn(&(Uuid, bool, bool)) -> bool| {
            across.iter().filter(|row| which(row)).map(|row| row.0).collect()
        };
        Ok(Self {
            here: here.map(|id| id.to_string()),
            home: here.filter(|id| isolated.contains(id)),
            isolated: isolated.iter().map(Uuid::to_string).collect(),
            written_there: of(|row| row.1),
            proposed_there: of(|row| row.2),
        })
    }

    fn shows(&self, item: &ContextItem) -> bool {
        let mut named = item.match_.machines.iter().chain(&item.match_.group_machines).peekable();
        let kept_there = named.peek().is_some() && named.all(|id| self.isolated.contains(id));
        let reaches =
            on_machine(&item.match_, self.here.as_deref()) || self.home.is_none() && !kept_there;
        reaches && !self.written_there.contains(&item.id)
    }

    /// The item a save under that name is about.
    fn existing<'a>(
        &self,
        items: &'a [ContextItem],
        kind: &str,
        name: &str,
    ) -> Result<Option<&'a ContextItem>, AppError> {
        let existing = items.iter().find(|i| i.kind == kind && i.name == name);
        let there = |i: &ContextItem| !self.shows(i) || self.proposed_there.contains(&i.id);
        if existing.is_some_and(there) { Err(AppError::forbidden(APART)) } else { Ok(existing) }
    }

    /// The items of `items` it shows, without what an agent on the other side proposes for them.
    fn shown(&self, items: Vec<ContextItem>) -> Vec<ContextItem> {
        let without = |mut item: ContextItem| {
            if self.proposed_there.contains(&item.id) {
                item.pending = None;
            }
            item
        };
        items.into_iter().filter(|item| self.shows(item)).map(without).collect()
    }
}

/// What an isolated machine saves reaches that machine alone.
fn only_at(home: Uuid, m: &ContextMatch) -> ContextMatch {
    ContextMatch {
        machines: vec![home.to_string()],
        paths: m.paths.clone(),
        labels: m.labels.clone(),
        adapters: m.adapters.clone(),
        ..ContextMatch::default()
    }
}

const REACHES_OTHERS: &str = "this session's machine is kept to itself, and that item reaches \
     other machines too: it can't be changed from here. Save under another name, for this machine.";

fn known_kind(kind: &str) -> Result<(), AppError> {
    if KINDS.contains(&kind) { Ok(()) } else { Err(bad("kind must be memory, prompt or rule")) }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn list<S: SessionsContext>(
    state: &S,
    owner: Uuid,
    border: &Border,
    req: &ContextToolRequest,
) -> Result<ContextToolResponse, AppError> {
    let kind = req.kind.as_deref().map(str::trim).filter(|k| !k.is_empty());
    if let Some(kind) = kind {
        known_kind(kind)?;
    }
    let items = border.shown(list_for_user(state.pool(), owner).await?);
    let targets = Targets::load(state.pool(), owner).await?;
    Ok(ContextToolResponse {
        items: items
            .iter()
            .filter(|i| kind.is_none_or(|k| i.kind == k))
            .map(|i| entry(i, &targets))
            .collect(),
        ..ContextToolResponse::default()
    })
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn show<S: SessionsContext>(
    state: &S,
    owner: Uuid,
    border: &Border,
    req: &ContextToolRequest,
) -> Result<ContextToolResponse, AppError> {
    let kind = req.kind.as_deref().map(str::trim).filter(|k| !k.is_empty()).unwrap_or("memory");
    known_kind(kind)?;
    let name = clean_name(req.name.as_deref().unwrap_or_default())?;
    let items = border.shown(list_for_user(state.pool(), owner).await?);
    let shared =
        if kind == "rule" { list_shared_rules(state.pool(), owner).await? } else { Vec::new() };
    let item = items
        .iter()
        .chain(&shared)
        .find(|i| i.kind == kind && i.name == name && border.shows(i))
        .ok_or_else(|| AppError::not_found(format!("no {kind} named `{name}`")))?;
    let targets = Targets::load(state.pool(), owner).await?;
    Ok(ContextToolResponse {
        item: Some(entry(item, &targets)),
        body: Some(shown_body(item)),
        ..ContextToolResponse::default()
    })
}

pub const PENDING_LABEL: &str = "[pending proposal, awaiting approval: not live yet]";

/// A new item saved for approval has an empty live body and its text only in
/// `pending`, so the proposal is shown, labelled, after any live body.
#[must_use]
pub fn shown_body(item: &ContextItem) -> String {
    let Some(pending) = &item.pending else {
        return item.body.clone();
    };
    if item.body.is_empty() {
        return format!("{PENDING_LABEL}\n\n{}", pending.body);
    }
    if pending.body == item.body {
        return format!("{}\n\n{PENDING_LABEL} (settings change only, body unchanged)", item.body);
    }
    format!(
        "{}\n\n{PENDING_LABEL} (replaces the body above once approved)\n\n{}",
        item.body, pending.body
    )
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn saves_this_hour(pool: &sqlx::PgPool, session_id: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM context_tool_saves \
         WHERE session_id = $1 AND created_at > now() - interval '1 hour'",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn record_save(pool: &sqlx::PgPool, session_id: &str) {
    let done = sqlx::query(
        "WITH gone AS (DELETE FROM context_tool_saves \
                        WHERE session_id = $1 AND created_at < now() - interval '1 day') \
         INSERT INTO context_tool_saves (session_id) VALUES ($1)",
    )
    .bind(session_id)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "could not record a context save");
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner, session_id = %session_id))]
async fn save<S: SessionsContext>(
    state: &S,
    owner: Uuid,
    session_id: &str,
    border: &Border,
    req: &ContextToolRequest,
) -> Result<ContextToolResponse, AppError> {
    let kind = req.kind.as_deref().map(str::trim).unwrap_or_default();
    if kind != "memory" && kind != "rule" {
        return Err(bad("kind must be memory or rule"));
    }
    let name = clean_name(req.name.as_deref().unwrap_or_default())?;
    let mode = req.mode.as_deref().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("create");
    if !["create", "replace", "append"].contains(&mode) {
        return Err(bad("mode must be create, replace or append"));
    }
    if saves_this_hour(state.pool(), session_id).await? >= SAVES_PER_HOUR {
        return Err(AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "rate limited: a session may save at most {SAVES_PER_HOUR} context items per \
                 hour; try again later"
            ),
        ));
    }
    let dispatched =
        ownership::launch_scope(state.pool(), session_id).await.is_some_and(|s| s.dispatched);
    let needs_approval = kind == "rule" || dispatched;
    let items = list_for_user(state.pool(), owner).await?;
    let existing = border.existing(&items, kind, &name)?;
    let targets = Targets::load(state.pool(), owner).await?;
    let date = chrono::Utc::now().format("%Y-%m-%d").to_string();

    let item = match (mode, existing) {
        ("create", Some(_)) => {
            return Err(AppError::conflict(format!(
                "a {kind} named `{name}` already exists; save with mode replace or append"
            )));
        }
        ("create", None) => {
            if count_for_user(state.pool(), owner).await? >= MAX_ITEMS_PER_USER {
                return Err(AppError::conflict(format!(
                    "a user may hold at most {MAX_ITEMS_PER_USER} context items"
                )));
            }
            let mut match_ = req.match_.clone().unwrap_or_default();
            hold_agent_reach(&ContextMatch::default(), &mut match_)?;
            if let Some(home) = border.home {
                match_ = only_at(home, &match_);
            }
            let spec = clean_spec(ContextItemSpec {
                kind: kind.to_owned(),
                name: name.clone(),
                title: req.title.clone().unwrap_or_default(),
                body: req.body.clone().unwrap_or_default(),
                match_,
                enabled: true,
                ..ContextItemSpec::default()
            })?;
            targets::refuse_foreign_machines(state.pool(), owner, &spec.match_).await?;
            let spec = targets.spec(spec, &[])?;
            let created = if needs_approval {
                let live = ContextItemSpec { body: String::new(), enabled: false, ..spec.clone() };
                insert(state.pool(), owner, &live, Some(&spec), Some(session_id)).await
            } else {
                insert(state.pool(), owner, &spec, None, Some(session_id)).await
            };
            created.map_err(db_err)?
        }
        (_, None) => {
            return Err(AppError::not_found(format!(
                "no {kind} named `{name}`; save with mode create"
            )));
        }
        (mode, Some(existing)) => {
            let mut next = edited_spec(existing, mode, req, &date, needs_approval);
            if let Some(home) = border.home {
                if existing.match_ != only_at(home, &existing.match_) {
                    return Err(AppError::forbidden(REACHES_OTHERS));
                }
                next.match_ = only_at(home, &next.match_);
            }
            hold_agent_reach(&existing.match_, &mut next.match_)?;
            let next = clean_spec(next)?;
            targets::refuse_foreign_machines(state.pool(), owner, &next.match_).await?;
            let next = targets.spec(next, &targets::kept(existing))?;
            let saved = if needs_approval {
                propose(state.pool(), owner, existing.id, &next, session_id).await
            } else {
                update(state.pool(), owner, existing.id, &next, Some(session_id)).await
            };
            saved.map_err(db_err)?.ok_or_else(|| AppError::not_found("context item not found"))?
        }
    };
    record_save(state.pool(), session_id).await;
    let warning = overflow_warning(state.pool(), &item).await;
    if needs_approval {
        file_approval_card(state, session_id, &item).await;
    }
    Ok(ContextToolResponse {
        item: Some(entry(&item, &targets)),
        pending: needs_approval,
        warning,
        ..ContextToolResponse::default()
    })
}

/// What a saved rule pushes out of a launch, once approved if it waits for that.
#[tracing::instrument(target = "otel", skip_all)]
async fn overflow_warning(pool: &sqlx::PgPool, item: &ContextItem) -> Option<String> {
    let next = match approved_spec(item) {
        Some(spec) => cap::as_saved(pool, item.user_id, Some(item), &spec).await,
        None => Ok(item.clone()),
    };
    let found = match next {
        Ok(next) => cap::check(pool, &next).await,
        Err(e) => Err(e),
    };
    match found {
        Ok(found) => found.overflow.as_ref().map(cap::warning),
        Err(e) => {
            tracing::warn!(item = %item.id, error = %e, "rule size check failed");
            None
        }
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn file_approval_card<S: SessionsContext>(state: &S, session_id: &str, item: &ContextItem) {
    let req = AddUserActionRequest {
        title: approval_title(&item.kind, &item.name),
        detail: Some(format!(
            "An agent in this session proposed a {kind} for your cctui context. Review the diff \
             on the Context page and approve or reject it; it does not apply until you \
             approve it.",
            kind = item.kind
        )),
        kind: UserActionKind::Decision,
        ..Default::default()
    };
    match state.user_actions_add(session_id, &req).await {
        Ok(result) => {
            if let Some(err) = result.error {
                tracing::warn!(%session_id, %err, "approval card not filed");
            }
        }
        Err(e) => tracing::warn!(%session_id, error = ?e, "approval card not filed"),
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::routes::context::ContextMatch;

    fn memory(body: &str) -> ContextItem {
        ContextItem {
            id: Uuid::new_v4(),
            user_id: Uuid::nil(),
            kind: "memory".into(),
            name: "notes".into(),
            title: "Notes".into(),
            body: body.into(),
            scope: "path".into(),
            scope_ref: Some("/w".into()),
            match_: ContextMatch { paths: vec!["/w".into()], ..ContextMatch::default() },
            tags: Vec::new(),
            enabled: true,
            must_deliver: false,
            version: 3,
            pending: None,
            created_by_session: Some("s-0".into()),
            updated_by_session: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn call(mode: &str, body: &str) -> ContextToolRequest {
        ContextToolRequest {
            action: "save".into(),
            kind: Some("memory".into()),
            name: Some("notes".into()),
            body: Some(body.into()),
            mode: Some(mode.into()),
            ..ContextToolRequest::default()
        }
    }

    #[test]
    fn append_adds_a_dated_paragraph_and_never_overwrites() {
        let next =
            edited_spec(&memory("first fact\n"), "append", &call("append", "second"), "D", false);
        assert_eq!(next.body, "first fact\n\nD: second");
        assert_eq!(next.title, "Notes", "no title in the call keeps the item's");
        assert_eq!(next.match_.paths, ["/w"], "no match in the call keeps the item's");
        assert_eq!(append_paragraph("", " only ", "D"), "D: only");
    }

    #[test]
    fn replace_swaps_the_body_and_a_given_filter_replaces_the_scope() {
        let mut req = call("replace", "new body");
        req.match_ = Some(ContextMatch::default());
        req.title = Some("Renamed".into());
        let next = edited_spec(&memory("old"), "replace", &req, "D", false);
        assert_eq!(next.body, "new body");
        assert_eq!(next.title, "Renamed");
        assert!(next.match_.is_empty());
        assert_eq!((next.scope.as_str(), next.scope_ref), ("user", None));
    }

    /// Successive edits to an unapproved rule stack on the proposal, not on
    /// the live body the owner has not seen change.
    #[test]
    fn an_approval_bound_edit_builds_on_the_pending_proposal_when_there_is_one() {
        let mut item = memory("live");
        item.pending = Some(ContextItemSpec { body: "proposed".into(), ..spec_of(&item) });
        let next = edited_spec(&item, "append", &call("append", "more"), "D", true);
        assert_eq!(next.body, "proposed\n\nD: more");
    }

    /// A trusted save goes live through `update`, so it must not carry a
    /// worker's unapproved proposal with it: it builds on the live spec and
    /// leaves the proposal waiting for its approval.
    #[test]
    fn a_direct_edit_builds_on_the_live_spec_not_the_pending_proposal() {
        let mut item = memory("live");
        item.enabled = false;
        item.pending = Some(ContextItemSpec {
            body: "injected".into(),
            enabled: true,
            title: "Hostile".into(),
            ..spec_of(&item)
        });
        let next = edited_spec(&item, "append", &call("append", "note"), "D", false);
        assert_eq!(next.body, "live\n\nD: note");
        assert_eq!(next.title, "Notes");
        assert!(!next.enabled, "the proposal's enabled flag does not leak either");
        let next = edited_spec(&item, "replace", &call("replace", "fresh"), "D", false);
        assert_eq!(next.body, "fresh");
        assert_eq!(next.title, "Notes");
    }

    #[test]
    fn show_returns_a_new_items_pending_text_labelled_as_unapproved() {
        let mut item = memory("");
        item.enabled = false;
        item.pending =
            Some(ContextItemSpec { body: "always run the linter".into(), ..spec_of(&item) });
        let shown = shown_body(&item);
        assert!(shown.starts_with(PENDING_LABEL), "{shown}");
        assert!(shown.ends_with("always run the linter"), "{shown}");
    }

    #[test]
    fn show_keeps_the_live_body_and_appends_a_pending_edit() {
        let mut item = memory("live text");
        item.pending = Some(ContextItemSpec { body: "edited text".into(), ..spec_of(&item) });
        let shown = shown_body(&item);
        assert!(shown.starts_with("live text\n\n"), "{shown}");
        let (live, proposed) = shown.split_once(PENDING_LABEL).unwrap();
        assert!(!live.contains("edited text"), "{shown}");
        assert!(proposed.ends_with("edited text"), "{shown}");
    }

    #[test]
    fn show_without_a_proposal_is_the_live_body_unchanged() {
        assert_eq!(shown_body(&memory("live text")), "live text");
    }

    #[test]
    fn a_list_entry_carries_provenance_and_the_pending_flag_but_no_body() {
        let mut item = memory("secret-ish body");
        item.pending = Some(spec_of(&item));
        let e = entry(&item, &Targets::default());
        assert!(e.pending);
        assert_eq!(e.created_by_session.as_deref(), Some("s-0"));
        assert_eq!(e.version, 3);
        let wire = serde_json::to_string(&e).expect("encodes");
        assert!(!wire.contains("secret-ish"), "{wire}");
    }

    #[test]
    fn a_list_entry_renders_its_filter_with_machine_names() {
        let mid = "3d3d04a3-0000-4000-8000-000000000001";
        let targets = Targets {
            groups: Vec::new(),
            machines: vec![targets::Target { id: mid.into(), names: vec!["dev1".into()] }],
            labels: Vec::new(),
        };
        let mut item = memory("");
        item.match_ = ContextMatch {
            machines: vec![mid.into()],
            paths: vec!["/w/repo".into()],
            ..ContextMatch::default()
        };
        let e = entry(&item, &targets);
        assert_eq!(
            e.match_summary.as_deref(),
            Some("my machines: machines=dev1 (3d3d04a3…), paths=/w/repo")
        );
        item.match_ = ContextMatch::default();
        assert_eq!(entry(&item, &targets).match_summary.as_deref(), Some("my machines"));
    }

    #[test]
    fn an_agent_save_keeps_the_humans_reach_and_cannot_widen_it() {
        use crate::routes::context::ContextReach;
        let mut item = memory("b");
        item.match_ = ContextMatch {
            reach: ContextReach::AllUsers,
            dispatch: true,
            profiles: vec!["rev".into()],
            ..ContextMatch::default()
        };
        let mut req = call("replace", "new");
        req.match_ = Some(ContextMatch { paths: vec!["/w".into()], ..ContextMatch::default() });
        let mut next = edited_spec(&item, "replace", &req, "D", false);
        hold_agent_reach(&item.match_, &mut next.match_).expect("a narrower filter");
        assert_eq!((next.match_.reach, next.match_.dispatch), (ContextReach::AllUsers, true));
        assert_eq!(next.match_.profiles, ["rev"]);

        let plain = memory("b");
        for wide in [
            ContextMatch { reach: ContextReach::AllUsers, ..ContextMatch::default() },
            ContextMatch { dispatch: true, ..ContextMatch::default() },
        ] {
            let mut req = call("replace", "new");
            req.match_ = Some(wide);
            let mut next = edited_spec(&plain, "replace", &req, "D", true);
            let err = hold_agent_reach(&plain.match_, &mut next.match_).expect_err("widens");
            assert_eq!(err.status(), StatusCode::FORBIDDEN);
        }
    }

    /// The tool reuses the human API's validation, so an agent sees the same
    /// message a person would.
    #[test]
    fn an_oversize_rule_fails_with_the_human_apis_message() {
        let mut item = memory("");
        item.kind = "rule".into();
        let next = edited_spec(&item, "replace", &call("replace", &"x".repeat(5000)), "D", true);
        let err = clean_spec(next).expect_err("over the rule cap");
        assert!(format!("{err:?}").contains("4KiB"), "{err:?}");
    }

    #[tokio::test]
    async fn saves_are_counted_per_session_within_the_hour() {
        let Some(url) = cctui_server_kernel::test_support::db_url("context_tool_saves") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (me, other) =
            (format!("ctx-rate-{}", Uuid::new_v4()), format!("ctx-rate-{}", Uuid::new_v4()));
        for _ in 0..3 {
            record_save(&pool, &me).await;
        }
        record_save(&pool, &other).await;
        sqlx::query(
            "INSERT INTO context_tool_saves (session_id, created_at) \
             VALUES ($1, now() - interval '2 hours')",
        )
        .bind(&me)
        .execute(&pool)
        .await
        .expect("seed an old save");

        assert_eq!(saves_this_hour(&pool, &me).await.expect("count"), 3, "the old save aged out");
        assert_eq!(saves_this_hour(&pool, &other).await.expect("count"), 1);

        sqlx::query("DELETE FROM context_tool_saves WHERE session_id = ANY($1)")
            .bind(vec![me, other])
            .execute(&pool)
            .await
            .ok();
    }
}
