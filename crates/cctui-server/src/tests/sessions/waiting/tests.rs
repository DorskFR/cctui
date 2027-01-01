use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::notifications::NotificationActRequest;
use cctui_proto::api::waiting::{WaitingItem, WaitingKind};
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_notify::routes::notifications;
use cctui_server_sessions::open_prompts::{raise, settle, sweep};
use sqlx::PgPool;
use uuid::Uuid;

use crate::state::AppState;

/// A sweep closes prompts of the whole database, other tests' included, and only
/// the server that swept hears of it: tests that sweep run one at a time.
static SWEEPS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn test_pool(name: &str) -> Option<PgPool> {
    let url = crate::routes::gateway::test_db_url(name)?;
    Some(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db"),
    )
}

async fn user(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(format!("waiting-{id}"))
        .bind(format!("h-{id}"))
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn session(pool: &PgPool, owner: Uuid) -> String {
    let machine = Uuid::new_v4();
    let id = format!("waiting-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
        .bind(machine)
        .bind(owner)
        .bind(format!("mk-{machine}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, tempo) \
         VALUES ($1, $2, $2, $3, '/home/me/shop', 'active', 'blocked')",
    )
    .bind(&id)
    .bind(machine)
    .bind(owner)
    .execute(pool)
    .await
    .unwrap();
    id
}

fn permission(session: &str, request: &str) -> ServerEvent {
    ServerEvent::PermissionRequest {
        session_id: session.into(),
        request_id: request.into(),
        tool_name: "Bash".into(),
        description: "Bash".into(),
        input_preview: r#"{"command":"git push"}"#.into(),
        options: Vec::new(),
    }
}

fn answered(session: &str, request: &str) -> ServerEvent {
    ServerEvent::PermissionResolved { session_id: session.into(), request_id: request.into() }
}

fn ctx(user: Uuid) -> AuthContext {
    AuthContext {
        user_id: user,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: [Scope::Read, Scope::Spawn].into(),
        expires_at: None,
    }
}

async fn waiting(state: &AppState, user: Uuid) -> Vec<WaitingItem> {
    let ctx = ctx(user);
    let Json(list) =
        cctui_server_sessions::waiting::list(State(state.clone()), Extension(ctx)).await.unwrap();
    list.items
}

async fn set(pool: &PgPool, session: &str, change: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE sessions SET {change} WHERE id = $1")))
        .bind(session)
        .execute(pool)
        .await
        .unwrap();
}

fn question(session: &str) -> ServerEvent {
    ServerEvent::AskQuestion {
        session_id: session.into(),
        question: "Which colour?".into(),
        questions: None,
        preamble: None,
        prompt_id: None,
    }
}

async fn age(pool: &PgPool, session: &str, by: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE open_prompts SET raised_at = now() - interval '{by}' WHERE session_id = $1"
    )))
    .bind(session)
    .execute(pool)
    .await
    .unwrap();
}

