use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::followup::{FollowupReason, FollowupRequest, FollowupState};
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::bus::ServerFrame;
use sqlx::PgPool;
use tokio::sync::broadcast::Receiver;
use uuid::Uuid;

use super::{BUSY, Begun, NOT_REGISTERED, NewOp, begin, load, op_by_key, settle, start};
use crate::state::AppState;
use cctui_server_kernel::auth::AuthContext;

/// A sweep finishes the follow-ups of the whole database, other tests' included,
/// and one of two at the same time leaves a row to the other: tests that sweep
/// run one at a time.
static SWEEPS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) struct Fixture {
    pub(super) state: AppState,
    pub(super) pool: PgPool,
    pub(super) user: Uuid,
    pub(super) machine: Uuid,
    pub(super) ctx: AuthContext,
    pub(super) source: String,
}

pub(super) async fn fixture(name: &str) -> Option<Fixture> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("connect test db");
    let owner = cctui_server_sessions::presets::test_support::seed_owner(&pool, name).await;
    sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'read'), ($1, 'spawn'), ($1, 'dispatch')")
        .bind(owner.user)
        .execute(&pool)
        .await
        .unwrap();
    let source = session(&pool, owner.user, owner.machine).await;
    sqlx::query(
        "UPDATE sessions SET session_name = 'triage', effort = 'high', \
         metadata = '{\"name_source\": \"user\"}'::jsonb WHERE id = $1",
    )
    .bind(&source)
    .execute(&pool)
    .await
    .unwrap();
    let ctx =
        cctui_server_sessions::inbox::queued::acting_as(&pool, owner.user).await.unwrap().unwrap();
    Some(Fixture {
        state: AppState::for_test(pool.clone()),
        pool,
        user: owner.user,
        machine: owner.machine,
        ctx,
        source,
    })
}

pub(super) async fn session(pool: &PgPool, user: Uuid, machine: Uuid) -> String {
    let id = Uuid::new_v4().to_string();
    session_with_id(pool, &id, user, machine).await;
    id
}

pub(super) async fn session_with_id(pool: &PgPool, id: &str, user: Uuid, machine: Uuid) {
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id) VALUES ($1, $2, $3, $4, '/w', 'active', 'claude-code')",
    )
    .bind(id)
    .bind(machine.to_string())
    .bind(machine)
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn cleanup(f: &Fixture) {
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(f.user).execute(&f.pool).await.ok();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(f.user).execute(&f.pool).await.ok();
}

pub(super) fn request(key: &str, instruction: &str) -> FollowupRequest {
    FollowupRequest {
        instruction: instruction.to_owned(),
        reason: FollowupReason::Cold,
        archive_source: true,
        idempotency_key: key.to_owned(),
    }
}

async fn begun(f: &Fixture, reason: FollowupReason, instruction: &str) -> super::Op {
    let new = NewOp {
        source: &f.source,
        owner: Some(f.user),
        key: "k1",
        reason,
        instruction,
        archive_source: true,
        command_id: Uuid::new_v4(),
    };
    match begin(&f.pool, &new).await.unwrap() {
        Begun::Started(op) => op,
        other => panic!("expected a new op, got {other:?}"),
    }
}

async fn launched_to(f: &Fixture, op: &super::Op) -> String {
    let to = session(&f.pool, f.user, f.machine).await;
    sqlx::query("UPDATE session_followup_ops SET spawn_key = $2 WHERE id = $1")
        .bind(op.id)
        .bind(&to)
        .execute(&f.pool)
        .await
        .unwrap();
    to
}

pub(super) async fn status(pool: &PgPool, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) async fn launches(pool: &PgPool, machine: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM machine_launches WHERE machine_id = $1")
        .bind(machine)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) fn followup_events(rx: &mut Receiver<ServerFrame>) -> Vec<ServerEvent> {
    let mut out = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        if matches!(
            *frame.event,
            ServerEvent::SessionSuperseded { .. } | ServerEvent::FollowupFailed { .. }
        ) {
            out.push((*frame.event).clone());
        }
    }
    out
}

#[tokio::test]
async fn followup_starts_pending_and_records_the_op() {
    let Some(f) = fixture("followup_op_starts_pending").await else { return };
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    let (code, res) =
        start(&f.state, &f.ctx, &f.source, &request("k1", "fix the flaky test")).await.unwrap();

    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!((res.state, res.from.as_str()), (FollowupState::Pending, f.source.as_str()));
    assert!(res.to.is_some(), "claude pre-mints the follow-up's id");
    let op = load(&f.pool, res.followup_id).await.unwrap().unwrap();
    assert_eq!(op.reason, "cold");
    assert_eq!(op.instruction, "fix the flaky test");
    assert!(op.archive_source);
    assert_eq!(op.target_session_id, res.to);
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM machine_launches WHERE command_id = $1")
            .bind(op.command_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(recorded, 1, "the spawn is recorded under the op's command id");

    let mut rx = daemon.await.unwrap();
    let Some(cctui_proto::ws::DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { spec, .. } = *command else {
        panic!("expected a spawn")
    };
    assert!(spec.prompt.as_deref().is_some_and(|p| p.contains("fix the flaky test")));
    assert_eq!(spec.name.as_deref(), Some("triage 2"));
    assert_eq!(spec.effort.as_deref(), Some("high"));
    assert_eq!(spec.working_dir.as_deref(), Some("/w"));
    assert_eq!(status(&f.pool, &f.source).await, "active", "nothing archived before registering");
    cleanup(&f).await;
}

#[tokio::test]
async fn same_idempotency_key_returns_the_same_followup() {
    let Some(f) = fixture("followup_op_same_key").await else { return };
    let _daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    let (first_code, first) =
        start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();
    let (again_code, again) =
        start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();

    assert_eq!((first_code, again_code), (StatusCode::ACCEPTED, StatusCode::OK));
    assert_eq!(again.followup_id, first.followup_id);
    assert_eq!(again.to, first.to);
    assert_eq!(launches(&f.pool, f.machine).await, 1, "one spawn only");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_second_key_while_pending_is_refused_with_409() {
    let Some(f) = fixture("followup_op_second_key").await else { return };
    let _daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    let (_, first) = start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();
    let (code, busy) = start(&f.state, &f.ctx, &f.source, &request("k2", "else")).await.unwrap();

    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(busy.followup_id, first.followup_id, "the in-flight op answers");
    assert_eq!(busy.state, FollowupState::Pending);
    assert_eq!(launches(&f.pool, f.machine).await, 1);
    assert!(op_by_key(&f.pool, &f.source, "k2").await.unwrap().is_none());
    cleanup(&f).await;
}

#[tokio::test]
async fn registration_swaps_archives_and_emits_superseded() {
    let Some(f) = fixture("followup_op_swaps").await else { return };
    let op = begun(&f, FollowupReason::Cold, "go on").await;
    let to = launched_to(&f, &op).await;
    let mut rx = f.state.bus.subscribe_server();

    assert!(!settle(&f.state, op.id).await.unwrap(), "nothing to swap before registration");
    assert_eq!(status(&f.pool, &f.source).await, "active");
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    let registered = load(&f.pool, op.id).await.unwrap().unwrap();
    assert_eq!(registered.state(), FollowupState::Registered);
    assert_eq!(registered.target_session_id.as_deref(), Some(to.as_str()));
    assert_eq!(status(&f.pool, &f.source).await, "active", "registration alone archives nothing");

    assert!(settle(&f.state, op.id).await.unwrap());
    assert!(!settle(&f.state, op.id).await.unwrap(), "settled once");

    assert_eq!(status(&f.pool, &f.source).await, "archived");
    let events = followup_events(&mut rx);
    assert_eq!(events.len(), 1, "{events:?}");
    let ServerEvent::SessionSuperseded {
        followup_id, from, to: got, archived, archive_error, ..
    } = &events[0]
    else {
        panic!("expected session_superseded, got {events:?}")
    };
    assert_eq!(
        (*followup_id, from.as_str(), got.as_str()),
        (op.id, f.source.as_str(), to.as_str())
    );
    assert!(*archived && archive_error.is_none());
    cleanup(&f).await;
}

#[tokio::test]
async fn registration_writes_the_marker_metadata() {
    let Some(f) = fixture("followup_op_marker").await else { return };
    let op = begun(&f, FollowupReason::Manual, "keep going").await;
    let to = session(&f.pool, f.user, f.machine).await;
    let spawn_key = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO machine_launches (command_id, session_id, machine_id, user_id, \
             acting_user_id, adapter_id, working_dir, state) \
         VALUES ($1, $2, $3, $4, $4, 'codex', '/w', 'delivered')",
    )
    .bind(op.command_id)
    .bind(&spawn_key)
    .bind(f.machine)
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();

    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&spawn_key)).await;

    let meta: serde_json::Value = sqlx::query_scalar("SELECT metadata FROM sessions WHERE id = $1")
        .bind(&to)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(meta["followup_reason"], "manual");
    assert_eq!(meta["followup_instruction"], "keep going");
    assert_eq!(meta["followup_id"], op.id.to_string());
    let registered = load(&f.pool, op.id).await.unwrap().unwrap();
    assert_eq!(
        registered.target_session_id.as_deref(),
        Some(to.as_str()),
        "a registration that beats the spawn key resolves through the launch row"
    );
    cleanup(&f).await;
}

