use super::*;
use cctui_server_notify::routes::user_actions;

async fn test_pool(name: &str) -> Option<sqlx::PgPool> {
    let url = crate::routes::gateway::test_db_url(name)?;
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

fn a_person() -> axum::Extension<cctui_server_kernel::auth::AuthContext> {
    use cctui_server_kernel::auth::{AuthContext, Scope};
    axum::Extension(AuthContext {
        user_id: Uuid::new_v4(),
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: [Scope::Read, Scope::Spawn].into(),
        expires_at: None,
    })
}

async fn open_item(pool: &sqlx::PgPool, sid: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO session_user_actions (session_id, title) VALUES ($1, 'Plug the yubikey') \
         RETURNING id",
    )
    .bind(sid)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_agent_tick_after_the_users_leaves_the_users_resolution() {
    let Some(pool) = test_pool("an_agent_tick_after_the_users_leaves_the_users_resolution").await
    else {
        return;
    };
    let sid = seed(&pool, "ua-guard").await;
    let id = open_item(&pool, &sid).await;
    let state = AppState::for_test(pool.clone());
    let mut rx = state.bus.subscribe_server();

    let Json(first) = ui_tick(
        State(state.clone()),
        a_person(),
        Some(axum::Extension(cctui_server_kernel::auth::KeyKind::Human)),
        Path((sid.clone(), id)),
        Json(UiTick { status: UserActionStatus::Done, note: Some("plugged".to_owned()) }),
    )
    .await
    .unwrap();
    assert!(first.applied);
    assert!(matches!(
        &*rx.try_recv().unwrap().event,
        cctui_proto::ws::ServerEvent::UserActions { .. }
    ));
    let before = list(&pool, &sid).await.unwrap().remove(0);

    let second = tick(
        &state,
        &sid,
        id,
        UserActionStatus::Dropped,
        Some("gave up"),
        UserActionResolver::Agent,
    )
    .await
    .unwrap();
    let Ticked::AlreadyResolved(_, current) = second else {
        panic!("a second tick must not apply");
    };
    assert_eq!(
        already_resolved(&current),
        "this item was already done by the user; left unchanged"
    );
    assert!(rx.try_recv().is_err(), "a tick that changed nothing must not broadcast");

    let after = list(&pool, &sid).await.unwrap().remove(0);
    assert_eq!(after.resolved_by, Some(UserActionResolver::User));
    assert_eq!(after.status, UserActionStatus::Done);
    assert_eq!(after.note.as_deref(), Some("plugged"));
    assert_eq!(after.resolved_at, before.resolved_at);

    let Json(again) = ui_tick(
        State(state),
        a_person(),
        Some(axum::Extension(cctui_server_kernel::auth::KeyKind::Human)),
        Path((sid, id)),
        Json(UiTick { status: UserActionStatus::Done, note: None }),
    )
    .await
    .unwrap();
    assert!(!again.applied);
    assert_eq!(again.list.items[0].resolved_by, Some(UserActionResolver::User));
}

#[tokio::test]
async fn two_concurrent_ticks_resolve_the_item_once() {
    let Some(pool) = test_pool("two_concurrent_ticks_resolve_the_item_once").await else {
        return;
    };
    let sid = seed(&pool, "ua-race").await;
    let id = open_item(&pool, &sid).await;
    let state = AppState::for_test(pool.clone());
    let (a, b) = tokio::join!(
        tick(&state, &sid, id, UserActionStatus::Done, None, UserActionResolver::User),
        tick(&state, &sid, id, UserActionStatus::Dropped, None, UserActionResolver::Agent),
    );
    let outcomes = [a.unwrap(), b.unwrap()];
    let applied = outcomes.iter().filter(|t| matches!(t, Ticked::Applied(_))).count();
    let refused = outcomes.iter().filter(|t| matches!(t, Ticked::AlreadyResolved(..))).count();
    assert_eq!((applied, refused), (1, 1));
    let item = list(&pool, &sid).await.unwrap().remove(0);
    let winner = if matches!(outcomes[0], Ticked::Applied(_)) {
        (UserActionStatus::Done, UserActionResolver::User)
    } else {
        (UserActionStatus::Dropped, UserActionResolver::Agent)
    };
    assert_eq!((item.status, item.resolved_by), (winner.0, Some(winner.1)));
}

#[tokio::test]
async fn only_open_items_count_against_the_limit() {
    use cctui_proto::api::{AddUserActionRequest, USER_ACTION_LIMIT, UserActionKind};
    let Some(pool) = test_pool("user_action_limit_counts_open").await else { return };
    let sid = seed(&pool, "ua-limit").await;
    let state = AppState::for_test(pool.clone());
    let fill = async |status: &str, resolved: bool| {
        sqlx::query(
            "INSERT INTO session_user_actions (session_id, title, status, resolved_at) \
             SELECT $1, $2::text || n, $2::text, CASE WHEN $3::bool THEN now() - make_interval(secs => 100 - n) END \
             FROM generate_series(1, 60) n",
        )
        .bind(&sid)
        .bind(status)
        .bind(resolved)
        .execute(&pool)
        .await
        .unwrap();
    };
    let ask = async |title: &str| {
        let req = AddUserActionRequest {
            title: title.into(),
            detail: None,
            kind: UserActionKind::Action,
            blocking: false,
            ..Default::default()
        };
        add(&state, &sid, &req).await.unwrap()
    };
    fill("done", true).await;
    let added = ask("Plug the yubikey").await;
    assert!(added.error.is_none(), "{:?}", added.error);
    let shown = &added.list.items;
    assert_eq!(shown.len(), 1 + USER_ACTION_LIMIT, "the list stays short");
    assert!(shown.iter().any(|i| i.title == "done60") && shown.iter().all(|i| i.title != "done1"));
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM session_user_actions WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kept, 61, "nothing is deleted");

    fill("open", false).await;
    assert!(ask("One more").await.error.unwrap().contains("open user actions"));
}

