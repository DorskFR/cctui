//! The session "needs you" list: what an agent is waiting on from the human.
//!
//! Two faces on one table. The daemon posts here for `CctuiUserActionAdd` /
//! `CctuiUserActionTick`; the browser reads the list and ticks items itself. The
//! server is authoritative for both, so the agent's next call shows it the ticks
//! the user made in the UI — nothing is inferred from observed tool calls the way
//! `sessions.todos` is.
//!
//! Every mutation broadcasts the whole list on the session WS, so a second tab
//! updates live without refetching. Each item also files a notification; a tick
//! closes it in the same transaction.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use cctui_proto::api::{
    AddUserActionRequest, TickUserActionRequest, USER_ACTION_LIMIT,
    USER_ACTION_OPTION_DESCRIPTION_MAX, USER_ACTION_OPTION_LABEL_MAX, USER_ACTION_OPTIONS,
    USER_ACTION_TITLE_MAX, UserAction, UserActionKind, UserActionList, UserActionOption,
    UserActionResolver, UserActionResult, UserActionStatus,
};
use uuid::Uuid;

use crate::context::NotifyContext;
use crate::notify::producers::{self, AddedAction};
use crate::notify::{self, Routing};
use cctui_server_kernel::auth::{AuthContext, KeyKind, human_reader};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::error::AppError;

type Row = (
    Uuid,
    String,
    Option<String>,
    String,
    bool,
    String,
    Option<String>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
    Option<sqlx::types::Json<Vec<UserActionOption>>>,
    bool,
    Option<chrono::DateTime<chrono::Utc>>,
);

/// Of the resolved items, how many of the newest a list still carries.
const RESOLVED_SHOWN: i64 = 50;

/// Open items first (blocking ahead of the rest), then resolved ones oldest
/// first, so the list a model reads back needs no re-sorting.
const LIST_SQL: &str = "SELECT id, title, detail, kind, blocking, status, note, created_at, \
                        resolved_at, resolved_by, options, multi, \
                        (SELECT e.not_before FROM inbox_events e \
                          WHERE e.id = answer_event AND e.status = 'pending') \
                        FROM session_user_actions \
                        WHERE session_id = $1 AND (status = 'open' OR id IN ( \
                          SELECT id FROM session_user_actions \
                          WHERE session_id = $1 AND status <> 'open' \
                          ORDER BY resolved_at DESC NULLS LAST, id LIMIT $2)) \
                        ORDER BY (status <> 'open'), (blocking AND status = 'open') DESC, \
                        created_at";

fn to_action(row: Row) -> UserAction {
    let (
        id,
        title,
        detail,
        kind,
        blocking,
        status,
        note,
        created_at,
        resolved_at,
        resolved_by,
        options,
        multi,
        undo_until,
    ) = row;
    UserAction {
        id,
        title,
        detail,
        kind: UserActionKind::parse(&kind),
        blocking,
        status: UserActionStatus::parse(&status),
        note,
        created_at,
        resolved_at,
        resolved_by: resolved_by.as_deref().and_then(UserActionResolver::parse),
        options: options.map(|o| o.0).unwrap_or_default(),
        multi,
        undo_until,
    }
}

/// Trim a model-supplied title to the stored shape. `None` when it is empty:
/// an untitled item is unreadable in the card and worthless to the user.
#[must_use]
pub fn clean_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(USER_ACTION_TITLE_MAX).collect())
}