#[tokio::test]
async fn the_followup_takes_over_the_pin_and_what_is_open_for_the_user() {
    let Some(f) = fixture("followup_op_pass_on").await else { return };
    sqlx::query("UPDATE sessions SET pinned = true, pinned_at = now() WHERE id = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    for (title, state) in [("pick a colour", "open"), ("done before", "done")] {
        sqlx::query(
            "WITH a AS (INSERT INTO session_user_actions (session_id, title, status) \
                        VALUES ($1, $2, $3) RETURNING id) \
             INSERT INTO notifications (user_id, kind, session_id, title, subject_kind, subject_id) \
             SELECT $4, 'user_action', $1, $2, 'user_action', a.id::text FROM a",
        )
        .bind(&f.source)
        .bind(title)
        .bind(state)
        .bind(f.user)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    let op = begun(&f, FollowupReason::Auto, "go on").await;
    let to = launched_to(&f, &op).await;
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(settle(&f.state, op.id).await.unwrap());

    let settled = load(&f.pool, op.id).await.unwrap().unwrap();
    assert_eq!((settled.archived, settled.archive_error), (true, None));
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    let pins: Vec<(String, bool)> =
        sqlx::query_as("SELECT id, pinned FROM sessions WHERE id = ANY($1) ORDER BY id = $2")
            .bind([&f.source, &to])
            .bind(&to)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(pins, [(f.source.clone(), false), (to.clone(), true)]);
    let moved: Vec<(String, String)> = sqlx::query_as(
        "SELECT a.title, n.state FROM session_user_actions a \
           JOIN notifications n ON n.subject_id = a.id::text AND n.session_id = a.session_id \
          WHERE a.session_id = $1",
    )
    .bind(&to)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(moved, [("pick a colour".to_owned(), "pending".to_owned())]);
    cleanup(&f).await;
}

async fn schedule(f: &Fixture, body: &str) -> Uuid {
    let lane = cctui_server_sessions::inbox::store::session_lane(&f.pool, f.user, &f.source)
        .await
        .unwrap();
    sqlx::query_scalar(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, payload, not_before) \
         VALUES ($1, $2, 'human', $3, '{\"kind\": \"scheduled_message\"}', now()) RETURNING id",
    )
    .bind(lane)
    .bind(f.user)
    .bind(body)
    .fetch_one(&f.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_followup_gets_the_messages_and_the_wake_still_to_come() {
    use cctui_server_sessions::scheduled_messages::{claim_one, undeliverable_reason};
    let Some(f) = fixture("followup_op_to_come").await else { return };
    let later = schedule(&f, "the 04:00 check").await;
    sqlx::query(
        "INSERT INTO session_timers (session_id, timer_at, timer_prompt, timer_ticks) \
         VALUES ($1, now() + interval '20 minutes', 'look again', 2)",
    )
    .bind(&f.source)
    .execute(&f.pool)
    .await
    .unwrap();

    let op = begun(&f, FollowupReason::Cold, "the 01:00 check").await;
    let to = launched_to(&f, &op).await;
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(settle(&f.state, op.id).await.unwrap());
    assert_eq!(status(&f.pool, &f.source).await, "archived");

    assert!(claim_one(&f.pool, &f.source, later).await.unwrap().is_none(), "off the old lane");
    let claimed = claim_one(&f.pool, &to, later).await.unwrap().expect("on the follow-up's lane");
    assert_eq!((claimed.session_id.as_str(), claimed.body.as_str()), (&*to, "the 04:00 check"));
    assert_eq!(undeliverable_reason(claimed.session_status.as_deref()), None);
    let timers: Vec<(String, String, i32)> = sqlx::query_as(
        "SELECT session_id, timer_prompt, timer_ticks FROM session_timers \
          WHERE session_id = ANY($1) AND timer_at > now()",
    )
    .bind([&f.source, &to])
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(timers, [(to.clone(), "look again".to_owned(), 2)]);
    cleanup(&f).await;
}

/// Started without an account, fast and to be archived when done, a session is
/// followed up the same way, though its user has an account that would do.
#[tokio::test]
async fn a_followup_stays_on_the_own_login_at_the_same_speed_and_is_archived_when_done() {
    use cctui_server_sessions::session_overrides::{claim, remember_launch};
    let Some(f) = fixture("followup_op_launch_choices").await else { return };
    sqlx::query(
        "WITH a AS (INSERT INTO accounts (user_id, name) VALUES ($1, 'work') RETURNING id) \
         INSERT INTO account_providers (user_id, provider, account_id) \
         SELECT $1, 'openai', id FROM a",
    )
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE sessions SET adapter_id = 'codex', \
             metadata = metadata || '{\"auto_archive\": true}'::jsonb WHERE id = $1",
    )
    .bind(&f.source)
    .execute(&f.pool)
    .await
    .unwrap();
    let launch: cctui_proto::api::SpawnRequest = serde_json::from_value(serde_json::json!({
        "machine_id": f.machine.to_string(),
        "working_dir": "/w",
        "no_account": true,
        "service_tier": "fast",
    }))
    .unwrap();
    let launch_key = Uuid::new_v4().to_string();
    remember_launch(&f.pool, &launch_key, &launch).await;
    claim(&f.pool, &f.source, Some(&launch_key)).await;
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    let full = FollowupRequest { reason: FollowupReason::Auto, ..request("k1", "go on") };
    start(&f.state, &f.ctx, &f.source, &full).await.unwrap();

    let mut rx = daemon.await.unwrap();
    let Some(cctui_proto::ws::DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { spec, session_id, .. } = *command else {
        panic!("expected a spawn")
    };
    assert_eq!(spec.service_tier.as_deref(), Some("fast"));
    let key = session_id.expect("a spawn key").to_string();
    let (bound, archived_when_done, kept): (bool, bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM session_tokens WHERE session_id = $1), \
                EXISTS (SELECT 1 FROM session_auto_archive WHERE spawn_key = $1), \
                EXISTS (SELECT 1 FROM session_overrides WHERE session_key = $1 \
                         AND own_login AND service_tier = 'fast')",
    )
    .bind(&key)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(!bound, "it runs on the machine's own login");
    assert!(archived_when_done);
    assert!(kept, "for the follow-up of the follow-up");
    cleanup(&f).await;
}

async fn archives_when_done(pool: &PgPool, spawn_key: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM session_auto_archive WHERE spawn_key = $1)")
        .bind(spawn_key)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Send in a cold session, and the follow-up dialog left as it opens.
#[tokio::test]
async fn a_session_a_person_goes_on_with_does_not_vanish_when_it_is_done() {
    let Some(f) = fixture("followup_op_person_goes_on").await else { return };
    let other = session(&f.pool, f.user, f.machine).await;
    for source in [&f.source, &other] {
        sqlx::query(
            "UPDATE sessions SET metadata = COALESCE(metadata, '{}'::jsonb) \
                 || '{\"auto_archive\": true}'::jsonb WHERE id = $1",
        )
        .bind(source)
        .execute(&f.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO session_overrides (session_key, own_login) VALUES ($1, true)")
            .bind(source)
            .execute(&f.pool)
            .await
            .unwrap();
    }

    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));
    let cold = request("k1", "go on");
    assert_eq!(cold.reason, FollowupReason::Cold);
    start(&f.state, &f.ctx, &f.source, &cold).await.unwrap();
    let mut rx = daemon.await.unwrap();
    let Some(cctui_proto::ws::DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { session_id, .. } = *command else {
        panic!("expected a spawn")
    };
    let key = session_id.expect("a spawn key").to_string();
    assert!(!archives_when_done(&f.pool, &key).await, "Send in a cold session");

    let dialog = serde_json::from_value(serde_json::json!({
        "machine_id": f.machine.to_string(),
        "working_dir": "/w",
        "permission_mode": "yolo",
        "no_account": true,
        "relation": "followup",
        "parent_session_id": other,
    }))
    .unwrap();
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));
    let (_, Json(started)) = cctui_server_sessions::routes::spawn::dispatch_spawn(
        &f.state,
        &f.ctx,
        dialog,
        Vec::new(),
        Vec::new(),
    )
    .await
    .map_err(|(code, Json(e))| (code, e.error))
    .unwrap();
    drop(daemon.await.unwrap());
    let key = started.session_id.expect("claude-code sessions are named at the start").to_string();
    assert!(!archives_when_done(&f.pool, &key).await, "the follow-up dialog");
    cleanup(&f).await;
}