async fn held(state: &AppState, session: &str) -> Vec<String> {
    let pending = state.permission_store.read().await.list_pending();
    let mut ids: Vec<_> =
        pending.into_iter().filter(|p| p.session_id == session).map(|p| p.request_id).collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn every_kind_is_listed_for_its_owner_only() {
    let Some(pool) = test_pool("every_kind_is_listed_for_its_owner_only").await else { return };
    let state = AppState::for_test(pool.clone());
    let (me, other) = (user(&pool).await, user(&pool).await);
    let (mine, theirs) = (session(&pool, me).await, session(&pool, other).await);
    raise(&state, permission(&theirs, "r-theirs")).await;
    raise(&state, permission(&mine, "r-mine")).await;
    raise(
        &state,
        ServerEvent::AskQuestion {
            session_id: mine.clone(),
            question: "Which colour?".into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        },
    )
    .await;
    raise(
        &state,
        ServerEvent::PlanRequest {
            session_id: mine.clone(),
            plan: "# Move the store".into(),
            preamble: None,
            prompt_id: None,
        },
    )
    .await;
    sqlx::query("INSERT INTO session_user_actions (session_id, title) VALUES ($1, 'Plug it in')")
        .bind(&mine)
        .execute(&pool)
        .await
        .unwrap();
    for (kind, title) in [("approval", "Ship it?"), ("system_alert", "Not a question")] {
        sqlx::query(
            "INSERT INTO notifications (user_id, kind, session_id, title) VALUES ($1, $2, $3, $4)",
        )
        .bind(me)
        .bind(kind)
        .bind(&mine)
        .bind(title)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO context_items (user_id, kind, name, title, pending) \
         VALUES ($1, 'rule', 'be-brief', 'Be brief', '{\"title\":\"Be brief\",\"body\":\"Short.\"}')",
    )
    .bind(me)
    .execute(&pool)
    .await
    .unwrap();

    let items = waiting(&state, me).await;
    let seen: Vec<_> = items.iter().map(|i| (i.kind, i.title.as_str())).collect();
    assert_eq!(
        seen,
        [
            (WaitingKind::Permission, "Bash"),
            (WaitingKind::Question, "Which colour?"),
            (WaitingKind::Plan, "Move the store"),
            (WaitingKind::UserAction, "Plug it in"),
            (WaitingKind::Approval, "Ship it?"),
            (WaitingKind::Context, "Be brief"),
        ]
    );
    assert_eq!(items[0].detail.as_deref(), Some("git push"));
    assert_eq!(items[0].session_label.as_deref(), Some("shop"));

    settle(&state, answered(&mine, "r-mine")).await;
    assert!(waiting(&state, me).await.iter().all(|i| i.kind != WaitingKind::Permission));
    assert_eq!(waiting(&state, other).await.len(), 1);
}

#[tokio::test]
async fn a_question_outlives_the_archive_of_its_session() {
    use cctui_proto::adapter::RemoveInitiator;
    use cctui_proto::api::{AddUserActionRequest, UserActionKind, UserActionStatus};
    use cctui_server_kernel::state_events::Actor;
    use cctui_server_notify::routes::user_actions as questions;
    let name = "a_question_outlives_the_archive_of_its_session";
    let Some(pool) = test_pool(name).await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    // One left by an archive of before: its notice was closed then.
    sqlx::query("INSERT INTO session_user_actions (session_id, title) VALUES ($1, 'Long gone')")
        .bind(&s)
        .execute(&pool)
        .await
        .unwrap();
    for title in ["Pick a colour", "Plug it in"] {
        let ask = AddUserActionRequest {
            title: title.into(),
            detail: None,
            kind: UserActionKind::Action,
            blocking: false,
            ..Default::default()
        };
        questions::add(&state, &s, &ask).await.unwrap();
    }
    cctui_server_sessions::routes::sessions::archive_one(
        &state,
        &s,
        false,
        RemoveInitiator::User,
        Actor::System,
    )
    .await
    .unwrap();
    let left = waiting(&state, me).await;
    let seen: Vec<_> = left.iter().map(|i| (i.title.as_str(), i.archived)).collect();
    assert_eq!(seen, [("Pick a colour", true), ("Plug it in", true)]);
    let bell = cctui_server_notify::notify::store::unread_count(&pool, me).await.unwrap();
    assert_eq!(bell, 2, "both stay in the bell");

    let done = questions::UiTick { status: UserActionStatus::Done, note: None };
    let id: Uuid = left[0].ref_id.parse().unwrap();
    let ticked = questions::ui_tick(
        State(state.clone()),
        Extension(ctx(me)),
        Some(axum::Extension(cctui_server_kernel::auth::KeyKind::Human)),
        Path((s.clone(), id)),
        Json(done),
    )
    .await;
    assert!(ticked.unwrap().0.applied);
    assert_eq!(waiting(&state, me).await.len(), 1, "answered from the list");

    let next = session(&pool, me).await;
    sqlx::query(
        "UPDATE sessions SET parent_id = $2, metadata = '{\"relation\":\"followup\"}' WHERE id = $1",
    )
    .bind(&next)
    .bind(&s)
    .execute(&pool)
    .await
    .unwrap();
    cctui_server_sessions::handover::adopt_orphans(&state, &next).await;
    let moved = waiting(&state, me).await;
    let of_next: Vec<_> = moved.iter().map(|i| (i.title.as_str(), i.archived)).collect();
    assert_eq!(of_next, [("Plug it in", false)]);
    assert!(moved.iter().all(|i| i.session_id.as_deref() == Some(next.as_str())));
}

#[tokio::test]
async fn settling_a_question_of_an_archived_session_starts_nothing() {
    use cctui_proto::adapter::RemoveInitiator;
    use cctui_proto::api::{AddUserActionRequest, UserActionKind, UserActionStatus};
    use cctui_server_kernel::state_events::Actor;
    use cctui_server_notify::routes::notifications::DismissQuery;
    use cctui_server_notify::routes::user_actions as questions;
    let name = "settling_a_question_of_an_archived_session_starts_nothing";
    let Some(pool) = test_pool(name).await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let events = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM inbox_events WHERE user_id = $1")
            .bind(me)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let clear = async |confirm| {
        let query = axum::extract::Query(DismissQuery { confirm });
        let Json(out) = notifications::clear_all(State(state.clone()), Extension(ctx(me)), query)
            .await
            .unwrap();
        (out.cleared, out.kept)
    };
    for archived in [false, true] {
        let s = session(&pool, me).await;
        for (title, blocking) in [("a", true), ("b", true), ("c", true), ("d", false)] {
            let kind = UserActionKind::Action;
            let ask =
                AddUserActionRequest { title: title.into(), kind, blocking, ..Default::default() };
            questions::add(&state, &s, &ask).await.unwrap();
        }
        if archived {
            let (by, actor) = (RemoveInitiator::User, Actor::System);
            cctui_server_sessions::routes::sessions::archive_one(&state, &s, false, by, actor)
                .await
                .unwrap();
        }
        let before = events().await;
        let open = waiting(&state, me).await;
        for (item, status) in open.iter().zip([UserActionStatus::Dropped, UserActionStatus::Done]) {
            let id: Uuid = item.ref_id.parse().unwrap();
            let tick = questions::UiTick { status, note: None };
            let path = Path((s.clone(), id));
            let _ = questions::ui_tick(
                State(state.clone()),
                Extension(ctx(me)),
                Some(axum::Extension(cctui_server_kernel::auth::KeyKind::Human)),
                path,
                Json(tick),
            )
            .await
            .unwrap();
        }
        if archived {
            // The two answered ones are still listed.
            assert_eq!(clear(false).await, (2, 2), "asked about before they go for good");
            assert_eq!(clear(true).await, (2, 0));
            assert!(waiting(&state, me).await.is_empty());
            assert_eq!(events().await, before, "nothing for an inbox to start a session with");
        } else {
            assert_eq!(events().await, before + 2, "a live session hears the answers");
            assert_eq!(clear(true).await, (4, 0));
            for item in waiting(&state, me).await {
                let id: Uuid = item.ref_id.parse().unwrap();
                let tick = questions::UiTick { status: UserActionStatus::Dropped, note: None };
                let path = Path((s.clone(), id));
                let _ = questions::ui_tick(
                    State(state.clone()),
                    Extension(ctx(me)),
                    Some(axum::Extension(cctui_server_kernel::auth::KeyKind::Human)),
                    path,
                    Json(tick),
                )
                .await
                .unwrap();
            }
            assert_eq!(clear(true).await, (1, 0), "the late answer to c has a notice of its own");
        }
    }
}

/// opencode and ACP agents report that they work while a prompt is open.
#[tokio::test]
async fn the_list_and_the_tile_say_which_sessions_ask_whatever_the_agent_reports() {
    use cctui_proto::classifier::Bucket;
    use cctui_server_sessions::routes::{sessions, stats};
    let Some(pool) = test_pool("list_says_which_sessions_ask").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let (asks, blocked, works, gone) = (
        session(&pool, me).await,
        session(&pool, me).await,
        session(&pool, me).await,
        session(&pool, me).await,
    );
    for s in [&asks, &blocked, &works, &gone] {
        set(&pool, s, "tempo = 'active', agent_state = 'working'").await;
    }
    raise(&state, permission(&asks, "call_1")).await;
    raise(&state, permission(&gone, "call_1")).await;
    set(&pool, &gone, "status = 'ended', ended_at = now(), end_reason = 'daemon_lost'").await;
    for (s, blocking) in [(&blocked, true), (&works, false)] {
        sqlx::query(
            "INSERT INTO session_user_actions (session_id, title, blocking) VALUES ($1, 'x', $2)",
        )
        .bind(s)
        .bind(blocking)
        .execute(&pool)
        .await
        .unwrap();
    }
    let Json(tile) = stats::session_stats(
        State(state.clone()),
        Extension(ctx(me)),
        axum::extract::Query(stats::SessionStatsParams::default()),
    )
    .await
    .unwrap();
    assert_eq!((tile.live, tile.needs_input), (1, 2));
    let response = sessions::list_sessions(
        State(state),
        Extension(ctx(me)),
        None,
        axum::extract::Query(sessions::ListParams::default()),
        axum::http::HeaderMap::new(),
    )
    .await
    .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: cctui_proto::api::SessionListResponse = serde_json::from_slice(&body).unwrap();
    for (s, want) in [
        (&asks, Bucket::Blocked),
        (&blocked, Bucket::Blocked),
        (&works, Bucket::Working),
        (&gone, Bucket::Done),
    ] {
        let row = list.sessions.iter().find(|row| row.id == *s).expect("listed");
        assert_eq!(row.bucket, want);
        assert_eq!(row.attention.is_some(), want == Bucket::Blocked);
    }
}

#[tokio::test]
async fn an_open_prompt_outlives_a_night_and_a_restart() {
    let _alone = SWEEPS.lock().await;
    let Some(pool) = test_pool("an_open_prompt_outlives_a_night_and_a_restart").await else {
        return;
    };
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    let before = AppState::for_test(pool.clone());
    raise(&before, permission(&s, "ab#perm1")).await;
    age(&pool, &s, "9 hours").await;
    sweep(&before).await;
    assert_eq!(held(&before, &s).await, ["ab#perm1"]);

    let restarted = AppState::for_test(pool.clone());
    assert!(held(&restarted, &s).await.is_empty());
    sweep(&restarted).await;
    assert_eq!(held(&restarted, &s).await, ["ab#perm1"]);
    assert_eq!(waiting(&restarted, me).await.len(), 1);
}

#[tokio::test]
async fn prompts_nobody_can_answer_are_closed() {
    let _alone = SWEEPS.lock().await;
    let Some(pool) = test_pool("prompts_nobody_can_answer_are_closed").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let (moved_on, over) = (session(&pool, me).await, session(&pool, me).await);
    raise(&state, permission(&moved_on, "ab#perm1")).await;
    raise(&state, permission(&over, "call-1")).await;
    age(&pool, &moved_on, "2 minutes").await;
    sqlx::query("UPDATE sessions SET tempo = 'active' WHERE id = $1")
        .bind(&moved_on)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(&over)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(waiting(&state, me).await.len(), 1, "an ended session is never listed");
    sweep(&state).await;
    assert!(held(&state, &moved_on).await.is_empty());
    assert!(held(&state, &over).await.is_empty());
    assert!(waiting(&state, me).await.is_empty());
}

#[tokio::test]
async fn a_restarted_daemon_replaces_the_prompt_it_raises_again() {
    let Some(pool) = test_pool("a_restarted_daemon_replaces_the_prompt_it_raises_again").await
    else {
        return;
    };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    raise(&state, permission(&s, "ab#perm7")).await;
    raise(&state, permission(&s, "ab#perm1")).await;
    raise(&state, permission(&s, "call-1")).await;
    raise(&state, permission(&s, "call-2")).await;
    assert_eq!(held(&state, &s).await, ["ab#perm1", "call-1", "call-2"]);
    assert_eq!(waiting(&state, me).await.len(), 3);
}

#[tokio::test]
async fn a_prompt_comes_back_with_a_daemon_that_was_away() {
    let _alone = SWEEPS.lock().await;
    let Some(pool) = test_pool("a_prompt_comes_back_with_a_daemon_that_was_away").await else {
        return;
    };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    raise(&state, permission(&s, "ab#perm1")).await;
    raise(&state, question(&s)).await;
    set(&pool, &s, "status = 'ended', end_reason = 'daemon_lost'").await;
    sweep(&state).await;
    assert!(waiting(&state, me).await.is_empty(), "nobody can answer meanwhile");
    set(&pool, &s, "status = 'active', end_reason = NULL").await;
    sweep(&state).await;
    assert_eq!(waiting(&state, me).await.len(), 2);

    set(&pool, &s, "status = 'ended', end_reason = 'completed'").await;
    sweep(&state).await;
    set(&pool, &s, "status = 'active', end_reason = NULL").await;
    assert!(waiting(&state, me).await.is_empty(), "a finished session asks nothing");
}

#[tokio::test]
async fn a_machine_that_is_back_without_the_session_takes_its_hooks_cards_along() {
    let _alone = SWEEPS.lock().await;
    let Some(pool) = test_pool("a_machine_that_is_back_without_the_session").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    set(
        &pool,
        &s,
        "adapter_id = 'claude-code', status = 'ended', end_reason = 'machine_offline', \
                    ended_at = now() - interval '1 hour'",
    )
    .await;
    raise(&state, permission(&s, "s-4711")).await;
    let seen = |ago: &'static str| {
        let sql = "UPDATE machines SET last_seen_at = now() - $2::text::interval \
                   WHERE id = (SELECT machine_uuid FROM sessions WHERE id = $1)";
        sqlx::query(sql).bind(&s).bind(ago).execute(&pool)
    };
    seen("1 hour").await.unwrap();
    sweep(&state).await;
    assert_eq!(held(&state, &s).await, ["s-4711"], "the machine is still away");
    seen("50 minutes").await.unwrap();
    sweep(&state).await;
    assert!(held(&state, &s).await.is_empty());
}