fn clean_optional(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The options as they are stored, or why the agent has to send others.
fn clean_options(req: &AddUserActionRequest) -> Result<Vec<UserActionOption>, String> {
    if req.options.is_empty() {
        return Ok(Vec::new());
    }
    if !USER_ACTION_OPTIONS.contains(&req.options.len()) {
        return Err(format!(
            "options takes {} to {} choices; put more of them on a page and link it",
            USER_ACTION_OPTIONS.start(),
            USER_ACTION_OPTIONS.end()
        ));
    }
    let mut options: Vec<UserActionOption> = Vec::new();
    for option in &req.options {
        let label = option.label.trim();
        if label.is_empty() || label.chars().count() > USER_ACTION_OPTION_LABEL_MAX {
            return Err(format!(
                "every option needs a label of at most {USER_ACTION_OPTION_LABEL_MAX} characters"
            ));
        }
        if options.iter().any(|o| o.label == label) {
            return Err(format!("two options are called \"{label}\""));
        }
        let description = clean_optional(option.description.as_deref());
        if description
            .as_ref()
            .is_some_and(|d| d.chars().count() > USER_ACTION_OPTION_DESCRIPTION_MAX)
        {
            return Err(format!(
                "the description of \"{label}\" is one line of at most \
                 {USER_ACTION_OPTION_DESCRIPTION_MAX} characters; the rest belongs in detail"
            ));
        }
        options.push(UserActionOption {
            label: label.to_owned(),
            description,
            recommended: option.recommended,
        });
    }
    if !req.multi && options.iter().filter(|o| o.recommended).count() > 1 {
        return Err("recommend one option at most, unless several may be chosen".to_owned());
    }
    Ok(options)
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn list(pool: &sqlx::PgPool, session_id: &str) -> Result<Vec<UserAction>, AppError> {
    let rows: Vec<Row> =
        sqlx::query_as(LIST_SQL).bind(session_id).bind(RESOLVED_SHOWN).fetch_all(pool).await?;
    Ok(rows.into_iter().map(to_action).collect())
}

pub async fn list_of(
    state: &impl KernelContext,
    session_id: &str,
) -> Result<UserActionList, AppError> {
    Ok(UserActionList {
        session_id: session_id.to_owned(),
        items: list(state.pool(), session_id).await?,
    })
}

/// Publish the current list so every open tab on this session updates.
pub fn broadcast(state: &impl KernelContext, list: &UserActionList) {
    state.bus().publish_server(cctui_proto::ws::ServerEvent::UserActions {
        session_id: list.session_id.clone(),
        actions: list.items.clone(),
    });
}

/// A session that can no longer act on its list still shows it; only its own
/// writes stop, the user can settle what is open.
async fn writable(pool: &sqlx::PgPool, session_id: &str) -> Result<bool, AppError> {
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(session_id)
        .fetch_optional(pool)
        .await?;
    Ok(status.is_some_and(|s| s != "archived"))
}

/// Add one item, or return the existing open item with the same title.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn add(
    state: &impl KernelContext,
    session_id: &str,
    req: &AddUserActionRequest,
) -> Result<UserActionResult, AppError> {
    let mut result =
        UserActionResult { error: None, added: None, list: list_of(state, session_id).await? };
    let Some(title) = clean_title(&req.title) else {
        result.error = Some("title is required and was empty".to_owned());
        return Ok(result);
    };
    if !writable(state.pool(), session_id).await? {
        result.error = Some("this session is archived, so its list is read-only".to_owned());
        return Ok(result);
    }
    if let Some(existing) =
        result.list.items.iter().find(|i| i.status.is_open() && i.title == title)
    {
        result.added = Some(existing.id);
        return Ok(result);
    }
    if result.list.items.iter().filter(|i| i.status.is_open()).count() >= USER_ACTION_LIMIT {
        result.error = Some(format!(
            "this session already holds {USER_ACTION_LIMIT} open user actions; tick or drop some before \
             adding more"
        ));
        return Ok(result);
    }
    let options = match clean_options(req) {
        Ok(options) => options,
        Err(why) => {
            result.error = Some(why);
            return Ok(result);
        }
    };
    let detail = clean_optional(req.detail.as_deref());
    let kind = if options.is_empty() { req.kind } else { UserActionKind::Decision };
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO session_user_actions \
           (session_id, title, detail, kind, blocking, options, multi) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(session_id)
    .bind(&title)
    .bind(&detail)
    .bind(kind.as_str())
    .bind(req.blocking)
    .bind((!options.is_empty()).then_some(sqlx::types::Json(&options)))
    .bind(req.multi && !options.is_empty())
    .fetch_one(state.pool())
    .await?;
    result.added = Some(id);
    result.list = list_of(state, session_id).await?;
    broadcast(state, &result.list);
    let added = AddedAction {
        session_id,
        id,
        title: &title,
        detail: detail.as_deref(),
        blocking: req.blocking,
        choice: !options.is_empty(),
    };
    if let Err(e) = producers::user_action_added(state.pool(), routing(state), &added).await {
        tracing::warn!(%session_id, "user action notification failed: {e}");
    }
    Ok(result)
}

fn routing(state: &impl KernelContext) -> Routing {
    Routing::from_config(state.config())
}

pub async fn republish(state: &impl KernelContext, session_id: &str) {
    match list_of(state, session_id).await {
        Ok(list) => broadcast(state, &list),
        Err(e) => tracing::warn!(%session_id, "user action list not republished: {e}"),
    }
}

pub use cctui_server_kernel::notify_types::Ticked;

/// Resolve one open item. A tick on an item someone already resolved changes
/// nothing and broadcasts nothing, so a racing user and agent resolve it once.
///
/// The caller gates on [`writable`] first, so a rejected tick can say *why*
/// instead of pretending the item is gone.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, action_id = %id))]
pub async fn tick(
    state: &impl NotifyContext,
    session_id: &str,
    id: Uuid,
    status: UserActionStatus,
    note: Option<&str>,
    by: UserActionResolver,
) -> Result<Ticked, AppError> {
    let note = clean_optional(note);
    let mut tx = state.pool().begin().await?;
    let done = sqlx::query(
        "UPDATE session_user_actions SET status = $3, note = COALESCE($4::text, note), \
         resolved_at = now(), resolved_by = $5 WHERE id = $1 AND session_id = $2 AND status = \
         'open'",
    )
    .bind(id)
    .bind(session_id)
    .bind(status.as_str())
    .bind(&note)
    .bind(by.as_str())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let closed = if done > 0 {
        producers::user_action_ticked(&mut tx, id, status, note.as_deref(), by).await?
    } else {
        None
    };
    tx.commit().await?;
    if let Some((n, lane)) = closed {
        notify::in_app::changed(state.pool(), &n).await;
        if let Some(lane) = lane {
            state.wake_lane(lane);
        }
    }
    let list = list_of(state, session_id).await?;
    if done > 0 {
        broadcast(state, &list);
        return Ok(Ticked::Applied(list));
    }
    let current = list.items.iter().find(|i| i.id == id).cloned();
    Ok(current.map_or(Ticked::Missing, |item| Ticked::AlreadyResolved(list, item)))
}

#[must_use]
pub fn already_resolved(item: &UserAction) -> String {
    let by = item.resolved_by.map_or_else(String::new, |r| format!(" by the {}", r.as_str()));
    format!("this item was already {}{by}; left unchanged", item.status.as_str())
}

// ---- daemon-facing (machine-key bearer) ----

async fn daemon_session(
    state: &impl NotifyContext,
    headers: &HeaderMap,
    session_id: &str,
) -> Result<(), AppError> {
    let caller = state.machine_user(headers).await?;
    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
            .bind(session_id)
            .fetch_optional(state.pool())
            .await?;
    match owner {
        None => Err(AppError::not_found("calling session not found")),
        Some(uid) if uid == Some(caller) => Ok(()),
        Some(_) => Err(AppError::new(StatusCode::FORBIDDEN, "session belongs to another user")),
    }
}

/// `POST /api/v1/daemon/sessions/{id}/user-actions`.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn daemon_add<S: NotifyContext>(
    State(state): State<S>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<AddUserActionRequest>,
) -> Result<Json<UserActionResult>, AppError> {
    daemon_session(&state, &headers, &session_id).await?;
    Ok(Json(add(&state, &session_id, &req).await?))
}

