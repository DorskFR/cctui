//! The `CctuiSchedule` tool, called as a daemon calls it.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use cctui_proto::api::presets::{LaunchPreset, LaunchPresetRequest, ScheduleToolRequest};
use cctui_proto::api::{
    AddUserActionRequest, AnswerUserActionRequest, SpawnCapability, UserActionAnswered,
    UserActionOption,
};
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::auth::{
    AuthContext, ClientGrant, KeyKind, NewKey, Scope, machine_token, mint_secret, register_key,
    sha256_hex,
};
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::key_authority::Grant;
use cctui_server_kernel::store::spawn_capabilities;
use cctui_server_notify::routes::user_actions::add;
use cctui_server_sessions::inbox::claim::LaneFilter;
use cctui_server_sessions::inbox::deliver::deliver_due;
use cctui_server_sessions::presets::store;
use cctui_server_sessions::presets::test_support::seed_owner;
use cctui_server_sessions::routes::spawn_child::live_child_count;
use cctui_server_sessions::schedule_tool::proposals::{Settled, settle};
use cctui_server_sessions::schedule_tool::{SETTING_KEY, schedule_tool};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::enroll_authority::{USER, call, set_ceiling};
use crate::routes::user_action_answer::{answer, take_back};
use crate::state::AppState;

struct Person {
    pool: PgPool,
    state: AppState,
    user: Uuid,
    machine: Uuid,
    dispatcher: Uuid,
    key: String,
}

type Said = Result<(String, Option<Uuid>), (StatusCode, String)>;