#[tokio::test]
async fn a_card_whose_hook_ended_unseen_is_closed_when_the_daemon_names_the_open_ones() {
    use cctui_proto::adapter::AdapterEvent;
    use cctui_server_sessions::routes::daemon::bumps::Bumps;
    use cctui_server_sessions::routes::daemon::events;
    use cctui_server_sessions::routes::daemon::ingest::Stored;
    let Some(pool) = test_pool("a_card_whose_hook_ended_unseen_is_closed").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let (s, other) = (session(&pool, me).await, session(&pool, me).await);
    for id in ["s-1", "s-2", "ab#perm1"] {
        raise(&state, permission(&s, id)).await;
    }
    raise(&state, permission(&other, "o-1")).await;
    let event =
        AdapterEvent::HookAsks { local_id: s.clone(), request_ids: vec!["s-2".into(), "x".into()] };
    let bumps = Bumps::default();
    let machine = Uuid::new_v4();
    events::handle_event(&state, &bumps, machine, me, "claude-code", event, Stored::Pending)
        .await
        .unwrap();
    assert_eq!(held(&state, &s).await, ["ab#perm1", "s-2"]);
    assert_eq!(held(&state, &other).await, ["o-1"]);
    assert_eq!(waiting(&state, me).await.len(), 3);
}