#[tokio::test]
async fn archiving_goes_along_only_while_the_wish_of_the_launch_stands() {
    let Some(f) = fixture("followup_op_archive_wish").await else { return };
    let armed = "2026-01-01T00:00:00Z";
    for (metadata, along) in [
        (serde_json::json!({ "auto_archive": true }), true),
        (serde_json::json!({ "auto_archive": false }), false),
        (serde_json::json!({ "auto_archive": true, "auto_archive_armed_at": armed }), false),
        (serde_json::json!({ "auto_archive": true, "auto_archive_woken_at": armed }), true),
        (serde_json::json!({ "auto_archive": true, "superseded": true }), false),
        (serde_json::json!({}), false),
    ] {
        sqlx::query("UPDATE sessions SET metadata = $2 WHERE id = $1")
            .bind(&f.source)
            .bind(&metadata)
            .execute(&f.pool)
            .await
            .unwrap();
        let mut req: cctui_proto::api::SpawnRequest = serde_json::from_value(serde_json::json!({
            "machine_id": f.machine.to_string(),
            "working_dir": "/w",
        }))
        .unwrap();
        for (automatic, archived) in [(true, along), (false, false)] {
            cctui_server_sessions::followup_op::carry_settings(
                &f.pool, &f.source, &mut req, automatic,
            )
            .await
            .unwrap();
            assert_eq!(req.auto_archive, archived, "automatic: {automatic}, {metadata}");
        }
    }
    cleanup(&f).await;
}

#[tokio::test]
async fn a_followup_from_the_dialog_keeps_the_limits_of_its_source() {
    use cctui_proto::api::{SpawnCapability, SpawnRequest};
    use cctui_server_kernel::store::spawn_capabilities;
    let Some(f) = fixture("followup_op_dialog_limits").await else { return };
    let limits = SpawnCapability { max_children: Some(3), ..SpawnCapability::machine_default() };
    spawn_capabilities::upsert(&f.pool, &f.source, &limits).await.unwrap();
    let request = |relation: Option<&str>| -> SpawnRequest {
        serde_json::from_value(serde_json::json!({
            "machine_id": f.machine.to_string(),
            "working_dir": "/w",
            "relation": relation,
            "parent_session_id": f.source,
        }))
        .unwrap()
    };
    let kept = async |mut req: SpawnRequest| {
        cctui_server_sessions::followup_op::keep_limits(&f.pool, &mut req).await.unwrap();
        req.spawn_capability.and_then(|c| c.max_children)
    };
    assert_eq!(kept(request(Some("followup"))).await, Some(3));
    assert_eq!(kept(request(None)).await, None, "no follow-up");
    let tighter = SpawnCapability { max_children: Some(1), ..SpawnCapability::machine_default() };
    let named = SpawnRequest { spawn_capability: Some(tighter), ..request(Some("followup")) };
    assert_eq!(kept(named).await, Some(1), "what the caller asks for stays");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_followup_started_from_the_dialog_is_recorded_with_the_limits_of_its_source() {
    use cctui_proto::api::SpawnCapability;
    use cctui_server_kernel::store::spawn_capabilities;
    let Some(f) = fixture("followup_op_dialog_starts").await else { return };
    let limits = SpawnCapability { max_children: Some(3), ..SpawnCapability::machine_default() };
    spawn_capabilities::upsert(&f.pool, &f.source, &limits).await.unwrap();
    let req = serde_json::from_value(serde_json::json!({
        "machine_id": f.machine.to_string(),
        "working_dir": "/w",
        "permission_mode": "yolo",
        "no_account": true,
        "relation": "followup",
        "parent_session_id": f.source,
    }))
    .unwrap();
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));
    let (_, Json(started)) = cctui_server_sessions::routes::spawn::dispatch_spawn(
        &f.state,
        &f.ctx,
        req,
        Vec::new(),
        Vec::new(),
    )
    .await
    .map_err(|(code, Json(e))| (code, e.error))
    .unwrap();
    drop(daemon.await.unwrap());
    let to = started.session_id.expect("claude-code sessions are named at the start").to_string();
    let kept = spawn_capabilities::get(&f.pool, &to).await.unwrap();
    assert_eq!(kept.and_then(|c| c.max_children), Some(3));
    cleanup(&f).await;
}