#[tokio::test]
async fn a_tick_on_an_unknown_id_is_missing() {
    let Some(pool) = test_pool("a_tick_on_an_unknown_id_is_missing").await else { return };
    let sid = seed(&pool, "ua-missing").await;
    let state = AppState::for_test(pool);
    let got =
        tick(&state, &sid, Uuid::new_v4(), UserActionStatus::Done, None, UserActionResolver::Agent)
            .await
            .unwrap();
    assert!(matches!(got, Ticked::Missing));
}

/// The answer to an item: stored with its message in one go, counted once, and
/// taken back only until the message has gone out.
#[tokio::test]
async fn an_answer_is_a_message_that_can_be_taken_back_until_it_goes_out() {
    use crate::routes::user_action_answer::{answer, take_back};
    use axum::extract::{Path, State};
    use cctui_proto::api::{AddUserActionRequest, AnswerUserActionRequest, UserActionOption};
    use cctui_server_kernel::auth::Scope;

    let Some(pool) = test_pool("an_answer_is_a_message_that_can_be_taken_back").await else {
        return;
    };
    let state = crate::state::AppState::for_test(pool.clone());
    let sid = seed(&pool, "ua-answer").await;
    let owner: Uuid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    let option = |label: &str| UserActionOption { label: label.into(), ..Default::default() };
    let ask = async |title: &str| {
        let req = AddUserActionRequest {
            title: title.into(),
            options: vec![option("Yes"), option("No")],
            ..Default::default()
        };
        add(&state, &sid, &req).await.unwrap().added.unwrap()
    };
    let ctx = || {
        axum::Extension(cctui_server_kernel::auth::AuthContext {
            user_id: owner,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read, Scope::Spawn].into(),
            expires_at: None,
        })
    };
    let person = || Some(axum::Extension(cctui_server_kernel::auth::KeyKind::Human));
    let say = async |id: Uuid, picks: Vec<usize>, text: Option<&str>| {
        let req = AnswerUserActionRequest { picks, text: text.map(str::to_owned) };
        answer(State(state.clone()), ctx(), person(), Path((sid.clone(), id)), axum::Json(req))
            .await
    };
    let undo = async |id: Uuid| {
        take_back(State(state.clone()), ctx(), person(), Path((sid.clone(), id))).await.unwrap().0
    };
    let messages = async || -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT e.status, e.body FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
              WHERE l.key = 'session:' || $1 ORDER BY e.created_at",
        )
        .bind(&sid)
        .fetch_all(&pool)
        .await
        .unwrap()
    };

    let id = ask("Ship it?").await;
    assert!(say(id, vec![2], None).await.is_err(), "no such option");
    assert!(say(id, Vec::new(), None).await.is_err(), "nothing said");
    assert!(messages().await.is_empty());

    let first = say(id, vec![0], Some("after lunch")).await.unwrap().0;
    assert!(first.applied && first.sent);
    let item = &first.list.items[0];
    assert_eq!(item.note.as_deref(), Some("Yes \u{b7} after lunch"));
    assert!(item.undo_until.is_some_and(|at| at > chrono::Utc::now()));
    let second = say(id, vec![1], None).await.unwrap().0;
    assert!(!second.applied, "the first answer counts");
    assert_eq!(second.list.items[0].note.as_deref(), Some("Yes \u{b7} after lunch"));
    let [(status, body)] = &messages().await[..] else { panic!("one message") };
    assert_eq!(status, "pending");
    assert!(body.starts_with("Answer to \u{201c}Ship it?\u{201d}: Yes\n\nafter lunch"), "{body}");

    let back = undo(id).await;
    assert!(back.applied && !back.sent);
    assert!(back.list.items[0].status.is_open() && back.list.items[0].note.is_none());
    assert_eq!(messages().await[0].0, "cancelled");
    assert!(!undo(id).await.applied, "nothing to take back");

    let _ = say(id, vec![1], None).await.unwrap();
    sqlx::query(
        "UPDATE inbox_events SET status = 'claimed' WHERE status = 'pending' AND user_id = $1",
    )
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    let late = undo(id).await;
    assert!(!late.applied && late.sent, "it has gone to the agent");
    assert_eq!(late.list.items[0].note.as_deref(), Some("No"));
    assert!(late.list.items[0].undo_until.is_none());

    let count = messages().await.len();
    let last = ask("And now?").await;
    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    let kept = say(last, vec![0], None).await.unwrap().0;
    assert!(kept.applied && !kept.sent, "an archived session gets no message, the list keeps it");
    assert_eq!(messages().await.len(), count);
}