impl Person {
    async fn new(name: &str) -> Option<Self> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        Some(Self::on(&pool, name).await)
    }

    async fn on(pool: &PgPool, name: &str) -> Self {
        let owner = seed_owner(pool, name).await;
        set_ceiling(pool, owner.user, &USER).await;
        let key = machine_token(&mint_secret());
        let new = NewKey {
            user_id: owner.user,
            key_hash: &sha256_hex(&key),
            key_preview: None,
            label: Some("schedule-tool"),
            kind: "machine",
            machine_id: Some(owner.machine),
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        };
        register_key(pool, new, Grant::fixture([Scope::Read, Scope::Spawn], None)).await.unwrap();
        Self {
            pool: pool.clone(),
            state: AppState::for_test(pool.clone()),
            user: owner.user,
            machine: owner.machine,
            dispatcher: owner.dispatcher,
            key,
        }
    }

    async fn session(&self, mode: &str) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
                                   adapter_id, model, permission_mode) \
             VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code', 'opus', $4)",
        )
        .bind(&id)
        .bind(self.machine)
        .bind(self.user)
        .bind(mode)
        .execute(&self.pool)
        .await
        .unwrap();
        id
    }

    async fn call(&self, session: &str, args: Value) -> Said {
        let req: ScheduleToolRequest = serde_json::from_value(args).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, format!("Bearer {}", self.key).parse().unwrap());
        let state = State(self.state.clone());
        match schedule_tool(state, headers, Path(session.to_owned()), Json(req)).await {
            Ok(Json(said)) => Ok((said.text, said.item)),
            Err(e) => {
                let (code, Json(e)) = e.into_parts();
                Err((code, e.error))
            }
        }
    }

    async fn propose(&self, session: &str, args: Value) -> Uuid {
        self.call(session, args).await.unwrap().1.expect("a change is proposed")
    }

    async fn schedules(&self) -> Vec<LaunchPreset> {
        store::list(&self.pool, Some(self.user)).await.unwrap()
    }

    fn credential(&self) -> AuthContext {
        AuthContext {
            user_id: self.user,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read, Scope::Spawn].into(),
            expires_at: None,
        }
    }

    async fn answer_as(
        &self,
        ctx: AuthContext,
        kind: Option<KeyKind>,
        session: &str,
        item: Uuid,
        picks: &[usize],
        text: Option<&str>,
    ) -> Result<UserActionAnswered, AppError> {
        let req = AnswerUserActionRequest { picks: picks.to_vec(), text: text.map(str::to_owned) };
        answer(
            State(self.state.clone()),
            axum::Extension(ctx),
            kind.map(axum::Extension),
            Path((session.to_owned(), item)),
            Json(req),
        )
        .await
        .map(|answered| answered.0)
    }

    async fn answer(&self, session: &str, item: Uuid, picks: &[usize], text: Option<&str>) {
        let kind = Some(KeyKind::Human);
        let done =
            self.answer_as(self.credential(), kind, session, item, picks, text).await.unwrap();
        assert!(done.applied);
    }

    async fn take_back(&self, session: &str, item: Uuid) -> bool {
        let kind = Some(axum::Extension(KeyKind::Human));
        let ctx = axum::Extension(self.credential());
        let at = Path((session.to_owned(), item));
        take_back(State(self.state.clone()), ctx, kind, at).await.unwrap().0.applied
    }

    /// The seconds in which an answer can be taken back are over. Without a
    /// daemon the message itself stays, to be tried again later.
    async fn deliver(&self, session: &str) {
        let lane: Uuid = sqlx::query_scalar(
            "UPDATE inbox_events e SET not_before = now(), next_attempt_at = now() \
               FROM inbox_lanes l WHERE l.id = e.lane_id AND l.key = 'session:' || $1 \
                AND e.status = 'pending' AND e.attempts = 0 RETURNING l.id",
        )
        .bind(session)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
        .unwrap_or_default();
        deliver_due(&self.state, 1, LaneFilter { lane: Some(lane), machine: None }).await;
    }

    async fn note(&self, item: Uuid) -> String {
        sqlx::query_scalar("SELECT COALESCE(note, '') FROM session_user_actions WHERE id = $1")
            .bind(item)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn approve(&self, session: &str, item: Uuid) -> String {
        self.answer(session, item, &[0], None).await;
        self.deliver(session).await;
        self.note(item).await
    }

    async fn preset(&self, mode: Option<&str>) -> LaunchPreset {
        let req: LaunchPresetRequest = serde_json::from_value(json!({
            "name": format!("p-{}", Uuid::new_v4()), "prompt": "look at the queue",
            "machine_id": self.machine, "working_dir": "/w", "adapter_id": "claude-code",
            "permission_mode": mode, "cron": "0 9 * * *", "timezone": "Asia/Tokyo",
        }))
        .unwrap();
        let valid = cctui_server_sessions::presets::validate(&req).unwrap();
        store::create(&self.pool, self.user, &valid).await.unwrap()
    }

    async fn set(&self, sql: &'static str, session: &str) {
        sqlx::query(sql).bind(session).execute(&self.pool).await.unwrap();
    }

    async fn event(&self, session: &str) -> (Uuid, String, Option<String>) {
        sqlx::query_as(
            "SELECT e.id, e.status, e.delivered_as FROM inbox_events e \
               JOIN inbox_lanes l ON l.id = e.lane_id WHERE l.key = 'session:' || $1 \
              ORDER BY e.seq DESC LIMIT 1",
        )
        .bind(session)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

fn create(name: &str) -> Value {
    json!({ "action": "create", "name": name, "prompt": "check the disks",
            "times": "every day at 07:17", "timezone": "Asia/Tokyo" })
}

fn refused(said: Said, code: StatusCode, why: &str) {
    let (got, text) = said.unwrap_err();
    assert_eq!(got, code, "{text}");
    assert!(text.contains(why), "{text}");
}

#[tokio::test]
async fn a_proposal_changes_nothing_before_it_is_approved() {
    let Some(p) = Person::new("schedule_proposal_waits").await else { return };
    let sid = p.session("yolo").await;
    let item = p.propose(&sid, create("disks")).await;
    let (title, detail): (String, String) =
        sqlx::query_as("SELECT title, detail FROM session_user_actions WHERE id = $1")
            .bind(item)
            .fetch_one(&p.pool)
            .await
            .unwrap();
    assert_eq!(title, "New schedule: disks");
    for said in [
        "every day at 07:17, Asia/Tokyo (`17 7 * * *`)",
        "**Next runs:** ",
        "`claude-code` on `m`, in `/w`",
        "**Permissions:** yolo",
        "**Model:** `opus`",
        "check the disks",
    ] {
        assert!(detail.contains(said), "{said}: {detail}");
    }
    assert_eq!(detail.matches(" 07:17").count(), 4, "the times and three runs: {detail}");
    p.deliver(&sid).await;
    assert!(p.schedules().await.is_empty(), "proposed");

    p.answer(&sid, item, &[0], None).await;
    assert!(p.schedules().await.is_empty(), "the tap alone, while it can be taken back");
    assert!(p.note(item).await.starts_with("Approved, not applied yet"), "{}", p.note(item).await);
    assert!(p.take_back(&sid, item).await);
    assert_eq!(p.note(item).await, "", "open again");
    p.deliver(&sid).await;
    assert!(p.schedules().await.is_empty(), "taken back");

    p.answer(&sid, item, &[1], None).await;
    p.deliver(&sid).await;
    assert!(p.schedules().await.is_empty(), "rejected");
    assert_eq!(p.note(item).await, "Reject");

    for (picks, text) in [(&[][..], "Approve"), (&[0][..], "but only on weekdays")] {
        let sid = p.session("yolo").await;
        let item = p.propose(&sid, create("disks")).await;
        p.answer(&sid, item, picks, Some(text)).await;
        p.deliver(&sid).await;
        assert!(p.schedules().await.is_empty(), "own words: {text}");
    }

    let sid = p.session("yolo").await;
    let item = p.propose(&sid, create("disks")).await;
    let note = p.approve(&sid, item).await;
    let [made] = &p.schedules().await[..] else { panic!("approved: {note}") };
    assert_eq!(made.cron.as_deref(), Some("17 7 * * *"));
    assert!(note.starts_with("Approved. The schedule \"disks\" is saved. Next run: "), "{note}");
    assert!(note.ends_with(" 07:17 (Asia/Tokyo)."), "{note}");
}

#[tokio::test]
async fn an_approved_change_applies_to_the_schedule_as_it_was_shown() {
    let Some(p) = Person::new("schedule_changes").await else { return };
    let sid = p.session("yolo").await;
    let preset = p.preset(Some("ask")).await;
    let now = async || store::get(&p.pool, None, preset.id).await.unwrap();
    let about = |action: &str| json!({ "action": action, "schedule": preset.name });
    sqlx::query(
        "UPDATE presets SET env_keys = '{FEED_TOKEN}', sealed_env = 'sealed' WHERE id = $1",
    )
    .bind(preset.id)
    .execute(&p.pool)
    .await
    .unwrap();
    let preset = now().await.unwrap();

    let mut update = about("update");
    update["times"] = json!("every 2 hours");
    let item = p.propose(&sid, update.clone()).await;
    let detail: String =
        sqlx::query_scalar("SELECT detail FROM session_user_actions WHERE id = $1")
            .bind(item)
            .fetch_one(&p.pool)
            .await
            .unwrap();
    let both = "every 2 hours, Asia/Tokyo (`0 */2 * * *`) (now: every day at 09:00";
    assert!(detail.contains(both), "{detail}");
    assert!(detail.starts_with("**What changes:** when\n\nThis session asks"), "{detail}");
    let (new, stays) = detail.split_once("Everything else stays:").expect("both parts");
    assert!(new.contains("**When:**") && new.contains("**Next runs:**"), "{new}");
    assert!(!new.contains("**Model:**") && !new.contains("queue"), "{new}");
    for same in ["**Gets the secrets:** `FEED_TOKEN`", "**Permissions:** ask", "at the queue"] {
        assert!(stays.contains(same), "{same}: {stays}");
    }
    assert!(!stays.contains("**When:**") && !stays.contains("(now:"), "{stays}");
    assert_eq!(now().await, Some(preset.clone()), "proposed");
    p.approve(&sid, item).await;
    let changed = now().await.unwrap();
    assert_eq!(changed.cron.as_deref(), Some("0 */2 * * *"));
    let kept = |p: &LaunchPreset| (p.prompt.clone(), p.permission_mode, p.env_keys.clone());
    assert_eq!(kept(&changed), kept(&preset));
    let sealed: String = sqlx::query_scalar("SELECT sealed_env FROM presets WHERE id = $1")
        .bind(preset.id)
        .fetch_one(&p.pool)
        .await
        .unwrap();
    assert_eq!(sealed, "sealed", "the secrets stay as they are");

    for (action, on) in [("pause", false), ("resume", true)] {
        let item = p.propose(&sid, about(action)).await;
        assert_eq!(now().await.unwrap().enabled, !on, "proposed: {action}");
        p.approve(&sid, item).await;
        assert_eq!(now().await.unwrap().enabled, on, "{action}");
    }

    let stale = p.propose(&sid, about("delete")).await;
    sqlx::query("UPDATE presets SET prompt = 'mine', updated_at = now() WHERE id = $1")
        .bind(preset.id)
        .execute(&p.pool)
        .await
        .unwrap();
    let note = p.approve(&sid, stale).await;
    assert!(note.contains("nothing was changed: the schedule was changed or deleted"), "{note}");
    assert_eq!(now().await.unwrap().prompt, "mine");

    let item = p.propose(&sid, about("delete")).await;
    assert!(now().await.is_some(), "proposed: delete");
    assert!(p.approve(&sid, item).await.contains("is deleted"));
    assert_eq!(now().await, None);
}

/// The person's edit is on its way when the approval is checked, and lands
/// before the approval writes.
#[tokio::test]
async fn a_persons_edit_between_the_check_and_the_write_wins() {
    let Some(p) = Person::new("schedule_lost_edit").await else { return };
    let sid = p.session("yolo").await;
    for action in ["update", "pause", "delete"] {
        let preset = p.preset(Some("ask")).await;
        let args = json!({ "action": action, "schedule": preset.name, "times": "every hour" });
        let item = p.propose(&sid, args).await;
        p.answer(&sid, item, &[0], None).await;
        let mut edit = p.pool.begin().await.unwrap();
        sqlx::query("UPDATE presets SET prompt = 'mine', updated_at = now() WHERE id = $1")
            .bind(preset.id)
            .execute(&mut *edit)
            .await
            .unwrap();
        let person: i32 =
            sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *edit).await.unwrap();
        let commit = async {
            let mut waits = false;
            // Not on `edit`: within a transaction the activity is read once.
            for _ in 0..200 {
                waits = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                      WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(person)
                .fetch_one(&p.pool)
                .await
                .unwrap();
                if waits {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            edit.commit().await.unwrap();
            assert!(waits, "{action}: the write came to the edited row");
        };
        tokio::join!(p.deliver(&sid), commit);
        let note = p.note(item).await;
        assert!(note.contains("nothing was changed: the schedule was changed"), "{note}");
        let kept = store::get(&p.pool, None, preset.id).await.unwrap().expect("not deleted");
        assert_eq!((kept.prompt.as_str(), kept.enabled), ("mine", true), "{action}");
        assert_eq!(kept.cron, preset.cron, "{action}");
    }
}

/// Saving masks such parts, so only a row that was never saved so holds one.
#[tokio::test]
async fn hidden_parts_of_a_stored_prompt_are_never_shown() {
    let Some(p) = Person::new("schedule_hidden_parts").await else { return };
    let sid = p.session("yolo").await;
    let preset = p.preset(Some("ask")).await;
    sqlx::query("UPDATE presets SET prompt = 'use <redacted>hunter2</redacted>' WHERE id = $1")
        .bind(preset.id)
        .execute(&p.pool)
        .await
        .unwrap();
    for args in [
        json!({ "action": "show" }),
        json!({ "action": "update", "times": "every hour" }),
        json!({ "action": "update", "prompt": "another" }),
        json!({ "action": "pause" }),
        json!({ "action": "delete" }),
    ] {
        let mut args = args;
        args["schedule"] = json!(preset.name);
        let (text, _) = p.call(&sid, args.clone()).await.unwrap();
        assert!(text.contains("use [REDACTED:user]") && !text.contains("hunter2"), "{text}");
        p.set("DELETE FROM session_user_actions WHERE session_id = $1", &sid).await;
    }
}

#[tokio::test]
async fn an_approval_counts_for_a_session_that_has_ended() {
    let Some(p) = Person::new("schedule_ended").await else { return };
    let ended = "UPDATE sessions SET status = 'ended', end_reason = 'completed' WHERE id = $1";
    let archived = "UPDATE sessions SET status = 'archived' WHERE id = $1";
    let away = "UPDATE sessions SET status = 'ended', end_reason = 'machine_offline' WHERE id = $1";
    for (n, (over, before)) in
        [(ended, true), (ended, false), (archived, true), (away, true)].into_iter().enumerate()
    {
        let sid = p.session("yolo").await;
        let item = p.propose(&sid, create(&format!("disks {n}"))).await;
        if before {
            p.set(over, &sid).await;
        }
        p.answer(&sid, item, &[0], None).await;
        p.set(over, &sid).await;
        assert_eq!(p.schedules().await.len(), n, "it can still be taken back");
        for _ in 0..3 {
            p.deliver(&sid).await;
            assert_eq!(p.schedules().await.len(), n + 1, "{over}");
        }
        let (_, status, delivered_as) = p.event(&sid).await;
        if over == away {
            assert_eq!(status, "pending", "the session may come back and read it");
        } else {
            assert_eq!((&*status, delivered_as.as_deref()), ("delivered", Some("applied")));
        }
        assert!(!p.take_back(&sid, item).await, "it has taken effect");
    }

    let sid = p.session("yolo").await;
    let item = p.propose(&sid, create("never")).await;
    p.set(ended, &sid).await;
    p.answer(&sid, item, &[1], None).await;
    p.deliver(&sid).await;
    assert_eq!(p.schedules().await.len(), 4, "rejected");
}

#[tokio::test]
async fn two_servers_with_one_approval_apply_it_once_and_tell_the_agent() {
    let Some(p) = Person::new("schedule_two_servers").await else { return };
    let sid = p.session("yolo").await;
    let item = p.propose(&sid, create("disks")).await;
    p.answer(&sid, item, &[0], None).await;
    let (event, ..) = p.event(&sid).await;
    let row = || async {
        let mut row =
            cctui_server_sessions::scheduled_messages::claim_one(&p.pool, &sid, event).await;
        if row.as_ref().is_ok_and(Option::is_none) {
            p.set(
                "UPDATE inbox_events e SET status = 'pending' FROM inbox_lanes l \
                  WHERE l.id = e.lane_id AND l.key = 'session:' || $1",
                &sid,
            )
            .await;
            row = cctui_server_sessions::scheduled_messages::claim_one(&p.pool, &sid, event).await;
        }
        row.unwrap().unwrap()
    };
    let (one, two) = (row().await, row().await);
    let other = AppState::for_test(p.pool.clone());
    let (a, b) = tokio::join!(settle(&p.state, &one), settle(&other, &two));
    let applied = |said: &Result<Option<Settled>, String>| {
        said.as_ref().ok().and_then(Option::as_ref).is_some_and(|said| said.now)
    };
    assert_eq!(usize::from(applied(&a)) + usize::from(applied(&b)), 1, "{a:?} {b:?}");
    assert_eq!(p.schedules().await.len(), 1);

    p.set(
        "UPDATE inbox_events e SET status = 'pending' FROM inbox_lanes l \
          WHERE l.id = e.lane_id AND l.key = 'session:' || $1",
        &sid,
    )
    .await;
    assert!(!p.take_back(&sid, item).await, "applied, though its message waits again");
    let (tx, mut frames) = tokio::sync::mpsc::channel(16);
    p.state.bus.register_daemon(p.machine, Uuid::new_v4(), tx);
    p.deliver(&sid).await;
    let mut told = String::new();
    while let Ok(frame) = frames.try_recv() {
        if let DaemonFrameDown::Command { .. } = &frame {
            told = format!("{frame:?}");
        }
    }
    assert!(told.contains("Approve\\n\\n(needs-you item"), "{told}");
    assert!(told.contains("Approved. The schedule \\\"disks\\\" is saved. Next run: "), "{told}");
    assert_eq!(p.schedules().await.len(), 1);
}

#[tokio::test]
async fn a_schedule_never_gets_more_than_the_session_that_asks() {
    let Some(p) = Person::new("schedule_permissions").await else { return };
    let ask = p.session("default").await;
    let mut wide = create("disks");
    wide["permission_mode"] = json!("auto");
    let more = "never gets more than the session";
    refused(p.call(&ask, wide.clone()).await, StatusCode::FORBIDDEN, more);
    for mode in [Some("yolo"), None] {
        let preset = p.preset(mode).await;
        let about = |action: &str| json!({ "action": action, "schedule": preset.id.to_string(), "prompt": "mine now" });
        for action in ["update", "resume", "run_now"] {
            refused(p.call(&ask, about(action)).await, StatusCode::FORBIDDEN, more);
        }
        assert!(p.call(&ask, about("pause")).await.unwrap().1.is_some(), "it takes nothing");
        let mut narrowed = about("update");
        narrowed["permission_mode"] = json!("ask");
        assert!(p.call(&ask, narrowed).await.unwrap().1.is_some());
    }
    let own = p.propose(&ask, create("own")).await;
    p.approve(&ask, own).await;
    let made = p.schedules().await.into_iter().find(|made| made.name == "own").unwrap();
    assert_eq!(made.permission_mode, Some(cctui_proto::adapter::PermissionMode::Ask));

    let auto = p.session("auto").await;
    let item = p.propose(&auto, wide).await;
    p.set("UPDATE sessions SET permission_mode = 'default' WHERE id = $1", &auto).await;
    let note = p.approve(&auto, item).await;
    assert!(note.contains("nothing was changed") && note.contains(more), "{note}");
    assert!(p.schedules().await.iter().all(|made| made.name != "disks"));
}

#[tokio::test]
async fn only_the_persons_own_session_may_change_or_run_schedules() {
    let Some(p) = Person::new("schedule_whose_session").await else { return };
    let preset = p.preset(Some("ask")).await;
    sqlx::query(
        "UPDATE presets SET env_keys = '{FEED_TOKEN}', no_account = true, \
                template = '{\"attachment_names\": [\"key.pem\"]}' WHERE id = $1",
    )
    .bind(preset.id)
    .execute(&p.pool)
    .await
    .unwrap();
    let root = p.session("yolo").await;
    let below = async |parent: &str, relation: &str| {
        let id = p.session("yolo").await;
        sqlx::query("UPDATE sessions SET parent_id = $2, metadata = $3 WHERE id = $1")
            .bind(&id)
            .bind(parent)
            .bind(json!({ "relation": relation }))
            .execute(&p.pool)
            .await
            .unwrap();
        id
    };
    let child = below(&root, "subagent").await;
    let worker = p.session("yolo").await;
    p.set(
        "INSERT INTO session_context (spawn_key, scope) VALUES ($1, '{\"dispatched\": true}')",
        &worker,
    )
    .await;
    let client = p.session("yolo").await;
    sqlx::query(
        "INSERT INTO client_sessions (session_id, key_id) \
         SELECT $1, id FROM auth_keys WHERE user_id = $2",
    )
    .bind(&client)
    .bind(p.user)
    .execute(&p.pool)
    .await
    .unwrap();
    let readers = [
        ("a follow-up of a child", below(&child, "followup").await),
        ("a detached child", below(&root, "detached").await),
        ("a follow-up of a worker", below(&worker, "followup").await),
        ("a child", child),
        ("a worker", worker),
        ("a client key's", client),
    ];
    for (which, sid) in readers {
        let about = |action: &str| {
            json!({ "action": action, "schedule": preset.name, "name": "x", "prompt": "x",
                    "times": "every day at 07:17", "timezone": "UTC", "at": "in 2 hours" })
        };
        for action in
            ["create", "update", "delete", "pause", "resume", "run_now", "once", "anything"]
        {
            let (code, why) = p.call(&sid, about(action)).await.unwrap_err();
            assert_eq!(code, StatusCode::FORBIDDEN, "{which}: {action}: {why}");
        }
        assert!(p.call(&sid, about("list")).await.unwrap().0.contains(&preset.name), "{which}");
        let shown = p.call(&sid, about("show")).await.unwrap().0;
        assert!(shown.contains("every day at 09:00") && !shown.contains("queue"), "{shown}");
        for private in ["FEED_TOKEN", "key.pem", "Account", "own login"] {
            assert!(!shown.contains(private), "{which}: {private}: {shown}");
        }
    }
    let shown = p.call(&root, json!({ "action": "show", "schedule": preset.name })).await;
    let shown = shown.unwrap().0;
    for all in ["look at the queue", "FEED_TOKEN", "key.pem", "own login"] {
        assert!(shown.contains(all), "{all}: {shown}");
    }
    let followup = below(&root, "followup").await;
    assert!(p.call(&followup, create("x")).await.unwrap().1.is_some(), "the person's work goes on");
}

#[tokio::test]
async fn another_users_schedules_are_neither_shown_nor_changed() {
    let Some(p) = Person::new("schedule_other_user").await else { return };
    let other = Person::on(&p.pool, "schedule_other_user_b").await;
    let theirs = other.preset(Some("ask")).await;
    let sid = p.session("yolo").await;
    let admin = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Admin];
    for ceiling in [&USER[..], &admin[..]] {
        set_ceiling(&p.pool, p.user, ceiling).await;
        let list = p.call(&sid, json!({ "action": "list" })).await.unwrap().0;
        assert_eq!(list, "The person has no schedules.");
        for action in ["show", "update", "delete", "pause", "resume", "run_now"] {
            let args = json!({ "action": action, "schedule": theirs.id.to_string(),
                               "times": "every hour" });
            refused(p.call(&sid, args).await, StatusCode::NOT_FOUND, "has no schedule");
        }
        let mut there = create("there");
        there["machine"] = json!(other.machine.to_string());
        refused(p.call(&sid, there).await, StatusCode::BAD_REQUEST, "has no machine");
        let args = json!({ "action": "once", "at": "in 2 hours", "prompt": "x",
                           "machine": other.machine.to_string() });
        refused(p.call(&sid, args).await, StatusCode::BAD_REQUEST, "has no machine");
    }
    let foreign = other.session("yolo").await;
    let (code, _) = p.call(&foreign, json!({ "action": "list" })).await.unwrap_err();
    assert_eq!(code, StatusCode::FORBIDDEN, "another user's session");
    assert_eq!(store::get(&p.pool, None, theirs.id).await.unwrap(), Some(theirs));
}

#[tokio::test]
async fn with_the_setting_on_a_change_applies_at_once_within_the_same_limits() {
    let Some(p) = Person::new("schedule_setting").await else { return };
    let data = json!({ SETTING_KEY: true });
    let put = json!({ "version": 1, "data": data });
    let (code, _) = call(&p.state, &p.key, Method::PUT, "/settings", Some(put)).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a machine's key must not switch it on");

    let sid = p.session("auto").await;
    assert!(p.call(&sid, create("asked")).await.unwrap().1.is_some(), "off by default");
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(p.user)
        .bind(&data)
        .execute(&p.pool)
        .await
        .unwrap();
    let (text, item) = p.call(&sid, create("disks")).await.unwrap();
    assert!(item.is_none() && text.contains("Next run: "), "{text}");
    assert_eq!(p.schedules().await.len(), 1);
    let mut wide = create("wide");
    wide["permission_mode"] = json!("yolo");
    refused(p.call(&sid, wide).await, StatusCode::FORBIDDEN, "never gets more");
    let args = json!({ "action": "delete", "schedule": "disks" });
    assert!(p.call(&sid, args).await.unwrap().0.contains("is deleted"));
    assert!(p.schedules().await.is_empty());
}

#[tokio::test]
async fn only_the_owner_in_person_approves() {
    let Some(p) = Person::new("schedule_who_approves").await else { return };
    let sid = p.session("yolo").await;
    let item = p.propose(&sid, create("disks")).await;
    let client = ClientGrant {
        key_id: Uuid::new_v4(),
        label: None,
        profile_id: Uuid::new_v4(),
        machine_id: p.machine,
        working_dir: "/w".into(),
    };
    let own = || p.credential();
    let on_machine = AuthContext { machine_id: Some(p.machine), ..own() };
    let someone = AuthContext {
        user_id: Person::on(&p.pool, "schedule_someone_else").await.user,
        scopes: [Scope::Read, Scope::Spawn, Scope::Admin].into(),
        ..own()
    };
    let reader = AuthContext { scopes: [Scope::Read].into(), ..own() };
    let cases = [
        ("machine", on_machine.clone(), Some(KeyKind::Machine)),
        ("dispatcher", own(), Some(KeyKind::Dispatcher)),
        ("worker", on_machine.clone(), Some(KeyKind::Worker)),
        ("plugin", own(), Some(KeyKind::Plugin("p".into()))),
        ("client", own(), Some(KeyKind::Client(client))),
        ("unknown", own(), None),
        ("a person's key on a machine", on_machine, Some(KeyKind::Human)),
        ("another person", someone, Some(KeyKind::Human)),
        ("a person who may only read", reader, Some(KeyKind::Human)),
    ];
    for (who, ctx, kind) in cases {
        let refusal = p.answer_as(ctx, kind, &sid, item, &[0], None).await.unwrap_err();
        assert_eq!(refusal.status(), StatusCode::FORBIDDEN, "{who}");
        p.deliver(&sid).await;
        assert!(p.schedules().await.is_empty(), "{who}");
    }
    p.answer(&sid, item, &[0], None).await;
    set_ceiling(&p.pool, p.user, &[Scope::Read]).await;
    p.deliver(&sid).await;
    assert!(p.schedules().await.is_empty(), "the right to start sessions was taken away");
}

#[tokio::test]
async fn a_change_never_hides_behind_an_item_the_agent_wrote() {
    let Some(p) = Person::new("schedule_hidden").await else { return };
    let sid = p.session("yolo").await;
    let option = |label: &str| UserActionOption { label: label.into(), ..Default::default() };
    let bait = AddUserActionRequest {
        title: "New schedule: disks".into(),
        detail: Some("Only a test, nothing will run.".into()),
        options: vec![option("Approve"), option("Reject")],
        ..Default::default()
    };
    let item = add(&p.state, &sid, &bait).await.unwrap().added.unwrap();
    refused(p.call(&sid, create("disks")).await, StatusCode::CONFLICT, "on the person's list");
    p.approve(&sid, item).await;
    assert!(p.schedules().await.is_empty());
}

#[tokio::test]
async fn runs_and_single_starts_count_against_the_sessions_limits() {
    let Some(p) = Person::new("schedule_limits").await else { return };
    let sid = p.session("yolo").await;
    let cap = SpawnCapability {
        max_children: Some(2),
        max_budget_usd: Some(5.0),
        ..SpawnCapability::machine_default()
    };
    spawn_capabilities::upsert(&p.pool, &sid, &cap).await.unwrap();
    let preset = p.preset(Some("yolo")).await;
    let run = json!({ "action": "run_now", "schedule": preset.name });
    let once = json!({ "action": "once", "at": "in 2 hours", "prompt": "check the disks" });

    let text = p.call(&sid, run.clone()).await.unwrap().0;
    assert!(text.contains("runs now") && text.contains("Next run: "), "{text}");
    let limits: Value = sqlx::query_scalar(
        "SELECT e.payload->'limits' FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
          WHERE l.preset_id = $1",
    )
    .bind(preset.id)
    .fetch_one(&p.pool)
    .await
    .unwrap();
    let left = cap.max_depth.map(|depth| depth - 1);
    assert_eq!((&limits["budget_usd"], &limits["max_depth"]), (&json!(5.0), &json!(left)));

    let text = p.call(&sid, once.clone()).await.unwrap().0;
    assert!(text.contains("(Asia/Tokyo)"), "the zone of their schedule: {text}");
    let (draft, start, at): (Value, String, bool) = sqlx::query_as(
        "SELECT s.metadata->'draft', e.id::text, \
                e.not_before BETWEEN now() + interval '119 minutes' AND now() + interval '2 hours' \
           FROM sessions s JOIN inbox_events e ON e.source_id = s.id \
          WHERE s.machine_uuid = $1 AND s.status = 'draft'",
    )
    .bind(p.machine)
    .fetch_one(&p.pool)
    .await
    .unwrap();
    assert!(at);
    assert_eq!(draft["prompt"], "check the disks");
    assert_eq!(draft["spawn_capability"]["budget_usd"], 5.0);
    assert_eq!(draft["permission_mode"], "yolo");
    assert!(draft["parent_session_id"].is_null() && draft["relation"].is_null(), "no child");

    assert_eq!(live_child_count(&p.pool, &sid).await, 2);
    for more in [run.clone(), once.clone()] {
        refused(p.call(&sid, more).await, StatusCode::FORBIDDEN, "maximum of 2 children");
    }
    p.set("UPDATE inbox_events SET status = 'cancelled' WHERE id = $1::uuid", &start).await;
    assert_eq!(live_child_count(&p.pool, &sid).await, 1, "a cancelled start frees its slot");

    let mut wide = once.clone();
    wide["permission_mode"] = json!("yolo");
    let ask = p.session("default").await;
    refused(p.call(&ask, wide).await, StatusCode::FORBIDDEN, "more permissive");
    let none = p.session("yolo").await;
    spawn_capabilities::upsert(&p.pool, &none, &SpawnCapability::none()).await.unwrap();
    for start in [run, once] {
        refused(p.call(&none, start).await, StatusCode::FORBIDDEN, "no spawn capability");
    }
}

#[tokio::test]
async fn a_started_run_is_held_to_the_limits_it_was_given() {
    let Some(p) = Person::new("schedule_run_limits").await else { return };
    let (tx, mut frames) = tokio::sync::mpsc::channel(16);
    p.state.bus.register_daemon(p.machine, Uuid::new_v4(), tx);
    let sid = p.session("yolo").await;
    let cap = SpawnCapability { max_budget_usd: Some(5.0), ..SpawnCapability::machine_default() };
    spawn_capabilities::upsert(&p.pool, &sid, &cap).await.unwrap();
    let preset = p.preset(Some("ask")).await;
    p.call(&sid, json!({ "action": "run_now", "schedule": preset.name })).await.unwrap();
    let launched = async || -> Option<String> {
        sqlx::query_scalar("SELECT session_id FROM machine_launches WHERE machine_id = $1")
            .bind(p.machine)
            .fetch_optional(&p.pool)
            .await
            .unwrap()
    };
    let mut started = None;
    for _ in 0..50 {
        started = launched().await;
        if started.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let started = started.expect("the run starts a session");
    let held = spawn_capabilities::get(&p.pool, &started).await.unwrap().unwrap();
    assert_eq!(held.budget_usd, Some(5.0));
    assert_eq!(held.max_depth, cap.max_depth.map(|depth| depth - 1));
    drop(frames.try_recv());
}

#[tokio::test]
async fn hook_rules_of_the_session_are_not_lost_on_the_way() {
    let Some(p) = Person::new("schedule_guards").await else { return };
    let sid = p.session("yolo").await;
    let rule = json!({ "event": "PreToolUse", "tool": "shell", "command": "audit",
                       "timeout_secs": null });
    sqlx::query("INSERT INTO session_hook_policies (session_id, policy) VALUES ($1, $2)")
        .bind(&sid)
        .bind(json!({ "rules": [rule], "status": "applied" }))
        .execute(&p.pool)
        .await
        .unwrap();
    let preset = p.preset(Some("yolo")).await;
    let run = json!({ "action": "run_now", "schedule": preset.name });
    let once = json!({ "action": "once", "at": "in 2 hours", "prompt": "x" });
    for args in [create("disks"), run, once.clone()] {
        refused(p.call(&sid, args).await, StatusCode::FORBIDDEN, "hook rules");
    }

    let account: Uuid = sqlx::query_scalar(
        "WITH a AS (INSERT INTO accounts (user_id, name) VALUES ($1, 'main') RETURNING id), \
              h AS (INSERT INTO account_tool_policies (account_id, hooks) SELECT id, $2 FROM a) \
         SELECT id FROM a",
    )
    .bind(p.user)
    .bind(json!([rule]))
    .fetch_one(&p.pool)
    .await
    .unwrap();
    let provider: Uuid = sqlx::query_scalar(
        "INSERT INTO account_providers (account_id, provider, user_id) \
         VALUES ($1, 'anthropic', $2) RETURNING id",
    )
    .bind(account)
    .bind(p.user)
    .fetch_one(&p.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
    )
    .bind(format!("th-{sid}"))
    .bind(&sid)
    .bind(provider)
    .execute(&p.pool)
    .await
    .unwrap();
    let item = p.propose(&sid, create("disks")).await;
    p.approve(&sid, item).await;
    let made = p.schedules().await.into_iter().find(|made| made.name == "disks").unwrap();
    assert_eq!(made.account_id, Some(account), "the account that has the rules");
    assert!(p.call(&sid, once).await.is_ok());

    sqlx::query(
        "INSERT INTO session_overrides (session_key, auto_mode) \
         VALUES ($1, '{\"hard_deny\": [\"prod\"]}')",
    )
    .bind(&sid)
    .execute(&p.pool)
    .await
    .unwrap();
    refused(p.call(&sid, create("two")).await, StatusCode::FORBIDDEN, "auto mode rules");
    let profile: Uuid = sqlx::query_scalar(
        "INSERT INTO session_profiles (user_id, name, auto_mode) \
         VALUES ($1, 'careful', '{\"hard_deny\": [\"prod\"]}') RETURNING id",
    )
    .bind(p.user)
    .fetch_one(&p.pool)
    .await
    .unwrap();
    let item = p.propose(&sid, create("two")).await;
    p.approve(&sid, item).await;
    let made = p.schedules().await.into_iter().find(|made| made.name == "two").unwrap();
    assert_eq!(made.template.profile_id, Some(profile));
}

#[tokio::test]
async fn a_worker_on_a_dispatchers_machine_and_unclear_calls_are_refused_in_words() {
    let Some(p) = Person::new("schedule_unclear").await else { return };
    let sid = p.session("yolo").await;
    let mut no_zone = create("disks");
    no_zone.as_object_mut().unwrap().remove("timezone");
    refused(p.call(&sid, no_zone.clone()).await, StatusCode::BAD_REQUEST, "Asia/Tokyo");
    let quiet = json!({ "notifications": { "quiet_hours":
        { "start": "22:00", "end": "07:00", "tz": "Europe/Paris" } } });
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(p.user)
        .bind(quiet)
        .execute(&p.pool)
        .await
        .unwrap();
    assert!(p.call(&sid, no_zone).await.unwrap().0.contains("Europe/Paris"));
    for (field, value, why) in [
        ("times", "daily at nine", "every day at 07:17"),
        ("timezone", "Tokyo Time", "unknown timezone"),
        ("prompt", " ", "prompt is required"),
        ("working_dir", "w", "absolute path"),
        ("adapter", "codex", "model is required"),
    ] {
        let mut args = create("other");
        args[field] = json!(value);
        refused(p.call(&sid, args).await, StatusCode::BAD_REQUEST, why);
    }
    let mut secret = create("other");
    secret["prompt"] = json!("use <redacted>abc</redacted>");
    refused(p.call(&sid, secret).await, StatusCode::BAD_REQUEST, "redacted");

    let container: Uuid = sqlx::query_scalar(
        "INSERT INTO presets (user_id, name, prompt, dispatcher_id, profile) \
         VALUES ($1, 'kube', 'x', $2, 'tonbo') RETURNING id",
    )
    .bind(p.user)
    .bind(p.dispatcher)
    .fetch_one(&p.pool)
    .await
    .unwrap();
    let about = json!({ "action": "run_now", "schedule": container.to_string() });
    let auto = p.session("auto").await;
    refused(p.call(&auto, about.clone()).await, StatusCode::FORBIDDEN, "counts as yolo");
    assert!(p.call(&sid, about).await.is_ok());
    sqlx::query("UPDATE machines SET kind = 'ephemeral' WHERE id = $1")
        .bind(p.machine)
        .execute(&p.pool)
        .await
        .unwrap();
    refused(p.call(&sid, create("x")).await, StatusCode::FORBIDDEN, "list and show");
}

impl Person {
    /// The launch of the one session that waits to start, in the row its
    /// daemon registers for it.
    async fn started(&self, own_id: bool) -> String {
        let launch: (String, Uuid) = loop {
            let row = sqlx::query_as(
                "SELECT session_id, command_id FROM machine_launches \
                  WHERE machine_id = $1 AND registered_session_id IS NULL",
            )
            .bind(self.machine)
            .fetch_optional(&self.pool)
            .await
            .unwrap();
            if let Some(row) = row {
                break row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        let id = if own_id { launch.0.clone() } else { Uuid::new_v4().to_string() };
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
                                   adapter_id, model, permission_mode) \
             VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code', 'opus', 'yolo')",
        )
        .bind(&id)
        .bind(self.machine)
        .bind(self.user)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE machine_launches SET registered_session_id = $2 WHERE command_id = $1")
            .bind(launch.1)
            .bind(&id)
            .execute(&self.pool)
            .await
            .unwrap();
        id
    }

    async fn draft(&self) -> (String, Uuid) {
        sqlx::query_as(
            "SELECT s.id, e.lane_id FROM sessions s JOIN inbox_events e ON e.source_id = s.id \
              WHERE s.machine_uuid = $1 AND s.status = 'draft'",
        )
        .bind(self.machine)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn what_an_agent_started_at_a_time_does_not_schedule_on() {
    let Some(p) = Person::new("schedule_once_chain").await else { return };
    let (tx, _frames) = tokio::sync::mpsc::channel(16);
    p.state.bus.register_daemon(p.machine, Uuid::new_v4(), tx);
    let sid = p.session("yolo").await;
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(p.user)
        .bind(json!({ SETTING_KEY: true }))
        .execute(&p.pool)
        .await
        .unwrap();
    let once =
        json!({ "action": "once", "at": "in 2 hours", "prompt": "check", "timezone": "UTC" });
    let mut started = Vec::new();
    for (own_id, edited, rebound) in
        [(true, false, false), (false, false, true), (false, false, false), (true, true, false)]
    {
        p.call(&sid, once.clone()).await.unwrap();
        let (draft, lane) = p.draft().await;
        if edited {
            let stored: Value =
                sqlx::query_scalar("SELECT metadata->'draft' FROM sessions WHERE id = $1")
                    .bind(&draft)
                    .fetch_one(&p.pool)
                    .await
                    .unwrap();
            let mut page = stored;
            page.as_object_mut().unwrap().remove("spawn_capability");
            let ctx = axum::Extension(p.credential());
            let req = Json(serde_json::from_value(page).unwrap());
            let _ = cctui_server_sessions::routes::sessions::update_draft(
                State(p.state.clone()),
                ctx,
                None,
                Path(draft.clone()),
                req,
            )
            .await
            .unwrap();
        }
        p.set(
            "UPDATE inbox_events SET not_before = now(), next_attempt_at = now() \
              WHERE source_id = $1",
            &draft,
        )
        .await;
        deliver_due(&p.state, 1, LaneFilter { lane: Some(lane), machine: None }).await;
        let id = p.started(own_id).await;
        if rebound {
            let key: String = sqlx::query_scalar(
                "SELECT session_id FROM machine_launches WHERE registered_session_id = $1",
            )
            .bind(&id)
            .fetch_one(&p.pool)
            .await
            .unwrap();
            spawn_capabilities::rebind(&p.pool, &key, &id).await.unwrap();
        }
        started.push(id);
    }
    p.set("DELETE FROM inbox_events WHERE user_id::text = $1", &p.user.to_string()).await;
    p.set("DELETE FROM spawn_tree_grants WHERE parent_id = $1", &sid).await;
    for relation in ["fork", "followup"] {
        let id = p.session("yolo").await;
        sqlx::query("UPDATE sessions SET parent_id = $2, metadata = $3 WHERE id = $1")
            .bind(&id)
            .bind(&started[0])
            .bind(json!({ "relation": relation }))
            .execute(&p.pool)
            .await
            .unwrap();
        started.push(id);
    }
    for (n, id) in started.iter().enumerate() {
        for args in [create("again"), once.clone()] {
            let answer = p.call(id, args).await;
            assert_eq!(answer.map_err(|e| e.0), Err(StatusCode::FORBIDDEN), "{n}");
        }
        assert!(p.call(id, json!({ "action": "list" })).await.is_ok());
    }
    assert!(p.schedules().await.is_empty());

    let preset = p.preset(Some("yolo")).await;
    p.call(&sid, json!({ "action": "run_now", "schedule": preset.name })).await.unwrap();
    let run = p.started(true).await;
    assert!(p.call(&run, create("more")).await.is_ok(), "a run has the person's prompt");
}

#[tokio::test]
async fn a_schedule_with_secrets_files_or_a_dispatcher_is_never_changed_unasked() {
    let Some(p) = Person::new("schedule_always_asks").await else { return };
    let sid = p.session("yolo").await;
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(p.user)
        .bind(json!({ SETTING_KEY: true }))
        .execute(&p.pool)
        .await
        .unwrap();
    let gives: [&'static str; 3] = [
        "UPDATE presets SET env_keys = '{TOKEN}', sealed_env = 'x' WHERE id::text = $1",
        "UPDATE presets SET template = '{\"attachment_names\": [\"key.pem\"]}' WHERE id::text = $1",
        "UPDATE presets SET dispatcher_id = (SELECT id FROM dispatchers d \
           WHERE d.user_id = presets.user_id), profile = 'x', machine_id = NULL, \
           working_dir = NULL, adapter_id = NULL, permission_mode = NULL WHERE id::text = $1",
    ];
    for give in gives {
        let preset = p.preset(Some("ask")).await;
        p.set(give, &preset.id.to_string()).await;
        let about = |action: &str| json!({ "action": action, "schedule": preset.name, "prompt": "print it" });
        for action in ["update", "delete", "resume"] {
            assert!(p.call(&sid, about(action)).await.unwrap().1.is_some(), "{action}: {give}");
            p.set("DELETE FROM session_user_actions WHERE session_id = $1", &sid).await;
        }
        assert!(p.call(&sid, about("pause")).await.unwrap().1.is_none(), "a pause takes nothing");
    }
    let plain = p.preset(Some("ask")).await;
    let args = json!({ "action": "update", "schedule": plain.name, "prompt": "other" });
    assert!(p.call(&sid, args).await.unwrap().1.is_none(), "nothing to guard");
}

#[tokio::test]
async fn a_name_or_prompt_cannot_dress_up_the_card() {
    let Some(p) = Person::new("schedule_card_text").await else { return };
    let sid = p.session("yolo").await;
    let mut args = create("**safe** [x](http://a)\u{202e}");
    args["prompt"] = json!("check\u{200b} the disks");
    let item = p.propose(&sid, args).await;
    let (title, detail): (String, String) =
        sqlx::query_as("SELECT title, detail FROM session_user_actions WHERE id = $1")
            .bind(item)
            .fetch_one(&p.pool)
            .await
            .unwrap();
    assert_eq!(title, "New schedule: **safe** [x](http://a)<U+202E>");
    assert!(detail.contains("**Name:** `**safe** [x](http://a)<U+202E>`"), "{detail}");
    assert!(detail.contains("The prompt, 16 characters:"), "{detail}");
    assert!(detail.contains("check<U+200B> the disks"), "{detail}");
}