#[tokio::test]
async fn a_question_the_agent_went_past_is_closed() {
    let _alone = SWEEPS.lock().await;
    let Some(pool) = test_pool("a_question_the_agent_went_past_is_closed").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let (went_on, asking) = (session(&pool, me).await, session(&pool, me).await);
    for s in [&went_on, &asking] {
        raise(&state, question(s)).await;
        age(&pool, s, "10 minutes").await;
    }
    let other = session(&pool, me).await;
    set(&pool, &other, "tempo = 'active', adapter_id = 'opencode'").await;
    raise(&state, permission(&other, "per_1")).await;
    age(&pool, &other, "10 minutes").await;
    set(&pool, &went_on, "tempo = 'active', adapter_id = 'claude-code'").await;
    set(&pool, &asking, "adapter_id = 'claude-code'").await;
    for s in [&went_on, &asking, &other] {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload) \
             VALUES ($1, 'message', jsonb_build_object('role', 'assistant', 'content', 'On it', \
                     'ts', extract(epoch FROM now()) * 1000))",
        )
        .bind(s)
        .execute(&pool)
        .await
        .unwrap();
    }
    sweep(&state).await;
    let mut left: Vec<_> =
        waiting(&state, me).await.into_iter().filter_map(|i| i.session_id).collect();
    let mut open = [asking, other];
    left.sort();
    open.sort();
    assert_eq!(left, open, "an agent that never says it is blocked keeps its prompt");
}