/// What is settled here counts as the person's own word, so only a person's
/// credential may: an agent can read the key of the machine it runs on.
#[tokio::test]
async fn only_a_person_answers_takes_back_or_ticks_for_the_user() {
    use crate::routes::user_action_answer::{answer, take_back};
    use axum::Extension;
    use axum::extract::{Path, State};
    use axum::response::IntoResponse;
    use cctui_proto::api::AnswerUserActionRequest;
    use cctui_server_kernel::auth::{AuthContext, KeyKind, Scope};

    let Some(pool) = test_pool("only_a_person_answers").await else { return };
    let state = crate::state::AppState::for_test(pool.clone());
    let sid = seed(&pool, "ua-person").await;
    let id = open_item(&pool, &sid).await;
    let owner: Uuid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    let machine = Uuid::new_v4();
    let kinds = [
        (Some(KeyKind::Machine), Some(machine)),
        (Some(KeyKind::Dispatcher), None),
        (Some(KeyKind::Worker), Some(machine)),
        (Some(KeyKind::Plugin("p".into())), None),
        (Some(KeyKind::Human), Some(machine)),
        (None, None),
    ];
    let status = async || -> String {
        sqlx::query_scalar("SELECT status FROM session_user_actions WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    for (kind, machine_id) in kinds {
        let named = format!("{kind:?}");
        let ctx = || {
            Extension(AuthContext {
                user_id: owner,
                key_id: Uuid::new_v4(),
                machine_id,
                scopes: [Scope::Read, Scope::Spawn].into(),
                expires_at: None,
            })
        };
        let kind = || kind.clone().map(Extension);
        let at = || Path((sid.clone(), id));
        let words = AnswerUserActionRequest { picks: Vec::new(), text: Some("yes".into()) };
        let tick = user_actions::UiTick { status: UserActionStatus::Done, note: None };
        let answers = [
            answer(State(state.clone()), ctx(), kind(), at(), axum::Json(words))
                .await
                .into_response(),
            take_back(State(state.clone()), ctx(), kind(), at()).await.into_response(),
            user_actions::ui_tick(State(state.clone()), ctx(), kind(), at(), axum::Json(tick))
                .await
                .into_response(),
        ];
        for refused in answers {
            assert_eq!(refused.status(), axum::http::StatusCode::FORBIDDEN, "{named}");
        }
        assert_eq!(status().await, "open", "{named}");
    }
}

type Person = (
    axum::extract::State<crate::state::AppState>,
    axum::Extension<cctui_server_kernel::auth::AuthContext>,
    Option<axum::Extension<cctui_server_kernel::auth::KeyKind>>,
    axum::extract::Path<(String, Uuid)>,
);

struct Answering {
    pool: sqlx::PgPool,
    state: crate::state::AppState,
    sid: String,
    owner: Uuid,
}

impl Answering {
    async fn new(name: &str) -> Option<Self> {
        let pool = test_pool(name).await?;
        let state = crate::state::AppState::for_test(pool.clone());
        let sid = seed(&pool, name).await;
        let owner = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap();
        Some(Self { pool, state, sid, owner })
    }

    async fn ask(&self, title: &str, blocking: bool) -> Uuid {
        use cctui_proto::api::{AddUserActionRequest, UserActionOption};
        let option = |label: &str| UserActionOption { label: label.into(), ..Default::default() };
        let req = AddUserActionRequest {
            title: title.into(),
            blocking,
            options: vec![option("Yes"), option("No")],
            ..Default::default()
        };
        user_actions::add(&self.state, &self.sid, &req).await.unwrap().added.unwrap()
    }

    fn person(&self, id: Uuid) -> Person {
        let axum::Extension(mut ctx) = a_person();
        ctx.user_id = self.owner;
        (
            axum::extract::State(self.state.clone()),
            axum::Extension(ctx),
            Some(axum::Extension(cctui_server_kernel::auth::KeyKind::Human)),
            axum::extract::Path((self.sid.clone(), id)),
        )
    }

    async fn answer(&self, id: Uuid, pick: usize) -> cctui_proto::api::UserActionAnswered {
        let (state, ctx, kind, at) = self.person(id);
        let req = cctui_proto::api::AnswerUserActionRequest { picks: vec![pick], text: None };
        crate::routes::user_action_answer::answer(state, ctx, kind, at, axum::Json(req))
            .await
            .unwrap()
            .0
    }

    async fn take_back(&self, id: Uuid) -> cctui_proto::api::UserActionAnswered {
        let (state, ctx, kind, at) = self.person(id);
        crate::routes::user_action_answer::take_back(state, ctx, kind, at).await.unwrap().0
    }

    /// Everything that is still to reach the agent.
    async fn on_its_way(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT e.body FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
              WHERE l.key = 'session:' || $1 AND e.status = 'pending' ORDER BY e.seq",
        )
        .bind(&self.sid)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn exec(&self, sql: &'static str) {
        sqlx::query(sql).bind(&self.sid).execute(&self.pool).await.unwrap();
    }

    /// What an inbox sweep would hand to the session now.
    async fn handed(&self) -> Vec<String> {
        use cctui_server_sessions::inbox::claim::{LaneFilter, claim_batch, claim_lanes};
        let lane: Uuid =
            sqlx::query_scalar("SELECT id FROM inbox_lanes WHERE key = 'session:' || $1")
                .bind(&self.sid)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        let only = LaneFilter { lane: Some(lane), machine: None };
        if claim_lanes(&self.pool, 10, only).await.unwrap().is_empty() {
            return Vec::new();
        }
        let batch = claim_batch(&self.pool, lane).await.unwrap();
        batch.into_iter().map(|e| e.body).collect()
    }
}

#[tokio::test]
async fn an_answer_to_a_blocking_question_is_told_once_and_can_be_taken_back() {
    let Some(f) = Answering::new("ua_blocking_answer").await else { return };
    let id = f.ask("Ship it?", true).await;
    assert!(f.answer(id, 0).await.applied);
    let told = f.on_its_way().await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("Answer to \u{201c}Ship it?\u{201d}: Yes"), "{told:?}");

    assert!(f.take_back(id).await.applied);
    assert!(f.on_its_way().await.is_empty(), "the agent hears nothing of it");

    assert!(f.answer(id, 1).await.applied);
    let told = f.on_its_way().await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("Answer to \u{201c}Ship it?\u{201d}: No"), "{told:?}");
}