/// `POST /api/v1/daemon/sessions/{id}/user-actions/tick`.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn daemon_tick<S: NotifyContext>(
    State(state): State<S>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<TickUserActionRequest>,
) -> Result<Json<UserActionResult>, AppError> {
    daemon_session(&state, &headers, &session_id).await?;
    if !writable(state.pool(), &session_id).await? {
        return Ok(Json(UserActionResult {
            error: Some("this session is archived, so its list is read-only".to_owned()),
            added: None,
            list: list_of(&state, &session_id).await?,
        }));
    }
    let ticked = match Uuid::parse_str(req.id.trim()) {
        Ok(id) => {
            tick(
                &state,
                &session_id,
                id,
                req.status,
                req.note.as_deref(),
                UserActionResolver::Agent,
            )
            .await?
        }
        Err(_) => Ticked::Missing,
    };
    Ok(Json(match ticked {
        Ticked::Applied(list) => UserActionResult { error: None, added: None, list },
        Ticked::AlreadyResolved(list, item) => {
            UserActionResult { error: Some(already_resolved(&item)), added: None, list }
        }
        Ticked::Missing => UserActionResult {
            error: Some(format!("no user action {} on this session", req.id)),
            added: None,
            list: list_of(&state, &session_id).await?,
        },
    }))
}

// ---- user-facing: the route's `Resource(Session, ..)` guard is the gate ----

/// `GET /api/v1/sessions/{id}/user-actions`.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn get_list<S: KernelContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<Json<UserActionList>, AppError> {
    Ok(Json(list_of(&state, &session_id).await?))
}

#[derive(Debug, serde::Deserialize)]
pub struct UiTick {
    pub status: UserActionStatus,
    #[serde(default)]
    pub note: Option<String>,
}