#[tokio::test]
async fn an_answer_that_reached_nobody_leaves_the_prompt_open() {
    let Some(pool) = test_pool("an_answer_that_reached_nobody_leaves_the_prompt_open").await else {
        return;
    };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    set(&pool, &s, "adapter_id = 'claude-code'").await;
    raise(&state, permission(&s, "ab#perm1")).await;
    let mut events = state.bus.subscribe_server();
    let response = cctui_server_sessions::ws::on_permission_response(
        &state,
        &ctx(me),
        cctui_proto::ws::TuiCommand::PermissionResponse {
            session_id: s.clone(),
            request_id: "ab#perm1".into(),
            behavior: "allow".into(),
            option_id: None,
            require_bound: false,
        },
    )
    .await;
    assert!(response.is_err());
    assert_eq!(held(&state, &s).await, ["ab#perm1"]);
    assert_eq!(waiting(&state, me).await.len(), 1);
    assert!(
        matches!(&*events.try_recv().unwrap().event, ServerEvent::PermissionRequest { .. }),
        "clients that hid the prompt show it again"
    );
}

#[tokio::test]
async fn a_server_that_does_not_know_the_table_is_followed() {
    let _alone = SWEEPS.lock().await;
    let Some(pool) = test_pool("a_server_that_does_not_know_the_table_is_followed").await else {
        return;
    };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    let relayed = crate::routes::internal::apply_server_event;
    relayed(&state, &permission(&s, "ab#perm1")).await;
    assert_eq!(waiting(&state, me).await.len(), 1);
    relayed(&state, &answered(&s, "ab#perm1")).await;
    assert!(waiting(&state, me).await.is_empty());
    relayed(&state, &permission(&s, "ab#perm1")).await;
    sweep(&state).await;
    assert!(waiting(&state, me).await.is_empty(), "a late relay does not bring it back");
}