/// The machine is out of reach for a while and the session goes on afterwards. An
/// answer given meanwhile waits for it, and is never typed into another question.
#[tokio::test]
async fn an_answer_waits_for_the_machine_and_for_any_other_question_that_is_open() {
    for (name, away) in [
        (
            "ua_daemon_lost",
            "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = 'daemon_lost' \
              WHERE id = $1",
        ),
        (
            "ua_machine_offline",
            "UPDATE sessions SET status = 'ended', ended_at = now(), \
                    end_reason = 'machine_offline' WHERE id = $1",
        ),
    ] {
        let Some(f) = Answering::new(name).await else { return };
        let id = f.ask("Ship it?", false).await;
        f.exec(away).await;
        let given = f.answer(id, 0).await;
        assert!(given.applied && given.sent, "it is not lost");
        f.exec(
            "UPDATE inbox_events SET not_before = now() - interval '1 second', \
                    next_attempt_at = now() - interval '1 second' \
              WHERE lane_id = (SELECT id FROM inbox_lanes WHERE key = 'session:' || $1)",
        )
        .await;
        assert!(f.handed().await.is_empty(), "nobody is there to take it");

        f.exec(
            "UPDATE sessions SET status = 'active', ended_at = NULL, end_reason = NULL, \
                    tempo = 'idle' WHERE id = $1",
        )
        .await;
        f.exec(
            "INSERT INTO open_prompts (session_id, kind, request_id, event) \
             VALUES ($1, 'question', '', '{}')",
        )
        .await;
        assert!(f.handed().await.is_empty(), "the session asks something else by now");
        assert_eq!(f.on_its_way().await.len(), 1, "it still waits");

        f.exec("DELETE FROM open_prompts WHERE session_id = $1").await;
        let handed = f.handed().await;
        assert_eq!(handed.len(), 1);
        assert!(
            handed[0].starts_with("Answer to \u{201c}Ship it?\u{201d}: Yes"),
            "it says which question it answers: {handed:?}"
        );
    }
}