#[tokio::test]
async fn an_undelivered_message_and_its_notice_go_along_to_the_next_followup() {
    use cctui_server_sessions::scheduled_messages::claim_one;
    let Some(f) = fixture("followup_op_dead_goes_along").await else { return };
    let _alone = SWEEPS.lock().await;
    let (event, _, op) = handed_to_a_followup(&f).await;
    super::fail(&f.state, op.id, NOT_REGISTERED).await.unwrap();
    cctui_server_sessions::followup::sweep(&f.state).await;
    assert_eq!(event_state(&f, event).await.0, "dead");
    let open_notices = async |session: &str| {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM notifications WHERE user_id = $1 AND session_id = $2 \
                AND collapse_key LIKE 'inbox_dead:%' AND state IN ('pending', 'delivered', 'read')",
        )
        .bind(f.user)
        .bind(session)
        .fetch_one(&f.pool)
        .await
        .unwrap()
    };
    for _ in 0..100 {
        if open_notices(&f.source).await == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let next = begun(&f, FollowupReason::Cold, "the 04:00 check").await;
    let to = launched_to(&f, &next).await;
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(settle(&f.state, next.id).await.unwrap());
    assert_eq!(status(&f.pool, &f.source).await, "archived");

    assert_eq!(open_notices(&to).await, 1, "still asked for in the morning");
    cctui_server_sessions::followup::sweep(&f.state).await;
    assert_eq!(event_state(&f, event).await.0, "dead");
    let sent = claim_one(&f.pool, &to, event).await.unwrap();
    assert!(sent.is_some(), "Send now works in the session that goes on");
    cleanup(&f).await;
}

/// A scheduled message that went to a follow-up which is still to come up.
async fn handed_to_a_followup(f: &Fixture) -> (Uuid, Uuid, super::Op) {
    use cctui_server_sessions::inbox::claim::mark_delivered;
    let event = schedule(f, "nightly").await;
    let row = cctui_server_sessions::scheduled_messages::claim_one(&f.pool, &f.source, event)
        .await
        .unwrap()
        .unwrap();
    let key = format!("auto:{}", row.turn_id);
    let new = NewOp {
        source: &f.source,
        owner: Some(f.user),
        key: &key,
        reason: FollowupReason::Cold,
        instruction: "nightly",
        archive_source: true,
        command_id: Uuid::new_v4(),
    };
    let Begun::Started(op) = begin(&f.pool, &new).await.unwrap() else { panic!("a new op") };
    mark_delivered(&f.pool, row.held(), &f.source, "followup").await.unwrap();
    (event, row.turn_id, op)
}