#[tokio::test]
async fn a_hook_permission_closes_once_the_hook_has_given_up() {
    let _alone = SWEEPS.lock().await;
    let Some(pool) = test_pool("a_hook_permission_closes_once_the_hook_has_given_up").await else {
        return;
    };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let (claude, codex) = (session(&pool, me).await, session(&pool, me).await);
    set(&pool, &claude, "adapter_id = 'claude-code', tempo = 'active'").await;
    set(&pool, &codex, "adapter_id = 'codex', tempo = 'active'").await;
    let hooks = [format!("{claude}-101"), format!("{claude}-102")];
    for hook in &hooks {
        raise(&state, permission(&claude, hook)).await;
    }
    raise(&state, permission(&codex, "call-1")).await;
    age(&pool, &claude, "23 hours").await;
    age(&pool, &codex, "30 hours").await;
    sweep(&state).await;
    assert_eq!(held(&state, &claude).await, hooks, "both hooks still wait for an answer");

    age(&pool, &claude, "26 hours").await;
    sweep(&state).await;
    assert!(held(&state, &claude).await.is_empty());
    assert_eq!(held(&state, &codex).await, ["call-1"]);
}

#[tokio::test]
async fn a_child_waiting_for_its_live_parent_is_not_the_users_to_answer() {
    let Some(pool) = test_pool("a_child_waiting_for_its_live_parent").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let (parent, child, next) =
        (session(&pool, me).await, session(&pool, me).await, session(&pool, me).await);
    set(&pool, &child, &format!("parent_id = '{parent}'")).await;
    set(
        &pool,
        &next,
        &format!("parent_id = '{parent}', metadata = '{{\"relation\":\"followup\"}}'"),
    )
    .await;
    for (id, title) in [(&parent, "parent asks"), (&child, "child asks"), (&next, "follow-up asks")]
    {
        sqlx::query(
            "INSERT INTO notifications (user_id, kind, session_id, title) \
             VALUES ($1, 'approval', $2, $3)",
        )
        .bind(me)
        .bind(id)
        .bind(title)
        .execute(&pool)
        .await
        .unwrap();
    }
    raise(&state, permission(&child, "r-child")).await;
    let titles = |items: Vec<WaitingItem>| {
        let mut t: Vec<_> = items.into_iter().map(|i| i.title).collect();
        t.sort();
        t
    };
    assert_eq!(titles(waiting(&state, me).await), ["Bash", "follow-up asks", "parent asks"]);

    set(&pool, &parent, "status = 'archived'").await;
    assert_eq!(
        titles(waiting(&state, me).await),
        ["Bash", "child asks", "follow-up asks"],
        "nobody else is left to answer the child"
    );
}