#[tokio::test]
async fn an_answer_to_a_session_that_is_over_is_kept_and_sent_to_nobody() {
    let Some(f) = Answering::new("ua_session_over").await else { return };
    let id = f.ask("Ship it?", true).await;
    f.exec(
        "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = 'completed' \
          WHERE id = $1",
    )
    .await;
    let given = f.answer(id, 0).await;
    assert!(given.applied && !given.sent);
    assert!(f.on_its_way().await.is_empty());
}

/// A typed message goes into a running turn, and the page shows an answer as sent like one.
#[tokio::test]
async fn an_answer_reaches_an_agent_in_the_middle_of_its_turn() {
    let Some(f) = Answering::new("ua_answer_in_a_turn").await else { return };
    let id = f.ask("Ship it?", true).await;
    f.exec("UPDATE sessions SET tempo = 'active', agent_state = 'working' WHERE id = $1").await;
    assert!(f.answer(id, 0).await.applied);
    assert!(f.handed().await.is_empty(), "it can still be taken back");
    f.exec(
        "UPDATE inbox_events SET not_before = now() - interval '1 second', \
                next_attempt_at = now() - interval '1 second' WHERE lane_id = \
          (SELECT id FROM inbox_lanes WHERE key = 'session:' || $1)",
    )
    .await;
    let handed = f.handed().await;
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert!(handed[0].starts_with("Answer to \u{201c}Ship it?\u{201d}: Yes"), "{handed:?}");
    assert!(f.handed().await.is_empty(), "once");
}