async fn event_state(f: &Fixture, event: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, last_error FROM inbox_events WHERE id = $1")
        .bind(event)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_scheduled_message_whose_followup_the_daemon_refuses_waits_for_the_user() {
    let Some(f) = fixture("followup_op_gives_back").await else { return };
    let (event, turn, op) = handed_to_a_followup(&f).await;
    sqlx::query(
        "INSERT INTO machine_launches (command_id, session_id, machine_id, user_id, \
             acting_user_id, adapter_id, working_dir, state) \
         VALUES ($1, $2, $3, $4, $4, 'codex', '/w', 'refused')",
    )
    .bind(op.command_id)
    .bind(Uuid::new_v4().to_string())
    .bind(f.machine)
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();

    super::fail_launch(&f.state, op.command_id, "no such folder").await.unwrap();

    // A refusal can also be the daemon's own time limit, and the worker comes
    // up after it.
    let state = event_state(&f, event).await;
    assert_eq!(state, ("dead".to_owned(), Some("no such folder".to_owned())));
    let again =
        cctui_server_sessions::scheduled_messages::claim_one(&f.pool, &f.source, event).await;
    assert_eq!(again.unwrap().unwrap().turn_id, turn, "the failed op is found: sent in place");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_followup_that_may_still_start_leaves_its_message_to_the_user() {
    let Some(f) = fixture("followup_op_unsure").await else { return };
    let _alone = SWEEPS.lock().await;
    let (event, _, op) = handed_to_a_followup(&f).await;
    launched_to(&f, &op).await;

    super::fail(&f.state, op.id, NOT_REGISTERED).await.unwrap();
    cctui_server_sessions::followup::sweep(&f.state).await;

    let (status, error) = event_state(&f, event).await;
    assert_eq!(status, "dead", "two sessions must not do the same work");
    let error = error.unwrap();
    assert!(error.contains(NOT_REGISTERED) && error.contains("may still start"), "{error}");
    let mut notices: Vec<String> = Vec::new();
    for _ in 0..100 {
        notices = sqlx::query_scalar(
            "SELECT body FROM notifications WHERE user_id = $1 AND session_id = $2",
        )
        .bind(f.user)
        .bind(&f.source)
        .fetch_all(&f.pool)
        .await
        .unwrap();
        if !notices.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(matches!(&notices[..], [one] if one.contains("may still start")), "{notices:?}");
    let sent =
        cctui_server_sessions::scheduled_messages::claim_one(&f.pool, &f.source, event).await;
    assert!(sent.unwrap().is_some(), "the user can still send it");
    cleanup(&f).await;
}

#[tokio::test]
async fn cancelling_a_queued_followup_cancels_its_scheduled_message() {
    let Some(f) = fixture("followup_op_cancelled").await else { return };
    let _alone = SWEEPS.lock().await;
    let (event, _, op) = handed_to_a_followup(&f).await;
    let queued = session(&f.pool, f.user, f.machine).await;
    sqlx::query("UPDATE sessions SET status = 'queued' WHERE id = $1")
        .bind(&queued)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE session_followup_ops SET state = 'queued', queued_session_id = $2 WHERE id = $1",
    )
    .bind(op.id)
    .bind(&queued)
    .execute(&f.pool)
    .await
    .unwrap();

    cctui_server_sessions::routes::spawn::discard_draft(State(f.state.clone()), Path(queued))
        .await
        .unwrap();
    cctui_server_sessions::followup::sweep(&f.state).await;

    assert_eq!(event_state(&f, event).await.0, "cancelled");
    cleanup(&f).await;
}

async fn failed_auto_followup(f: &Fixture, message_key: &str, launched: bool, error: &str) {
    let key = cctui_server_sessions::auto_followup::key_for(Some(message_key));
    failed_followup(f, &key, FollowupReason::Auto, launched, error).await;
}

async fn failed_followup(
    f: &Fixture,
    key: &str,
    reason: FollowupReason,
    launched: bool,
    error: &str,
) {
    let new = NewOp {
        source: &f.source,
        owner: Some(f.user),
        key,
        reason,
        instruction: "CI failed",
        archive_source: true,
        command_id: Uuid::new_v4(),
    };
    let Begun::Started(op) = begin(&f.pool, &new).await.unwrap() else { panic!("a new op") };
    if launched {
        launched_to(f, &op).await;
    }
    super::fail(&f.state, op.id, error).await.unwrap();
}

/// An event on a lane of its own, handed to a follow-up of the source.
#[tokio::test]
async fn an_inbox_event_whose_followup_fails_is_given_back() {
    let Some(f) = fixture("followup_op_event_back").await else { return };
    let batch = Uuid::new_v4();
    let events: Vec<Uuid> = sqlx::query_scalar(
        "WITH lane AS (INSERT INTO inbox_lanes (user_id, key, session_id) \
                       VALUES ($1, 'preset:' || $3::uuid::text, $2) RETURNING id) \
         INSERT INTO inbox_events (lane_id, user_id, source, body, status, batch_id, \
                                   delivered_at, delivered_session_id, delivered_as) \
         SELECT id, $1, 'timer', body, 'delivered', $3, now(), $2, 'followup' \
           FROM lane, unnest(ARRAY['CI failed', 'CI passed']) AS body RETURNING id",
    )
    .bind(f.user)
    .bind(&f.source)
    .bind(batch)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(events.len(), 2);

    failed_auto_followup(&f, &batch.to_string(), false, "no such folder").await;

    for event in &events {
        let state = event_state(&f, *event).await;
        assert_eq!(state, ("dead".to_owned(), Some("no such folder".to_owned())));
    }

    // Started by a preset, whose lane has moved on to its next spawn meanwhile.
    let batch = Uuid::new_v4();
    sqlx::query(
        "WITH given AS (UPDATE inbox_events SET status = 'delivered', batch_id = $2, \
                               delivered_as = 'followup' WHERE id = ANY($1) RETURNING lane_id) \
         UPDATE inbox_lanes SET session_id = NULL WHERE id IN (SELECT lane_id FROM given)",
    )
    .bind(&events)
    .bind(batch)
    .execute(&f.pool)
    .await
    .unwrap();
    failed_followup(&f, &batch.to_string(), FollowupReason::Inbox, true, "refused").await;
    for event in events {
        let state = event_state(&f, event).await;
        assert_eq!(state, ("dead".to_owned(), Some("refused (it may still start)".to_owned())));
    }
    cleanup(&f).await;
}

#[tokio::test]
async fn the_sender_hears_once_that_its_message_started_no_followup() {
    use cctui_server_kernel::sessions_types::{peer_message_key, peer_message_sender};
    let Some(f) = fixture("followup_op_tells_sender").await else { return };
    let Some(other) = fixture("followup_op_tells_no_stranger").await else { return };
    let sender = session(&f.pool, f.user, f.machine).await;
    let key = peer_message_key(&sender);
    assert_eq!(peer_message_sender(&key), Some(sender.as_str()));
    assert_eq!(peer_message_sender("peer:x:y"), None);

    failed_auto_followup(&f, &peer_message_key(&sender), false, "sent in place instead").await;
    failed_auto_followup(&f, &key, true, "no such folder").await;
    failed_auto_followup(&f, &peer_message_key(&other.source), true, "for a stranger").await;

    let told = async |id: &str| -> Vec<String> {
        sqlx::query_scalar(
            "SELECT e.body FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
             WHERE l.session_id = $1",
        )
        .bind(id)
        .fetch_all(&f.pool)
        .await
        .unwrap()
    };
    let heard = told(&sender).await;
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert!(heard[0].contains(&f.source) && heard[0].contains("no such folder"), "{heard:?}");
    assert!(told(&other.source).await.is_empty(), "never into another user's session");
    cleanup(&other).await;
    cleanup(&f).await;
}

#[tokio::test]
async fn spawn_failure_keeps_the_source_and_reports_failed() {
    let Some(f) = fixture("followup_op_spawn_failure").await else { return };
    let mut rx = f.state.bus.subscribe_server();
    let auto = FollowupRequest { reason: FollowupReason::Auto, ..request("k1", "fix it") };

    let sent = start(&f.state, &f.ctx, &f.source, &auto).await;

    assert!(sent.is_err(), "no daemon: an automatic follow-up is refused at once");
    let op = op_by_key(&f.pool, &f.source, "k1").await.unwrap().unwrap();
    assert_eq!(op.state(), FollowupState::Failed);
    assert!(op.error.is_some());
    assert_eq!(status(&f.pool, &f.source).await, "active", "nothing archived");
    let events = followup_events(&mut rx);
    assert!(
        matches!(
            events.as_slice(),
            [ServerEvent::FollowupFailed { from, instruction, .. }]
                if *from == f.source && instruction == "fix it"
        ),
        "{events:?}"
    );
    cleanup(&f).await;
}

#[tokio::test]
async fn a_spawn_the_daemon_refuses_fails_the_followup_at_once() {
    let Some(f) = fixture("followup_op_refused_launch").await else { return };
    let op = begun(&f, FollowupReason::Cold, "push it").await;
    let mut rx = f.state.bus.subscribe_server();

    cctui_server_sessions::routes::daemon::events::relay::on_relay_event(
        &f.state,
        f.machine,
        f.user,
        cctui_proto::adapter::AdapterEvent::CommandResult {
            command_id: op.command_id,
            ok: false,
            error: Some("adapter claude-code is shutting down".to_owned()),
        },
    )
    .await;

    let failed = load(&f.pool, op.id).await.unwrap().unwrap();
    assert_eq!(failed.state(), FollowupState::Failed);
    assert_eq!(failed.error.as_deref(), Some("adapter claude-code is shutting down"));
    let events = followup_events(&mut rx);
    assert!(
        matches!(
            events.as_slice(),
            [ServerEvent::FollowupFailed { followup_id, error, .. }]
                if *followup_id == op.id && error == "adapter claude-code is shutting down"
        ),
        "{events:?}"
    );
    assert_eq!(status(&f.pool, &f.source).await, "active", "nothing archived");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_refused_command_of_another_op_leaves_the_followup_pending() {
    let Some(f) = fixture("followup_op_unrelated_refusal").await else { return };
    let op = begun(&f, FollowupReason::Cold, "push it").await;

    cctui_server_sessions::routes::daemon::events::relay::on_relay_event(
        &f.state,
        f.machine,
        f.user,
        cctui_proto::adapter::AdapterEvent::CommandResult {
            command_id: Uuid::new_v4(),
            ok: false,
            error: Some("nope".to_owned()),
        },
    )
    .await;

    let pending = load(&f.pool, op.id).await.unwrap().unwrap();
    assert_eq!(pending.state(), FollowupState::Pending);
    cleanup(&f).await;
}

#[tokio::test]
async fn stale_pending_followup_fails_on_sweep() {
    let Some(f) = fixture("followup_op_stale_sweep").await else { return };
    let _alone = SWEEPS.lock().await;
    let op = begun(&f, FollowupReason::Auto, "go on").await;
    sqlx::query(
        "UPDATE session_followup_ops SET created_at = now() - interval '1 hour' WHERE id = $1",
    )
    .bind(op.id)
    .execute(&f.pool)
    .await
    .unwrap();
    let mut rx = f.state.bus.subscribe_server();

    cctui_server_sessions::followup::sweep(&f.state).await;

    let failed = load(&f.pool, op.id).await.unwrap().unwrap();
    assert_eq!(failed.state(), FollowupState::Failed);
    assert_eq!(failed.error.as_deref(), Some(NOT_REGISTERED));
    let events = followup_events(&mut rx);
    assert!(
        events.iter().any(|e| matches!(
            e,
            ServerEvent::FollowupFailed { followup_id, .. } if *followup_id == op.id
        )),
        "{events:?}"
    );
    assert_eq!(status(&f.pool, &f.source).await, "active");
    cleanup(&f).await;
}

#[tokio::test]
async fn plain_send_during_a_pending_followup_is_409() {
    let Some(f) = fixture("followup_op_plain_send").await else { return };
    begun(&f, FollowupReason::Cold, "go on").await;

    let sent = cctui_server_sessions::routes::sessions::send_message(
        State(f.state.clone()),
        Extension(f.ctx.clone()),
        None,
        Path(f.source.clone()),
        Json(serde_json::from_value(serde_json::json!({ "content": "hi" })).unwrap()),
    )
    .await;

    let Err(err) = sent else { panic!("a send during a pending follow-up must be refused") };
    assert_eq!(err.status(), StatusCode::CONFLICT);
    assert_eq!(err.message(), BUSY);
    cleanup(&f).await;
}

pub(super) async fn child_of(
    f: &Fixture,
    parent: &str,
    tempo: &str,
    metadata: serde_json::Value,
) -> String {
    let id = session(&f.pool, f.user, f.machine).await;
    let state = if tempo == "active" { "working" } else { "done" };
    sqlx::query(
        "UPDATE sessions SET parent_id = $2, tempo = $3, agent_state = $4, metadata = $5 \
         WHERE id = $1",
    )
    .bind(&id)
    .bind(parent)
    .bind(tempo)
    .bind(state)
    .bind(metadata)
    .execute(&f.pool)
    .await
    .unwrap();
    id
}

pub(super) async fn parent_of(pool: &PgPool, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT parent_id FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn finish(f: &Fixture, id: &str) {
    sqlx::query(
        "UPDATE sessions SET tempo = 'idle', agent_state = 'done', activity = 'result' WHERE id = $1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// A message to a finished coordinator starts a follow-up; whoever asked for
/// it, the coordinator's working child must live on, now under the follow-up.
#[tokio::test]
async fn a_followup_takes_over_the_running_children_and_stops_none() {
    let Some(mut f) = fixture("followup_op_running_child").await else { return };
    for reason in [FollowupReason::Auto, FollowupReason::Cold, FollowupReason::Manual] {
        let source = session(&f.pool, f.user, f.machine).await;
        f.source.clone_from(&source);
        finish(&f, &source).await;
        let running = child_of(&f, &source, "active", serde_json::json!({})).await;
        let grandchild = child_of(&f, &running, "active", serde_json::json!({})).await;
        let inner = child_of(&f, &running, "active", serde_json::json!({"subagent": true})).await;
        let done = child_of(&f, &source, "idle", serde_json::json!({})).await;
        last_turn(&f, &done, 90).await;

        let op = begun(&f, reason, "tegata is merged").await;
        let to = launched_to(&f, &op).await;
        cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
        assert!(settle(&f.state, op.id).await.unwrap());

        assert_eq!(status(&f.pool, &source).await, "archived", "{reason:?}");
        assert_eq!(status(&f.pool, &done).await, "archived", "{reason:?}: finished ones go along");
        for id in [&running, &grandchild, &inner] {
            assert_eq!(
                status(&f.pool, id).await,
                "active",
                "{reason:?}: a working child was stopped"
            );
        }
        assert_eq!(parent_of(&f.pool, &running).await.as_deref(), Some(to.as_str()));
        assert_eq!(parent_of(&f.pool, &grandchild).await.as_deref(), Some(running.as_str()));
    }
    cleanup(&f).await;
}

#[tokio::test]
async fn a_source_stays_open_while_a_subagent_works_in_its_process() {
    let Some(f) = fixture("followup_op_inner_subagent").await else { return };
    finish(&f, &f.source).await;
    let inner = child_of(&f, &f.source, "active", serde_json::json!({"subagent": true})).await;
    let op = begun(&f, FollowupReason::Auto, "go on").await;
    let to = launched_to(&f, &op).await;
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(settle(&f.state, op.id).await.unwrap());

    assert_eq!(status(&f.pool, &f.source).await, "active");
    assert_eq!(status(&f.pool, &inner).await, "active");
    let settled = load(&f.pool, op.id).await.unwrap().unwrap();
    assert_eq!(
        (settled.archived, settled.archive_error.as_deref()),
        (false, Some(cctui_server_sessions::handover::STILL_WORKING))
    );
    let armed: bool = sqlx::query_scalar(
        "SELECT COALESCE(metadata->>'auto_archive' = 'true', false) FROM sessions WHERE id = $1",
    )
    .bind(&f.source)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(armed, "it is archived once the subagent is done");

    let sweep = || cctui_server_sessions::auto_archive::run(&f.state, Some(f.user));
    sweep().await;
    assert_eq!(status(&f.pool, &f.source).await, "active", "the subagent still works");
    // It says nothing more itself: its follow-up has the conversation now.
    sqlx::query(
        "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = 'completed' \
          WHERE id = $1",
    )
    .bind(&inner)
    .execute(&f.pool)
    .await
    .unwrap();
    sweep().await;
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    cleanup(&f).await;
}

/// A replaced session with a subagent at work in its process, armed.
async fn replaced(f: &Fixture) -> String {
    finish(f, &f.source).await;
    let inner = child_of(f, &f.source, "active", serde_json::json!({"subagent": true})).await;
    let op = begun(f, FollowupReason::Auto, "go on").await;
    let to = launched_to(f, &op).await;
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(settle(&f.state, op.id).await.unwrap());
    assert_eq!(status(&f.pool, &f.source).await, "active");
    inner
}

async fn end(f: &Fixture, id: &str, reason: &str) {
    sqlx::query(
        "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(reason)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn at(f: &Fixture, id: &str, tempo: &str) {
    sqlx::query(
        "UPDATE sessions SET status = 'active', ended_at = NULL, end_reason = NULL, tempo = $2 \
          WHERE id = $1",
    )
    .bind(id)
    .bind(tempo)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// The daemon is only out of reach: the subagent goes on, and an archive would
/// have its process removed as soon as the daemon is back.
#[tokio::test]
async fn a_lost_connection_does_not_archive_a_replaced_session() {
    let Some(f) = fixture("followup_op_lost_link").await else { return };
    let inner = replaced(&f).await;
    let sweep = || cctui_server_sessions::auto_archive::run(&f.state, Some(f.user));
    for lost in ["daemon_lost", "machine_offline"] {
        end(&f, &f.source, lost).await;
        end(&f, &inner, lost).await;
        sweep().await;
        assert_eq!(status(&f.pool, &f.source).await, "ended", "both {lost}");
        at(&f, &f.source, "idle").await;
        sweep().await;
        assert_eq!(status(&f.pool, &f.source).await, "active", "the subagent is still {lost}");
    }
    end(&f, &f.source, "daemon_lost").await;
    end(&f, &inner, "completed").await;
    sweep().await;
    assert_eq!(status(&f.pool, &f.source).await, "ended", "the source itself may be at work");
    at(&f, &f.source, "idle").await;
    sweep().await;
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_replaced_session_that_asks_something_stays() {
    let Some(f) = fixture("followup_op_replaced_asks").await else { return };
    let inner = replaced(&f).await;
    let sweep = || cctui_server_sessions::auto_archive::run(&f.state, Some(f.user));
    end(&f, &inner, "completed").await;
    at(&f, &f.source, "blocked").await;
    sweep().await;
    assert_eq!(status(&f.pool, &f.source).await, "active", "its question is still open");
    at(&f, &f.source, "idle").await;
    sweep().await;
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_timer_leaves_children_running_and_its_followup_adopts_them() {
    let Some(f) = fixture("followup_op_timer_child").await else { return };
    let running = child_of(&f, &f.source, "active", serde_json::json!({})).await;
    assert!(cctui_server_sessions::inbox::timer::archive(&f.state, &f.source).await.unwrap());
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    assert_eq!(status(&f.pool, &running).await, "active");

    let next = child_of(&f, &f.source, "active", serde_json::json!({"relation": "followup"})).await;
    cctui_server_sessions::handover::adopt_orphans(&f.state, &next).await;
    assert_eq!(parent_of(&f.pool, &running).await.as_deref(), Some(next.as_str()));

    let inner = child_of(&f, &next, "active", serde_json::json!({"subagent": true})).await;
    assert!(!cctui_server_sessions::inbox::timer::archive(&f.state, &next).await.unwrap());
    assert_eq!(status(&f.pool, &next).await, "active");
    assert_eq!(status(&f.pool, &inner).await, "active");
    cleanup(&f).await;
}

async fn last_turn(f: &Fixture, id: &str, minutes_ago: i32) {
    sqlx::query(
        "INSERT INTO session_token_usage (session_id, message_id, created_at) \
         VALUES ($1, gen_random_uuid()::text, now() - make_interval(mins => $2))",
    )
    .bind(id)
    .bind(minutes_ago)
    .execute(&f.pool)
    .await
    .unwrap();
}

struct Five {
    working: String,
    asking: String,
    warm: String,
    cold: String,
    pinned: String,
}

/// The children of an orchestrator: only the cold one was not used within the
/// time its cache holds and has nothing left to do.
async fn five_children(f: &Fixture) -> Five {
    let none = || serde_json::json!({});
    let working = child_of(f, &f.source, "active", none()).await;
    let asking = child_of(f, &f.source, "blocked", none()).await;
    let warm = child_of(f, &f.source, "idle", none()).await;
    let cold = child_of(f, &f.source, "idle", none()).await;
    let pinned = child_of(f, &f.source, "idle", none()).await;
    for (id, minutes) in [(&working, 90), (&asking, 90), (&warm, 20), (&cold, 90), (&pinned, 90)] {
        last_turn(f, id, minutes).await;
    }
    sqlx::query("UPDATE sessions SET pinned = true WHERE id = $1")
        .bind(&pinned)
        .execute(&f.pool)
        .await
        .unwrap();
    Five { working, asking, warm, cold, pinned }
}

async fn follow_up(f: &Fixture) -> (super::Op, String) {
    let op = begun(f, FollowupReason::Auto, "go on").await;
    let to = launched_to(f, &op).await;
    sqlx::query(
        "INSERT INTO session_followup_intents (spawn_key, parent_session_id) VALUES ($1, $2)",
    )
    .bind(&to)
    .bind(&f.source)
    .execute(&f.pool)
    .await
    .unwrap();
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert_eq!(parent_of(&f.pool, &to).await.as_deref(), Some(f.source.as_str()));
    (op, to)
}

async fn tree_root(pool: &PgPool, id: &str) -> Option<String> {
    cctui_server_kernel::store::spawn_capabilities::get(pool, id).await.unwrap()?.tree_root
}

#[tokio::test]
async fn a_followup_takes_over_every_child_but_the_idle_cold_ones() {
    let Some(f) = fixture("followup_op_five_children").await else { return };
    finish(&f, &f.source).await;
    let five = five_children(&f).await;
    let limited = cctui_proto::api::SpawnCapability {
        max_tree_budget_usd: Some(10.0),
        ..cctui_proto::api::SpawnCapability::machine_default()
    };
    let below = limited.inherited(&f.source, Some(2.0), None);
    for id in [&five.working, &five.cold] {
        cctui_server_kernel::store::spawn_capabilities::upsert(&f.pool, id, &below).await.unwrap();
        sqlx::query(
            "INSERT INTO spawn_tree_grants (root_id, parent_id, child_id, budget_usd) \
             VALUES ($1, $1, $2, 2)",
        )
        .bind(&f.source)
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) VALUES \
         ($1, 'message', '{\"role\": \"assistant\", \"text\": \"three gaps found\"}')",
    )
    .bind(&five.cold)
    .execute(&f.pool)
    .await
    .unwrap();
    let told = cctui_server_sessions::handover::brief::block(&f.pool, &f.source)
        .await
        .unwrap()
        .expect("five children to name");
    assert!(told.contains(&format!("{} working\n", five.working)), "{told}");
    assert!(told.contains(&format!("{} waiting for an answer\n", five.asking)), "{told}");
    assert!(told.contains(&format!("{} idle, warm for ", five.warm)), "{told}");
    assert!(told.contains(&format!("{} last result: three gaps found\n", five.cold)), "{told}");

    let (op, to) = follow_up(&f).await;
    let mut rx = f.state.bus.subscribe_server();
    assert!(settle(&f.state, op.id).await.unwrap());

    for id in [&five.working, &five.asking, &five.warm, &five.pinned] {
        assert_eq!(status(&f.pool, id).await, "active");
        assert_eq!(parent_of(&f.pool, id).await.as_deref(), Some(to.as_str()));
    }
    assert_eq!(status(&f.pool, &five.cold).await, "archived");
    assert_eq!(parent_of(&f.pool, &five.cold).await.as_deref(), Some(f.source.as_str()));
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    let events = followup_events(&mut rx);
    let [ServerEvent::SessionSuperseded { children: Some(children), .. }] = events.as_slice()
    else {
        panic!("{events:?}")
    };
    assert_eq!((children.moved, children.archived), (4, 1));

    for id in [&five.working, &five.cold] {
        assert_eq!(tree_root(&f.pool, id).await.as_deref(), Some(to.as_str()));
    }
    let granted: f64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(budget_usd), 0)::float8 FROM spawn_tree_grants WHERE root_id = $1",
    )
    .bind(&to)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!((granted - 4.0).abs() < f64::EPSILON, "the tree's budget goes on: {granted}");

    // A second follow-up later the archived child is no sibling any more.
    let second = child_of(&f, &to, "active", serde_json::json!({"relation": "followup"})).await;
    let read = cctui_server_extras::peer_policy::authorize(&f.pool, &second, &five.cold, f.user)
        .await
        .expect("a child of an earlier session of the line stays readable");
    assert!(!read.0.may_send());
    let roster: Vec<cctui_server_extras::peer_policy::RosterRow> =
        sqlx::query_as(cctui_server_extras::peer_policy::ROSTER_SQL)
            .bind(&second)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert!(roster.iter().any(|r| r.0 == five.cold && r.5 == "earlier-child"), "{roster:?}");
    sqlx::query("DELETE FROM spawn_tree_grants WHERE root_id = $1")
        .bind(&to)
        .execute(&f.pool)
        .await
        .unwrap();
    cleanup(&f).await;
}

/// It was idle and cold when the follow-up looked, and works when the source is
/// archived: whoever asked for the follow-up did not ask to stop it.
#[tokio::test]
async fn a_child_that_wakes_before_the_archive_is_spared() {
    let Some(f) = fixture("followup_op_woken_child").await else { return };
    let woken = child_of(&f, &f.source, "active", serde_json::json!({})).await;
    let cold = child_of(&f, &f.source, "idle", serde_json::json!({})).await;
    let by = cctui_server_kernel::events::Actor::User(f.user);
    cctui_server_sessions::routes::sessions::archive_replaced(
        &f.state,
        &f.source,
        cctui_proto::adapter::RemoveInitiator::User,
        by,
    )
    .await
    .unwrap();
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    assert_eq!(status(&f.pool, &cold).await, "archived");
    assert_eq!(status(&f.pool, &woken).await, "active");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_source_kept_open_keeps_its_children_and_a_failed_move_changes_nothing() {
    let Some(f) = fixture("followup_op_children_stay").await else { return };
    let five = five_children(&f).await;
    let gone = Uuid::new_v4().to_string();
    let left = cctui_server_sessions::handover::archive_superseded(
        &f.state,
        &f.source,
        &gone,
        cctui_proto::adapter::RemoveInitiator::Automatic,
        cctui_server_kernel::events::Actor::System,
    )
    .await;
    assert!(!left.archived && left.error.is_some(), "{left:?}");

    let (op, _) = follow_up(&f).await;
    sqlx::query("UPDATE session_followup_ops SET archive_source = false WHERE id = $1")
        .bind(op.id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(settle(&f.state, op.id).await.unwrap());
    for id in [&f.source, &five.working, &five.asking, &five.warm, &five.cold, &five.pinned] {
        assert_eq!(status(&f.pool, id).await, "active");
    }
    for id in [&five.working, &five.asking, &five.warm, &five.cold, &five.pinned] {
        assert_eq!(parent_of(&f.pool, id).await.as_deref(), Some(f.source.as_str()));
    }
    cleanup(&f).await;
}

/// Its result was ready while its parent was being replaced.
#[tokio::test]
async fn a_result_for_an_archived_parent_reaches_the_followup() {
    let Some(f) = fixture("followup_op_late_result").await else { return };
    let child = child_of(&f, &f.source, "idle", serde_json::json!({})).await;
    let next = child_of(&f, &f.source, "active", serde_json::json!({"relation": "followup"})).await;
    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    let reached =
        cctui_server_dispatch::child_exec::deliver_completion(&f.state, f.user, &child, "done")
            .await
            .unwrap();
    assert_eq!(reached, next);
    assert!(rx.try_recv().is_ok());
    cleanup(&f).await;
}

#[tokio::test]
async fn a_followup_from_the_spawn_dialog_takes_the_children_over() {
    let Some(f) = fixture("followup_op_dialog").await else { return };
    let working = child_of(&f, &f.source, "active", serde_json::json!({})).await;
    let to = session(&f.pool, f.user, f.machine).await;
    let mut req: cctui_proto::api::SpawnRequest = serde_json::from_value(serde_json::json!({
        "machine_id": f.machine, "working_dir": "/w", "relation": "followup",
        "parent_session_id": f.source, "archive_source": true
    }))
    .unwrap();
    cctui_server_sessions::followup::remember_intent(&f.pool, &to, &req).await;
    let op = cctui_server_sessions::followup::claim_intent(&f.pool, &to, None).await;
    super::launched_from_dialog(&f.state, op.expect("the launch asked for the archive"));
    for _ in 0..200 {
        if status(&f.pool, &f.source).await == "archived" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(status(&f.pool, &f.source).await, "archived");
    assert_eq!(status(&f.pool, &working).await, "active");
    assert_eq!(parent_of(&f.pool, &working).await.as_deref(), Some(to.as_str()));

    req.archive_source = false;
    let kept = session(&f.pool, f.user, f.machine).await;
    cctui_server_sessions::followup::remember_intent(&f.pool, &kept, &req).await;
    assert_eq!(cctui_server_sessions::followup::claim_intent(&f.pool, &kept, None).await, None);
    cleanup(&f).await;
}

/// The server that saw the follow-up register, or was archiving its source, is
/// gone.
#[tokio::test]
async fn an_archive_a_dead_server_left_is_finished_from_the_database() {
    let Some(f) = fixture("followup_op_dead_server").await else { return };
    let _alone = SWEEPS.lock().await;
    let to = session(&f.pool, f.user, f.machine).await;
    let req: cctui_proto::api::SpawnRequest = serde_json::from_value(serde_json::json!({
        "machine_id": f.machine, "working_dir": "/w", "relation": "followup",
        "parent_session_id": f.source, "archive_source": true
    }))
    .unwrap();
    cctui_server_sessions::followup::remember_intent(&f.pool, &to, &req).await;
    let op = cctui_server_sessions::followup::claim_intent(&f.pool, &to, None).await.unwrap();
    let age = async |settled: Option<i32>| {
        sqlx::query(
            "UPDATE session_followup_ops SET registered_at = now() - interval '20 minutes', \
                    settled_at = now() - make_interval(mins => $2) WHERE id = $1",
        )
        .bind(op)
        .bind(settled)
        .execute(&f.pool)
        .await
        .unwrap();
    };
    age(Some(1)).await;
    super::sweep(&f.state).await;
    assert_eq!(status(&f.pool, &f.source).await, "active", "another server is at it");
    age(Some(10)).await;
    super::sweep(&f.state).await;
    assert_eq!(status(&f.pool, &f.source).await, "archived", "its holder died");

    sqlx::query("UPDATE sessions SET status = 'active' WHERE id = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    super::sweep(&f.state).await;
    assert_eq!(status(&f.pool, &f.source).await, "active", "reopened by its user: left alone");
    sqlx::query("UPDATE session_followup_ops SET archived = false WHERE id = $1")
        .bind(op)
        .execute(&f.pool)
        .await
        .unwrap();
    age(None).await;
    super::sweep(&f.state).await;
    assert_eq!(status(&f.pool, &f.source).await, "archived", "nobody had begun");
    cleanup(&f).await;
}

/// Its turn is over, but it is not: a wake it set itself, a message scheduled for
/// it, or the answer to what it asked is still to come.
#[tokio::test]
async fn a_child_with_a_wake_or_a_message_to_come_is_still_running() {
    let Some(f) = fixture("followup_op_due_child").await else { return };
    finish(&f, &f.source).await;
    let done = child_of(&f, &f.source, "idle", serde_json::json!({})).await;
    last_turn(&f, &done, 90).await;
    let timed = child_of(&f, &f.source, "idle", serde_json::json!({})).await;
    let in_an_hour = chrono::Utc::now() + chrono::Duration::hours(1);
    assert!(
        cctui_server_sessions::keepalive::arm_timer(&f.pool, &timed, in_an_hour, "look again")
            .await
            .unwrap()
    );
    let scheduled = child_of(&f, &f.source, "idle", serde_json::json!({})).await;
    sqlx::query(
        "WITH lane AS (INSERT INTO inbox_lanes (user_id, key, session_id) \
                       VALUES ($2, 'session:' || $1, $1) RETURNING id) \
         INSERT INTO inbox_events (lane_id, user_id, source, body, not_before, next_attempt_at) \
         SELECT id, $2, 'schedule', 'go on', $3, $3 FROM lane",
    )
    .bind(&scheduled)
    .bind(f.user)
    .bind(in_an_hour)
    .execute(&f.pool)
    .await
    .unwrap();

    let asking = child_of(&f, &f.source, "idle", serde_json::json!({})).await;
    for (id, status) in [(&done, "result"), (&asking, "needs_input")] {
        sqlx::query(
            "INSERT INTO session_outcomes (session_id, status, headline, source) \
             VALUES ($1, $2, 'x', 'tool')",
        )
        .bind(id)
        .bind(status)
        .execute(&f.pool)
        .await
        .unwrap();
    }

    let op = begun(&f, FollowupReason::Auto, "go on").await;
    let to = launched_to(&f, &op).await;
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(settle(&f.state, op.id).await.unwrap());

    assert_eq!(status(&f.pool, &done).await, "archived");
    for id in [&timed, &scheduled, &asking] {
        assert_eq!(status(&f.pool, id).await, "active");
        assert_eq!(parent_of(&f.pool, id).await.as_deref(), Some(to.as_str()));
    }
    cleanup(&f).await;
}

#[tokio::test]
async fn a_followup_skips_the_names_of_open_sessions() {
    let Some(f) = fixture("followup_op_free_name").await else { return };
    for (name, status) in [("triage 2", "active"), ("triage 3", "active"), ("triage 4", "archived")]
    {
        let id = session(&f.pool, f.user, f.machine).await;
        sqlx::query("UPDATE sessions SET session_name = $2, status = $3 WHERE id = $1")
            .bind(&id)
            .bind(name)
            .bind(status)
            .execute(&f.pool)
            .await
            .unwrap();
    }
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();

    let mut rx = daemon.await.unwrap();
    let Some(cctui_proto::ws::DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { spec, .. } = *command else {
        panic!("expected a spawn")
    };
    assert_eq!(spec.name.as_deref(), Some("triage 4"));
    cleanup(&f).await;
}