/// The list after a UI tick. `applied` is false when the item was already
/// resolved, in which case nothing changed.
#[derive(Debug, serde::Serialize)]
pub struct UiTickResult {
    #[serde(flatten)]
    pub list: UserActionList,
    pub applied: bool,
}

const FOR_PEOPLE: &str = "only a person can settle this: the key of a machine, a dispatcher or a \
                          program cannot speak for its owner";

/// Refuses every credential but a person's. An item settled here counts as the
/// person's word, and an agent can read the key of the machine it runs on.
pub fn person_only(ctx: &AuthContext, kind: Option<&KeyKind>) -> Result<(), AppError> {
    if kind.is_some_and(|kind| human_reader(ctx, kind)) {
        return Ok(());
    }
    Err(AppError::forbidden(FOR_PEOPLE))
}

/// `POST /api/v1/sessions/{id}/user-actions/{aid}/tick`.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, action_id = %action_id)
)]
pub async fn ui_tick<S: NotifyContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<KeyKind>>,
    Path((session_id, action_id)): Path<(String, Uuid)>,
    Json(req): Json<UiTick>,
) -> Result<Json<UiTickResult>, AppError> {
    person_only(&ctx, kind.as_deref())?;
    let ticked = tick(
        &state,
        &session_id,
        action_id,
        req.status,
        req.note.as_deref(),
        UserActionResolver::User,
    )
    .await?;
    match ticked {
        Ticked::Applied(list) => Ok(Json(UiTickResult { list, applied: true })),
        Ticked::AlreadyResolved(list, _) => Ok(Json(UiTickResult { list, applied: false })),
        Ticked::Missing => Err(AppError::not_found("no such user action on this session")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_title_is_rejected_and_a_long_one_is_trimmed() {
        assert!(clean_title("   ").is_none());
        assert!(clean_title("").is_none());
        assert_eq!(clean_title("  Approve PR #12  ").as_deref(), Some("Approve PR #12"));
        let long = "x".repeat(USER_ACTION_TITLE_MAX + 40);
        assert_eq!(clean_title(&long).unwrap().chars().count(), USER_ACTION_TITLE_MAX);
    }

    #[test]
    fn options_are_two_to_four_named_choices_with_one_recommendation() {
        let option = |label: &str, recommended| UserActionOption {
            label: label.to_owned(),
            description: Some("  ".to_owned()),
            recommended,
        };
        let check = |options: Vec<UserActionOption>, multi| {
            clean_options(&AddUserActionRequest { options, multi, ..Default::default() })
        };
        let good = check(vec![option(" Yes ", true), option("No", false)], false).unwrap();
        assert_eq!(good[0].label, "Yes");
        assert!(good[0].description.is_none() && good[0].recommended);
        assert!(check(Vec::new(), false).unwrap().is_empty());
        assert!(check(vec![option("Yes", false)], false).is_err());
        assert!(check((0..5).map(|n| option(&n.to_string(), false)).collect(), false).is_err());
        assert!(check(vec![option("Yes", false), option("Yes ", false)], false).is_err());
        assert!(check(vec![option("", false), option("No", false)], false).is_err());
        assert!(check(vec![option("A", true), option("B", true)], false).is_err());
        assert!(check(vec![option("A", true), option("B", true)], true).is_ok());
        let long = "x".repeat(USER_ACTION_OPTION_LABEL_MAX + 1);
        assert!(check(vec![option(&long, false), option("No", false)], false).is_err());
    }

    #[test]
    fn blank_optionals_are_dropped_rather_than_stored_empty() {
        assert!(clean_optional(Some("  ")).is_none());
        assert!(clean_optional(None).is_none());
        assert_eq!(clean_optional(Some(" token received ")).as_deref(), Some("token received"));
    }

    #[test]
    fn the_list_query_puts_open_blocking_items_first() {
        assert!(LIST_SQL.contains("ORDER BY (status <> 'open')"));
        assert!(LIST_SQL.contains("(blocking AND status = 'open') DESC"));
    }

    async fn test_pool(name: &str) -> Option<sqlx::PgPool> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    async fn seed(pool: &sqlx::PgPool, tag: &str) -> String {
        let uid = Uuid::new_v4();
        let machine = Uuid::new_v4();
        let sid = format!("{tag}-{}", Uuid::new_v4());
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("{tag}-{uid}"))
            .bind(format!("h-{uid}"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(uid)
            .bind(format!("mk-{machine}"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/w', 'active')",
        )
        .bind(&sid)
        .bind(machine)
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
        sid
    }

    #[tokio::test]
    async fn an_item_persists_and_reads_back_open() {
        let Some(pool) = test_pool("an_item_persists_and_reads_back_open").await else { return };
        let sid = seed(&pool, "ua-persist").await;
        sqlx::query(
            "INSERT INTO session_user_actions (session_id, title, kind, blocking) \
             VALUES ($1, 'Approve PR #12', 'decision', true)",
        )
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
        let items = list(&pool, &sid).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Approve PR #12");
        assert_eq!(items[0].kind, UserActionKind::Decision);
        assert!(items[0].blocking);
        assert_eq!(items[0].status, UserActionStatus::Open);
        assert!(items[0].resolved_by.is_none());
    }

    #[tokio::test]
    async fn open_blocking_items_sort_ahead_of_open_and_resolved_ones() {
        let Some(pool) =
            test_pool("open_blocking_items_sort_ahead_of_open_and_resolved_ones").await
        else {
            return;
        };
        let sid = seed(&pool, "ua-order").await;
        for (title, blocking, status) in [
            ("done one", false, "done"),
            ("plain one", false, "open"),
            ("blocking one", true, "open"),
        ] {
            sqlx::query(
                "INSERT INTO session_user_actions (session_id, title, blocking, status) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&sid)
            .bind(title)
            .bind(blocking)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        }
        let titles: Vec<String> =
            list(&pool, &sid).await.unwrap().into_iter().map(|i| i.title).collect();
        assert_eq!(titles, vec!["blocking one", "plain one", "done one"]);
    }

    #[tokio::test]
    async fn a_users_tick_is_recorded_as_resolved_by_user() {
        let Some(pool) = test_pool("a_users_tick_is_recorded_as_resolved_by_user").await else {
            return;
        };
        let sid = seed(&pool, "ua-tick").await;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO session_user_actions (session_id, title) VALUES ($1, 'Plug the yubikey') \
             RETURNING id",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE session_user_actions SET status = 'done', resolved_at = now(), \
             resolved_by = 'user' WHERE id = $1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        let item = list(&pool, &sid).await.unwrap().remove(0);
        assert_eq!(item.status, UserActionStatus::Done);
        assert_eq!(item.resolved_by, Some(UserActionResolver::User));
        assert!(item.resolved_at.is_some());
    }

    #[test]
    fn the_ui_tick_answer_is_the_list_plus_an_applied_flag() {
        let out = UiTickResult {
            list: UserActionList { session_id: "s".to_owned(), items: Vec::new() },
            applied: false,
        };
        let v = serde_json::to_value(&out).unwrap();
        assert_eq!(v, serde_json::json!({ "session_id": "s", "items": [], "applied": false }));
    }

    #[tokio::test]
    async fn an_admin_reads_another_users_list_under_the_session_read_rule() {
        use cctui_server_kernel::auth::{AuthContext, Scope};
        let Some(pool) =
            test_pool("an_admin_reads_another_users_list_under_the_session_read_rule").await
        else {
            return;
        };
        let sid = seed(&pool, "ua-admin").await;
        sqlx::query("INSERT INTO session_user_actions (session_id, title) VALUES ($1, 'x')")
            .bind(&sid)
            .execute(&pool)
            .await
            .unwrap();
        let caller = |admin| AuthContext {
            user_id: Uuid::new_v4(),
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: if admin { [Scope::Admin].into() } else { std::collections::BTreeSet::new() },
            expires_at: None,
        };
        assert_eq!(
            cctui_server_kernel::authz::authorize_session_read(&caller(false), &sid, &pool).await,
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            cctui_server_kernel::authz::authorize_session_read(&caller(true), &sid, &pool).await,
            Ok(())
        );
        let state = cctui_server_kernel::test_support::TestHost::new(pool);
        let Json(got) = get_list(State(state), Path(sid)).await.unwrap();
        assert_eq!(got.items.len(), 1);
    }

    #[tokio::test]
    async fn deleting_the_session_takes_its_list_with_it() {
        let Some(pool) = test_pool("deleting_the_session_takes_its_list_with_it").await else {
            return;
        };
        let sid = seed(&pool, "ua-cascade").await;
        sqlx::query("INSERT INTO session_user_actions (session_id, title) VALUES ($1, 'x')")
            .bind(&sid)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&sid).execute(&pool).await.unwrap();
        assert!(list(&pool, &sid).await.unwrap().is_empty());
    }
}