#[tokio::test]
async fn what_a_child_asked_its_parent_is_listed_once_the_parent_is_gone() {
    let Some(pool) = test_pool("what_a_child_asked_its_parent").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let (parent, child) = (session(&pool, me).await, session(&pool, me).await);
    set(&pool, &child, &format!("parent_id = '{parent}', tempo = 'idle', agent_state = 'done'"))
        .await;
    let asked = async |status: &str, headline: &str| {
        sqlx::query(
            "INSERT INTO session_outcomes (session_id, status, headline, source, created_at) \
             VALUES ($1, $2, $3, 'tool', clock_timestamp())",
        )
        .bind(&child)
        .bind(status)
        .bind(headline)
        .execute(&pool)
        .await
        .unwrap();
    };
    asked("needs_input", "Which colour?").await;
    assert!(waiting(&state, me).await.is_empty(), "its parent answers");
    set(&pool, &parent, "status = 'ended'").await;
    let items = waiting(&state, me).await;
    assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Which colour?"]);
    assert!(items[0].cut, "it is answered in the session");
    asked("result", "Done.").await;
    assert!(waiting(&state, me).await.is_empty(), "a later outcome settles it");
}

async fn notice(pool: &PgPool, session: &str) -> (Uuid, String) {
    sqlx::query_as(
        "SELECT id, state FROM notifications WHERE session_id = $1 AND kind = 'needs_input' \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(session)
    .fetch_one(pool)
    .await
    .expect("the prompt raised a notice")
}

async fn press(state: &AppState, who: AuthContext, id: Uuid, action: &str) -> StatusCode {
    let req =
        NotificationActRequest { action: action.into(), note: None, channel: Some("web".into()) };
    notifications::act(State(state.clone()), Extension(who), Path(id), Json(req))
        .await
        .map_or_else(|e| e.status(), |_| StatusCode::OK)
}

#[tokio::test]
async fn a_prompt_is_answered_from_its_notice() {
    let Some(pool) = test_pool("a_prompt_is_answered_from_its_notice").await else { return };
    let state = AppState::for_test(pool.clone());
    let (me, other) = (user(&pool).await, user(&pool).await);
    let s = session(&pool, me).await;
    raise(&state, permission(&s, "r1")).await;
    let (id, open) = notice(&pool, &s).await;
    assert_eq!(open, "pending");

    assert_eq!(press(&state, ctx(other), id, "allow").await, StatusCode::NOT_FOUND);
    let reader = AuthContext { scopes: [Scope::Read].into(), ..ctx(me) };
    assert_eq!(press(&state, reader, id, "allow").await, StatusCode::FORBIDDEN);
    assert_eq!(press(&state, ctx(me), id, "allow").await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(notice(&pool, &s).await.1, "pending", "nobody took the answer: still open");
    assert_eq!(held(&state, &s).await, ["r1"]);

    let machine: Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(&s)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    state.bus.register_daemon(machine, Uuid::new_v4(), tx);
    let daemon = tokio::spawn(async move { rx.recv().await });
    assert_eq!(press(&state, ctx(me), id, "deny").await, StatusCode::OK);
    let sent = daemon.await.unwrap().expect("the machine got the answer");
    let sent = format!("{sent:?}");
    assert!(sent.contains("allow: false") && sent.contains("r1"), "{sent}");
    assert!(held(&state, &s).await.is_empty());
    assert_eq!(notice(&pool, &s).await.1, "resolved", "the push is taken back");
    assert_eq!(press(&state, ctx(me), id, "allow").await, StatusCode::CONFLICT);
}

#[tokio::test]
async fn clear_all_leaves_the_notice_of_an_open_prompt_and_its_push() {
    use cctui_server_notify::routes::notifications::DismissQuery;
    let Some(pool) = test_pool("clear_all_leaves_an_open_prompt").await else { return };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let clear = async |confirm| {
        let query = axum::extract::Query(DismissQuery { confirm });
        let Json(out) = notifications::clear_all(State(state.clone()), Extension(ctx(me)), query)
            .await
            .unwrap();
        (out.cleared, out.kept)
    };
    let prompts: [fn(&str, &str) -> ServerEvent; 2] = [permission, |s, _| question(s)];
    for event in prompts {
        let s = session(&pool, me).await;
        raise(&state, event(&s, "r1")).await;
        let (id, _) = notice(&pool, &s).await;
        let push: Uuid = sqlx::query_scalar(
            "INSERT INTO notification_deliveries (notification_id, channel, op, stage) \
             VALUES ($1, 'web_push', 'send', 1) RETURNING id",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        for confirm in [false, true] {
            assert_eq!(clear(confirm).await, (0, 0), "nothing to ask about");
        }
        assert_eq!(notice(&pool, &s).await.1, "pending");
        let planned: String =
            sqlx::query_scalar("SELECT state FROM notification_deliveries WHERE id = $1")
                .bind(push)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(planned, "scheduled", "a phone still hears of it");

        sqlx::query("DELETE FROM open_prompts WHERE session_id = $1")
            .bind(&s)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(clear(false).await, (1, 0), "a left-over is news like any other");
    }
}

#[tokio::test]
async fn a_prompt_answered_elsewhere_takes_its_notice_along() {
    let Some(pool) = test_pool("a_prompt_answered_elsewhere_takes_its_notice").await else {
        return;
    };
    let state = AppState::for_test(pool.clone());
    let me = user(&pool).await;
    let s = session(&pool, me).await;
    raise(&state, permission(&s, "r1")).await;
    settle(&state, answered(&s, "r1")).await;
    assert_eq!(notice(&pool, &s).await.1, "resolved");
}

/// Started on another person's machine: its owner is asked, and the admin who started it; not
/// another admin, not a starter who is no admin, and the starter hears of no other session there.
#[tokio::test]
async fn an_admin_is_asked_about_a_session_they_started_on_another_machine() {
    let Some(pool) = test_pool("waiting-launched-elsewhere").await else { return };
    let state = AppState::for_test(pool.clone());
    let (owner, starter, other) = (user(&pool).await, user(&pool).await, user(&pool).await);
    let (launched, foreign) = (session(&pool, owner).await, session(&pool, owner).await);
    sqlx::query("UPDATE sessions SET spawned_by = $2 WHERE id = $1")
        .bind(&launched)
        .bind(starter)
        .execute(&pool)
        .await
        .unwrap();
    for id in [&launched, &foreign] {
        raise(&state, permission(id, &format!("{id}-1"))).await;
        sqlx::query("INSERT INTO session_user_actions (session_id, title) VALUES ($1, 'Pick one')")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    let seen = async |user: Uuid, admin: bool| {
        let mut ctx = ctx(user);
        if admin {
            ctx.scopes.insert(Scope::Admin);
        }
        let Json(list) = cctui_server_sessions::waiting::list(State(state.clone()), Extension(ctx))
            .await
            .unwrap();
        let mut ids: Vec<_> = list.items.into_iter().filter_map(|i| i.session_id).collect();
        ids.sort();
        ids
    };
    let twice = |id: &String| vec![id.clone(), id.clone()];
    assert_eq!(seen(starter, true).await, twice(&launched));
    assert!(seen(starter, false).await.is_empty());
    assert!(seen(other, true).await.is_empty());
    let mut both = [twice(&launched), twice(&foreign)].concat();
    both.sort();
    assert_eq!(seen(owner, false).await, both);

    let mut admin = ctx(starter);
    admin.scopes.insert(Scope::Admin);
    let may_answer = cctui_server_sessions::ws::ws_drives_session::<AppState>;
    assert!(may_answer(&state, &admin, &launched).await, "who is asked can answer");
    assert!(!may_answer(&state, &ctx(starter), &launched).await);
}
