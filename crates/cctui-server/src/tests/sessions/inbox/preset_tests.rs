use cctui_proto::api::presets::SpawnTemplate;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::Source;
use super::claim::{BatchEvent, ClaimedLane, LaneFilter, OVERDUE, claim_lanes, drop_overdue};
use super::deliver::deliver_due;
use super::preset::{
    DISPATCHER_GONE, MACHINE_GONE, Plan, Preset, Resolved, UNDELIVERED, instruction, lane, resolve,
    run_labels, spawn_prompt,
};
use super::store::{NewEvent, insert_event};
use crate::state::AppState;
use cctui_server_sessions::preset_runs::{self, StartedBy};
use cctui_server_sessions::presets::test_support::{Owner, seed_owner};

fn preset(machine: bool) -> Preset {
    Preset {
        id: None,
        user_id: Uuid::nil(),
        name: "triage".into(),
        prompt: "triage the queue\n".into(),
        machine_id: machine.then(Uuid::nil),
        working_dir: machine.then(|| "/w".to_owned()),
        adapter_id: machine.then(|| "claude-code".to_owned()),
        model: None,
        permission_mode: machine.then(|| "ask".to_owned()),
        account_name: None,
        pool_name: None,
        no_account: false,
        profile: (!machine).then(|| "tonbo".to_owned()),
        fresh_secs: 900,
        on_stale: "followup".into(),
        notify_url: (!machine).then(|| "https://n8n.example/hook".to_owned()),
        machine_live: machine,
        dispatcher_name: (!machine).then(|| "kube".to_owned()),
        sealed_env: None,
        sealed_prompt: None,
        template: sqlx::types::Json(SpawnTemplate::default()),
        writer_key_id: None,
        writer_scopes: None,
    }
}

async fn pool(name: &str) -> Option<PgPool> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    Some(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db"),
    )
}

async fn grant_dispatch(pool: &PgPool, user: Uuid) {
    sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'read'), ($1, 'spawn'), ($1, 'dispatch')")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

async fn machine_preset(pool: &PgPool, owner: &Owner) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO presets (user_id, name, prompt, machine_id, working_dir, adapter_id) \
         VALUES ($1, $2, 'triage', $3, '/w', 'claude-code') RETURNING id",
    )
    .bind(owner.user)
    .bind(format!("m-{}", Uuid::new_v4()))
    .bind(owner.machine)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn container_preset(pool: &PgPool, owner: &Owner) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO presets (user_id, name, prompt, dispatcher_id, profile) \
         VALUES ($1, $2, 'triage', $3, 'tonbo') RETURNING id",
    )
    .bind(owner.user)
    .bind(format!("c-{}", Uuid::new_v4()))
    .bind(owner.dispatcher)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn add_event(pool: &PgPool, lane_id: Uuid, user: Uuid) -> Uuid {
    insert_event(
        pool,
        &NewEvent {
            lane_id,
            user_id: user,
            source: Source::Schedule,
            source_id: Some(&Uuid::new_v4().to_string()),
            body: "nightly run",
            payload: None,
            not_before: None,
            expires_at: None,
        },
    )
    .await
    .unwrap()
    .id
}

type EventRow = (String, i32, Option<Uuid>, Option<String>, Option<String>, Option<String>);

async fn event_row(pool: &PgPool, id: Uuid) -> EventRow {
    sqlx::query_as(
        "SELECT status, attempts, batch_id, last_error, delivered_as, delivered_session_id \
         FROM inbox_events WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn launches(pool: &PgPool, machine: Uuid) -> Vec<(Uuid, String)> {
    sqlx::query_as("SELECT command_id, state FROM machine_launches WHERE machine_id = $1")
        .bind(machine)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn record_launch(pool: &PgPool, owner: &Owner, command: Uuid, state: &str) -> String {
    let session_id = format!("pre-{command}");
    sqlx::query(
        "INSERT INTO machine_launches (command_id, session_id, machine_id, user_id, \
             acting_user_id, adapter_id, working_dir, state) \
         VALUES ($1, $2, $3, $4, $4, 'claude-code', '/w', $5)",
    )
    .bind(command)
    .bind(&session_id)
    .bind(owner.machine)
    .bind(owner.user)
    .bind(state)
    .execute(pool)
    .await
    .unwrap();
    session_id
}

async fn strand(pool: &PgPool, event: Uuid, batch: Uuid) {
    sqlx::query("UPDATE inbox_events SET batch_id = $2 WHERE id = $1")
        .bind(event)
        .bind(batch)
        .execute(pool)
        .await
        .unwrap();
}

const fn only(lane_id: Uuid) -> LaneFilter {
    LaneFilter { lane: Some(lane_id), machine: None }
}

#[tokio::test]
async fn a_delivery_error_retries_under_a_fresh_batch_and_the_launch_is_keyed_by_the_batch() {
    let Some(pool) = pool("inbox_preset_delivery_error").await else { return };
    let owner = seed_owner(&pool, "preset-undelivered").await;
    grant_dispatch(&pool, owner.user).await;
    let preset_id = machine_preset(&pool, &owner).await;
    let lane_id = lane(&pool, owner.user, preset_id, "ci").await.unwrap();
    let event = add_event(&pool, lane_id, owner.user).await;
    let batch = Uuid::new_v4();
    strand(&pool, event, batch).await;

    deliver_due(&AppState::for_test(pool.clone()), 1, only(lane_id)).await;

    assert_eq!(launches(&pool, owner.machine).await, [(batch, "delivery_failed".to_owned())]);
    let (status, attempts, batch_after, error, ..) = event_row(&pool, event).await;
    assert_eq!((status.as_str(), attempts, batch_after), ("pending", 1, None));
    assert!(error.is_some(), "the delivery error is kept");
}

#[tokio::test]
async fn a_launch_already_recorded_for_the_batch_is_not_sent_again() {
    let Some(pool) = pool("inbox_preset_already_launched").await else { return };
    let owner = seed_owner(&pool, "preset-launched").await;
    grant_dispatch(&pool, owner.user).await;
    let preset_id = machine_preset(&pool, &owner).await;
    let lane_id = lane(&pool, owner.user, preset_id, "ci").await.unwrap();
    let event = add_event(&pool, lane_id, owner.user).await;
    let batch = Uuid::new_v4();
    strand(&pool, event, batch).await;
    let session_id = record_launch(&pool, &owner, batch, "delivered").await;

    deliver_due(&AppState::for_test(pool.clone()), 1, only(lane_id)).await;

    assert_eq!(launches(&pool, owner.machine).await.len(), 1, "no second launch");
    let (status, _, _, _, delivered_as, delivered_to) = event_row(&pool, event).await;
    assert_eq!(status, "delivered");
    assert_eq!(delivered_as.as_deref(), Some("spawn"));
    assert_eq!(delivered_to, Some(session_id));
    let followed: Option<Uuid> =
        sqlx::query_scalar("SELECT spawn_command_id FROM inbox_lanes WHERE id = $1")
            .bind(lane_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(followed, Some(batch), "the lane follows the spawn it launched");
}

#[tokio::test]
async fn an_earlier_undelivered_attempt_dissolves_the_batch_without_sending() {
    let Some(pool) = pool("inbox_preset_undelivered_prior").await else { return };
    let owner = seed_owner(&pool, "preset-prior").await;
    grant_dispatch(&pool, owner.user).await;
    let preset_id = machine_preset(&pool, &owner).await;
    let lane_id = lane(&pool, owner.user, preset_id, "ci").await.unwrap();
    let event = add_event(&pool, lane_id, owner.user).await;
    let batch = Uuid::new_v4();
    strand(&pool, event, batch).await;
    record_launch(&pool, &owner, batch, "delivery_failed").await;

    deliver_due(&AppState::for_test(pool.clone()), 1, only(lane_id)).await;

    assert_eq!(launches(&pool, owner.machine).await.len(), 1, "nothing sent this time");
    let (status, attempts, batch_after, error, ..) = event_row(&pool, event).await;
    assert_eq!((status.as_str(), attempts, batch_after), ("pending", 1, None));
    assert_eq!(error.as_deref(), Some(UNDELIVERED));
}

#[tokio::test]
async fn a_preset_whose_machine_or_dispatcher_is_gone_dead_letters() {
    let Some(pool) = pool("inbox_preset_target_gone").await else { return };
    let owner = seed_owner(&pool, "preset-gone").await;
    grant_dispatch(&pool, owner.user).await;
    let machine_lane =
        lane(&pool, owner.user, machine_preset(&pool, &owner).await, "a").await.unwrap();
    let container_lane =
        lane(&pool, owner.user, container_preset(&pool, &owner).await, "b").await.unwrap();
    let on_machine = add_event(&pool, machine_lane, owner.user).await;
    let on_container = add_event(&pool, container_lane, owner.user).await;
    sqlx::query("UPDATE machines SET revoked_at = now() WHERE id = $1")
        .bind(owner.machine)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE dispatchers SET deleted_at = now() WHERE id = $1")
        .bind(owner.dispatcher)
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::for_test(pool.clone());
    deliver_due(&state, 1, only(machine_lane)).await;
    deliver_due(&state, 1, only(container_lane)).await;

    let (status, _, _, error, ..) = event_row(&pool, on_machine).await;
    assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(MACHINE_GONE)));
    let (status, _, _, error, ..) = event_row(&pool, on_container).await;
    assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(DISPATCHER_GONE)));
    assert!(launches(&pool, owner.machine).await.is_empty());
}

fn spawning_lane(lane_id: Uuid, user: Uuid, command: Uuid) -> ClaimedLane {
    ClaimedLane {
        id: lane_id,
        user_id: user,
        key: "preset".into(),
        preset_id: Some(Uuid::nil()),
        session_id: None,
        session_status: None,
        spawn_command_id: Some(command),
        claim_token: Uuid::nil(),
    }
}

#[tokio::test]
async fn a_chain_followup_stages_the_same_file_as_the_webui_path() {
    use axum::extract::{Path, Query, State};
    use axum::{Extension, Json};

    let Some(pool) = pool("inbox_preset_chain_followup").await else { return };
    let (user, root) = cctui_server_kernel::test_support::seed_session(&pool, "preset-chain").await;
    let parent = format!("{root}-next");
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id, parent_id, metadata) \
         SELECT $2, machine_id, machine_uuid, user_id, working_dir, 'active', adapter_id, $1, \
         jsonb_build_object('relation', 'followup') FROM sessions WHERE id = $1",
    )
    .bind(&root)
    .bind(&parent)
    .execute(&pool)
    .await
    .unwrap();
    let ask_a = format!("the root ask {}", "a".repeat(10 * 1024));
    let mut rows = vec![(root.as_str(), json!({"role": "user", "text": &ask_a}))];
    for i in 0..150 {
        let text = format!("<root-{i:03}>");
        rows.push(if i % 2 == 0 {
            (root.as_str(), json!({"role": "assistant", "text": text, "message_id": "m"}))
        } else {
            (root.as_str(), json!({"role": "user", "text": text}))
        });
    }
    rows.push((parent.as_str(), json!({"role": "user", "text": "ask B"})));
    for (sid, payload) in rows {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload) \
             VALUES ($1, 'message', $2)",
        )
        .bind(sid)
        .bind(payload)
        .execute(&pool)
        .await
        .unwrap();
    }
    let ask = instruction(&preset(true), "[cctui inbox: 1 event]\n1. (schedule, x) nightly");
    let out =
        spawn_prompt(&pool, &Plan::Followup { parent: parent.clone() }, ask.clone()).await.unwrap();

    let ctx = cctui_server_kernel::auth::AuthContext {
        user_id: user,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: std::collections::BTreeSet::new(),
        expires_at: None,
    };
    let q =
        cctui_server_sessions::brief::BriefQuery { chain: Some("1".into()), ..Default::default() };
    let state = AppState::for_test(pool.clone());
    let Json(served) = cctui_server_sessions::brief::session_brief(
        State(state),
        Extension(ctx),
        Path(parent.clone()),
        Query(q),
    )
    .await
    .map_err(|(status, _)| status)
    .expect("chain brief");
    assert_eq!(out, cctui_server_sessions::followup::followup_from_brief(&served, &ask));

    let file = out.file.clone().expect("a chain always ships the file");
    assert!(file.contains(&ask_a), "the root ask arrives whole");
    for i in [0, 100, 149] {
        assert_eq!(file.matches(&format!("<root-{i:03}>")).count(), 1, "root turn {i}");
    }
    assert!(out.prompt.contains(cctui_server_sessions::brief::BRIEF_FILE_NAME));
    assert!(out.prompt.ends_with(&ask));
    let (encoded, raw) = super::preset::brief_upload(file.clone());
    assert_eq!(encoded.name, cctui_server_sessions::brief::BRIEF_FILE_NAME);
    assert_eq!(raw.name, cctui_server_sessions::brief::BRIEF_FILE_NAME);
    assert_eq!(&raw.bytes[..], file.as_bytes());

    let all = [parent, root];
    sqlx::query("DELETE FROM stream_events WHERE session_id = ANY($1)")
        .bind(&all[..])
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM sessions WHERE id = ANY($1)").bind(&all[..]).execute(&pool).await.ok();
}

async fn archived_session_lane(pool: &PgPool, name: &str) -> (Owner, String, Uuid) {
    let (user, sid) = cctui_server_kernel::test_support::seed_session(pool, name).await;
    let machine: Uuid = sqlx::query_scalar(
        "UPDATE sessions SET status = 'archived', session_name = 'worker' WHERE id = $1 \
         RETURNING machine_uuid",
    )
    .bind(&sid)
    .fetch_one(pool)
    .await
    .unwrap();
    grant_dispatch(pool, user).await;
    let lane_id = super::store::session_lane(pool, user, &sid).await.unwrap();
    (Owner { user, machine, dispatcher: Uuid::nil() }, sid, lane_id)
}

async fn timer_event(pool: &PgPool, lane_id: Uuid, user: Uuid, parent: Option<&str>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, parent_session_id) \
         VALUES ($1, $2, 'timer', 'check the CI run', $3) RETURNING id",
    )
    .bind(lane_id)
    .bind(user)
    .bind(parent)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn lane_follow(pool: &PgPool, lane_id: Uuid) -> (Option<String>, Option<Uuid>) {
    sqlx::query_as("SELECT session_id, spawn_command_id FROM inbox_lanes WHERE id = $1")
        .bind(lane_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn stale_archived_inbox_events_never_launch_a_followup() {
    let Some(pool) = pool("inbox_stale_archived").await else { return };
    let state = AppState::for_test(pool.clone());
    for (name, source, tempo, agent_state, hours, names_parent) in [
        ("old-timer", "timer", "idle", "working", 48, true),
        ("old-approval", "approval", "active", "done", 400, true),
        ("old-human", "human", "active", "done", 470, false),
        ("old-idle", "timer", "idle", "done", 48, true),
    ] {
        let (owner, sid, lane_id) = archived_session_lane(&pool, name).await;
        sqlx::query("UPDATE sessions SET tempo = $2, agent_state = $3 WHERE id = $1")
            .bind(&sid)
            .bind(tempo)
            .bind(agent_state)
            .execute(&pool)
            .await
            .unwrap();
        let event: Uuid = sqlx::query_scalar(
            "INSERT INTO inbox_events
                 (lane_id, user_id, source, body, parent_session_id, not_before)
             VALUES ($1, $2, $3, 'stale instruction', $4, now() - make_interval(hours => $5))
             RETURNING id",
        )
        .bind(lane_id)
        .bind(owner.user)
        .bind(source)
        .bind(names_parent.then_some(sid.as_str()))
        .bind(hours)
        .fetch_one(&pool)
        .await
        .unwrap();

        deliver_due(&state, 1, only(lane_id)).await;

        assert!(launches(&pool, owner.machine).await.is_empty(), "{name}");
        let (status, _, _, error, ..) = event_row(&pool, event).await;
        let why = if source == "human" { "session archived before delivery" } else { OVERDUE };
        assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(why)), "{name}");
        let mut told = 0_i64;
        for _ in 0..100 {
            told = sqlx::query_scalar(
                "SELECT count(*) FROM notifications \
                  WHERE user_id = $1 AND body LIKE '%' || $2 || '%'",
            )
            .bind(owner.user)
            .bind(why)
            .fetch_one(&pool)
            .await
            .unwrap();
            if told > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(told, 1, "{name}: its owner is told");
    }
}

#[tokio::test]
async fn a_future_timer_follows_an_automatically_archived_session_once() {
    use cctui_proto::adapter::AdapterCommand;
    use cctui_proto::ws::DaemonFrameDown;
    use cctui_server_sessions::inbox::timer::{Accepted, TimerRequest, archive, schedule};

    let Some(pool) = pool("inbox_future_archived_timer").await else { return };
    let (owner, sid, lane_id) = archived_session_lane(&pool, "future-timer").await;
    sqlx::query("UPDATE sessions SET status = 'active' WHERE id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    let expired_timer = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    sqlx::query("UPDATE inbox_events SET not_before = now() - interval '2 days' WHERE id = $1")
        .bind(expired_timer)
        .execute(&pool)
        .await
        .unwrap();
    let state = AppState::for_test(pool.clone());
    let request = TimerRequest {
        delay_secs: 7200,
        prompt: "fresh timer marker".into(),
        tool_use_id: "toolu_fresh_wake".into(),
    };
    let Accepted::Event { event_id, archives: true, .. } =
        schedule(&state, &sid, &request, chrono::Utc::now()).await.unwrap().unwrap()
    else {
        panic!("this timer should archive its session");
    };
    assert!(archive(&state, &sid).await.unwrap());

    deliver_due(&state, 1, only(lane_id)).await;
    assert!(launches(&pool, owner.machine).await.is_empty());
    assert_eq!(event_row(&pool, event_id).await.0, "pending");

    sqlx::query(
        "UPDATE inbox_events SET not_before = now() - interval '1 second',
              next_attempt_at = now(), created_at = now() - interval '3 days' WHERE id = $1",
    )
    .bind(event_id)
    .execute(&pool)
    .await
    .unwrap();
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));
    deliver_due(&state, 1, only(lane_id)).await;
    deliver_due(&state, 1, only(lane_id)).await;

    let mut rx = tokio::time::timeout(std::time::Duration::from_secs(3), daemon)
        .await
        .expect("the daemon got the follow-up request")
        .unwrap();
    let Ok(DaemonFrameDown::Command { command, .. }) = rx.try_recv() else {
        panic!("the fresh timer should launch a follow-up");
    };
    assert!(matches!(*command, AdapterCommand::Spawn { .. }));
    assert!(rx.try_recv().is_err(), "only one spawn was sent");
    assert_eq!(launches(&pool, owner.machine).await.len(), 1);
    let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "archived");
    let (status, _, _, error, ..) = event_row(&pool, expired_timer).await;
    assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(OVERDUE)));
    let (status, _, _, _, delivered_as, delivered_to) = event_row(&pool, event_id).await;
    assert_eq!((status.as_str(), delivered_as.as_deref()), ("delivered", Some("followup")));
    let followup_id = delivered_to.expect("the timer names the new session");
    let (_, spawn) = lane_follow(&pool, lane_id).await;
    let spawn = spawn.expect("the lane waits for the follow-up to register");
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status,
              adapter_id) VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code')",
    )
    .bind(&followup_id)
    .bind(owner.machine)
    .bind(owner.user)
    .execute(&pool)
    .await
    .unwrap();
    let following = ClaimedLane {
        key: format!("session:{sid}"),
        preset_id: None,
        ..spawning_lane(lane_id, owner.user, spawn)
    };
    assert_eq!(resolve(&pool, &following).await.unwrap(), Resolved::Wait);
    assert_eq!(lane_follow(&pool, lane_id).await, (Some(followup_id), None));
    deliver_due(&state, 1, only(lane_id)).await;
    assert!(rx.try_recv().is_err(), "the follow-up does not receive the stale timer");
    let (status, _, _, error, ..) = event_row(&pool, expired_timer).await;
    assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(OVERDUE)));
}

#[tokio::test]
async fn a_wake_ends_with_its_session_only_when_somebody_else_archives_it() {
    use cctui_proto::adapter::RemoveInitiator;
    use cctui_server_kernel::state_events::Actor;
    use cctui_server_sessions::routes::sessions::archive_one;
    use cctui_server_sessions::undo_window::PendingTeardowns;

    let Some(pool) = pool("inbox_wake_of_an_archived").await else { return };
    let state = AppState::for_test(pool.clone());
    for (who, status) in [
        ("another-session", "cancelled"),
        ("itself", "pending"),
        ("reaper", "pending"),
        ("person", "pending"),
    ] {
        let (owner, sid, lane_id) = archived_session_lane(&pool, &format!("wake-{who}")).await;
        sqlx::query("UPDATE sessions SET status = 'active' WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .unwrap();
        let wake = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
        let (initiator, actor) = match who {
            "another-session" => {
                (RemoveInitiator::Automatic, Actor::Agent(Uuid::new_v4().to_string()))
            }
            "itself" => (RemoveInitiator::Automatic, Actor::Agent(sid.clone())),
            "reaper" => (RemoveInitiator::Automatic, Actor::Reaper),
            _ => (RemoveInitiator::User, Actor::User(owner.user)),
        };

        archive_one(&state, &sid, false, initiator, actor).await.unwrap();

        assert_eq!(event_row(&pool, wake).await.0, status, "archived by {who}");
        let undone = PendingTeardowns::global().cancel(&sid);
        assert_eq!(undone, who == "person", "an undo finds the wake where it was");
    }
}

#[tokio::test]
async fn a_timer_for_an_archived_session_follows_it_up_under_the_batch_key() {
    let Some(pool) = pool("inbox_session_followup_spawn").await else { return };
    let (owner, sid, lane_id) = archived_session_lane(&pool, "timer-followup").await;
    let event = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    let batch = Uuid::new_v4();
    strand(&pool, event, batch).await;

    deliver_due(&AppState::for_test(pool.clone()), 1, only(lane_id)).await;

    assert_eq!(
        launches(&pool, owner.machine).await,
        [(batch, "delivery_failed".to_owned())],
        "a follow-up spawn was attempted under the batch id"
    );
    let (status, attempts, batch_after, error, ..) = event_row(&pool, event).await;
    assert_eq!((status.as_str(), attempts, batch_after), ("pending", 1, None), "retried, not dead");
    assert!(error.is_some());
    assert_eq!(lane_follow(&pool, lane_id).await, (Some(sid), None), "nothing launched yet");
}

#[tokio::test]
async fn a_launched_session_follow_up_is_delivered_and_the_lane_follows_it() {
    let Some(pool) = pool("inbox_session_followup_follow").await else { return };
    let (owner, sid, lane_id) = archived_session_lane(&pool, "timer-follow").await;
    let event = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    let batch = Uuid::new_v4();
    strand(&pool, event, batch).await;
    let new_session = record_launch(&pool, &owner, batch, "delivered").await;

    deliver_due(&AppState::for_test(pool.clone()), 1, only(lane_id)).await;

    assert_eq!(launches(&pool, owner.machine).await.len(), 1, "not sent again");
    let (status, _, _, _, delivered_as, delivered_to) = event_row(&pool, event).await;
    assert_eq!(status, "delivered");
    assert_eq!(delivered_as.as_deref(), Some("followup"));
    assert_eq!(delivered_to, Some(new_session.clone()));
    assert_eq!(lane_follow(&pool, lane_id).await, (None, Some(batch)));

    let claimed = claim_lanes(&pool, 10, only(lane_id)).await.unwrap();
    assert!(claimed.is_empty(), "no due events left");
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id) VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code')",
    )
    .bind(&new_session)
    .bind(owner.machine)
    .bind(owner.user)
    .execute(&pool)
    .await
    .unwrap();
    let following = spawning_lane(lane_id, owner.user, batch);
    let following = ClaimedLane { preset_id: None, ..following };
    assert_eq!(super::deliver::route(&following), super::deliver::Route::Following);
    assert_eq!(resolve(&pool, &following).await.unwrap(), Resolved::Wait);
    assert_eq!(lane_follow(&pool, lane_id).await, (Some(new_session), None), "adopted");
}

#[tokio::test]
async fn an_archived_session_lane_without_a_parent_still_dead_letters() {
    let Some(pool) = pool("inbox_session_no_parent_dead").await else { return };
    let (owner, _, lane_id) = archived_session_lane(&pool, "timer-orphan").await;
    let event = timer_event(&pool, lane_id, owner.user, None).await;

    deliver_due(&AppState::for_test(pool.clone()), 1, only(lane_id)).await;

    let (status, _, _, error, ..) = event_row(&pool, event).await;
    assert_eq!(
        (status.as_str(), error.as_deref()),
        ("dead", Some("session archived before delivery"))
    );
    assert!(launches(&pool, owner.machine).await.is_empty());
}

fn batch_event(user: Uuid, source: &str) -> BatchEvent {
    BatchEvent {
        seq: 1,
        user_id: user,
        source: source.into(),
        body: "run".into(),
        sealed_body: None,
        parent_session_id: None,
        attempts: 0,
        batch_id: Uuid::new_v4(),
        created_at: chrono::Utc::now(),
        not_before: chrono::Utc::now(),
        claim_token: Uuid::nil(),
    }
}

#[tokio::test]
async fn a_scheduled_or_webhook_run_is_labelled_with_its_preset_name() {
    let Some(pool) = pool("inbox_preset_run_label").await else { return };
    let owner = seed_owner(&pool, "preset-label").await;
    let state = AppState::for_test(pool.clone());
    let named = Preset { user_id: owner.user, name: "Nightly Triage".into(), ..preset(true) };

    let first = run_labels(&state, &named, &[batch_event(owner.user, "schedule")]).await;
    assert_eq!(first.len(), 1);
    let renamed = Preset { name: "nightly triage".into(), ..named.clone() };
    let again = run_labels(&state, &renamed, &[batch_event(owner.user, "webhook")]).await;
    assert_eq!(again, first, "one label per preset name, whatever its case");
    let labels: Vec<(String, Uuid)> =
        sqlx::query_as("SELECT name, user_id FROM labels WHERE id::text = $1")
            .bind(&first[0])
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(labels, [("Nightly Triage".to_owned(), owner.user)]);

    for source in ["n8n", "human", "timer"] {
        let none = run_labels(&state, &named, &[batch_event(owner.user, source)]).await;
        assert!(none.is_empty(), "{source}");
    }
}

#[tokio::test]
async fn a_machine_preset_with_env_fires_a_spawn_carrying_it() {
    use cctui_proto::api::presets::{EnvValues, LaunchPresetRequest};
    let Some(pool) = pool("inbox_preset_env_fire").await else { return };
    cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
    let owner = seed_owner(&pool, "preset-env").await;
    grant_dispatch(&pool, owner.user).await;
    let req = LaunchPresetRequest {
        name: format!("env-{}", Uuid::new_v4()),
        prompt: "read the feed".into(),
        machine_id: Some(owner.machine),
        working_dir: Some("/w".into()),
        no_account: true,
        env: Some(EnvValues(std::collections::BTreeMap::from([(
            "MINIFLUX_TOKEN".to_owned(),
            "feed-t0ken".to_owned(),
        )]))),
        ..LaunchPresetRequest::default()
    };
    let valid = cctui_server_sessions::presets::validate(&req).unwrap();
    let preset =
        cctui_server_sessions::presets::store::create(&pool, owner.user, &valid).await.unwrap();
    assert_eq!(preset.env_keys, ["MINIFLUX_TOKEN"]);
    let lane_id = lane(&pool, owner.user, preset.id, "ci").await.unwrap();
    let event = add_event(&pool, lane_id, owner.user).await;
    let state = AppState::for_test(pool.clone());
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));

    deliver_due(&state, 1, only(lane_id)).await;

    let (status, _, _, error, delivered_as, _) = event_row(&pool, event).await;
    let delivered = (status.as_str(), delivered_as.as_deref());
    assert_eq!(delivered, ("delivered", Some("spawn")), "{error:?}");
    let mut rx = daemon.await.unwrap();
    let Some(cctui_proto::ws::DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { spec, .. } = *command else {
        panic!("expected a spawn")
    };
    assert_eq!(spec.env.get("MINIFLUX_TOKEN").map(String::as_str), Some("feed-t0ken"));
}

#[tokio::test]
async fn a_schedule_fires_a_spawn_with_its_effort_labels_and_files() {
    use cctui_proto::api::presets::LaunchPresetRequest;
    let Some(pool) = pool("inbox_preset_template_fire").await else { return };
    cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
    let owner = seed_owner(&pool, "preset-template").await;
    grant_dispatch(&pool, owner.user).await;
    let label: Uuid = sqlx::query_scalar(
        "INSERT INTO labels (name, color, user_id) VALUES ('digest', '120', $1) RETURNING id",
    )
    .bind(owner.user)
    .fetch_one(&pool)
    .await
    .unwrap();
    let req = LaunchPresetRequest {
        name: format!("tpl-{}", Uuid::new_v4()),
        prompt: "summarise the attached brief".into(),
        machine_id: Some(owner.machine),
        working_dir: Some("/w".into()),
        no_account: true,
        template: Some(SpawnTemplate {
            effort: Some("high".into()),
            label_ids: vec![label.to_string()],
            ..SpawnTemplate::default()
        }),
        ..LaunchPresetRequest::default()
    };
    let valid = cctui_server_sessions::presets::validate(&req).unwrap();
    let preset =
        cctui_server_sessions::presets::store::create(&pool, owner.user, &valid).await.unwrap();
    let brief = cctui_server_sessions::uploads::RawUpload {
        name: "brief.md".into(),
        bytes: b"# the brief".to_vec().into(),
        content_type: Some("text/markdown".into()),
        stored: None,
    };
    let stored = cctui_server_sessions::presets::store::set_files::<crate::state::AppState>(
        &pool,
        Some(owner.user),
        preset.id,
        &[brief],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(stored.template.attachment_names, ["brief.md"]);
    assert_eq!(stored.template.effort.as_deref(), Some("high"));
    let lane_id = lane(&pool, owner.user, preset.id, "ci").await.unwrap();
    let event = add_event(&pool, lane_id, owner.user).await;
    let state = AppState::for_test(pool.clone());
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));

    deliver_due(&state, 1, only(lane_id)).await;

    let (status, _, _, error, _, _) = event_row(&pool, event).await;
    assert_eq!(status, "delivered", "{error:?}");
    let mut rx = daemon.await.unwrap();
    let Some(cctui_proto::ws::DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { spec, session_id, .. } = *command else {
        panic!("expected a spawn")
    };
    assert_eq!(spec.effort.as_deref(), Some("high"));
    assert!(spec.bootstrap.to_string().contains("brief.md"), "{}", spec.bootstrap);
    let key = session_id.expect("a spawn key").to_string();
    let intents: Vec<Uuid> =
        sqlx::query_scalar("SELECT label_ids FROM session_label_intents WHERE spawn_key = $1")
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(intents.contains(&label), "{intents:?}");
}

/// Recorded before the dispatcher is asked, so none needs to answer.
#[tokio::test]
async fn a_scheduled_container_run_carries_its_presets_name_as_a_label() {
    let Some(pool) = pool("inbox_preset_container_label").await else { return };
    let owner = seed_owner(&pool, "preset-container-label").await;
    grant_dispatch(&pool, owner.user).await;
    let preset_id = container_preset(&pool, &owner).await;
    let lane_id = lane(&pool, owner.user, preset_id, "ci").await.unwrap();
    let event = add_event(&pool, lane_id, owner.user).await;
    let batch = Uuid::new_v4();
    strand(&pool, event, batch).await;
    let mut state = AppState::for_test(pool.clone());
    state.dispatchers = std::sync::Arc::new(
        cctui_server_dispatch::dispatchers::Registry::new()
            .with_hold(std::time::Duration::from_millis(200)),
    );

    deliver_due(&state, 1, only(lane_id)).await;

    let (_, _, _, error, ..) = event_row(&pool, event).await;
    let labels: Vec<(String,)> = sqlx::query_as(
        "SELECT l.name FROM session_label_intents i JOIN labels l ON l.id = ANY(i.label_ids) \
         WHERE i.spawn_key = $1",
    )
    .bind(batch.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    let name: String = sqlx::query_scalar("SELECT name FROM presets WHERE id = $1")
        .bind(preset_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(labels, [(name,)], "{error:?}");
}

type OpRow = (String, String, bool, Uuid, Option<String>, String);

#[tokio::test]
async fn inbox_preset_followup_goes_through_the_op() {
    let Some(pool) = pool("inbox_preset_followup_op").await else { return };
    let (owner, sid, lane_id) = archived_session_lane(&pool, "timer-followup-op").await;
    let event = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    let batch = Uuid::new_v4();
    strand(&pool, event, batch).await;
    let state = AppState::for_test(pool.clone());
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));

    deliver_due(&state, 1, only(lane_id)).await;

    let (status, _, _, error, delivered_as, delivered_to) = event_row(&pool, event).await;
    let delivered = (status.as_str(), delivered_as.as_deref());
    assert_eq!(delivered, ("delivered", Some("followup")), "{error:?}");
    let op: OpRow = sqlx::query_as(
        "SELECT reason, state, archive_source, command_id, spawn_key, instruction \
         FROM session_followup_ops WHERE source_session_id = $1 AND idempotency_key = $2",
    )
    .bind(&sid)
    .bind(batch.to_string())
    .fetch_one(&pool)
    .await
    .expect("the follow-up is recorded as an op keyed by the batch");
    let (reason, state_name, archive_source, command_id, spawn_key, instruction) = op;
    assert_eq!((reason.as_str(), state_name.as_str()), ("inbox", "pending"));
    assert!(!archive_source, "an inbox follow-up leaves its source as it was");
    assert_eq!(command_id, batch);
    assert_eq!(spawn_key, delivered_to, "the op waits for the session the spawn pre-minted");
    assert!(instruction.contains("check the CI run"), "{instruction}");
    let mut rx = daemon.await.unwrap();
    assert!(matches!(rx.recv().await, Some(cctui_proto::ws::DaemonFrameDown::Command { .. })));
    let busy = cctui_server_sessions::followup_op::in_progress(&pool, &sid).await.unwrap();
    assert!(busy, "the pending op holds the source against a plain send");
}

async fn spawned(
    rx: &mut tokio::sync::mpsc::Receiver<cctui_proto::ws::DaemonFrameDown>,
) -> (cctui_proto::adapter::SessionSpec, String) {
    let Some(cctui_proto::ws::DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { spec, session_id, .. } = *command else {
        panic!("expected a spawn")
    };
    (spec, session_id.expect("a spawn key").to_string())
}

/// What the agent asked for itself is no way out of the limits it runs under.
#[tokio::test]
async fn a_wake_keeps_its_sessions_limits_effort_labels_and_children() {
    use cctui_proto::api::SpawnCapability;
    use cctui_server_kernel::store::spawn_capabilities;
    let Some(pool) = pool("inbox_wake_keeps_limits").await else { return };
    let (owner, sid, lane_id) = archived_session_lane(&pool, "wake-limits").await;
    let limits = SpawnCapability {
        max_children: Some(3),
        max_depth: Some(1),
        max_tree_budget_usd: Some(5.0),
        ..SpawnCapability::machine_default()
    };
    spawn_capabilities::upsert(&pool, &sid, &limits).await.unwrap();
    sqlx::query("UPDATE sessions SET effort = 'high' WHERE id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    let label: Uuid = sqlx::query_scalar(
        "WITH l AS (INSERT INTO labels (name, color, user_id) VALUES ('ci', '120', $2) \
                    RETURNING id) \
         INSERT INTO session_labels (session_id, label_id) SELECT $1, id FROM l RETURNING label_id",
    )
    .bind(&sid)
    .bind(owner.user)
    .fetch_one(&pool)
    .await
    .unwrap();
    let child = format!("{sid}-child");
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id, parent_id, tempo, agent_state) \
         SELECT $2, machine_id, machine_uuid, user_id, '/w', 'active', 'claude-code', id, \
                'active', 'working' FROM sessions WHERE id = $1",
    )
    .bind(&sid)
    .bind(&child)
    .execute(&pool)
    .await
    .unwrap();
    let event = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    let state = AppState::for_test(pool.clone());
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));

    deliver_due(&state, 1, only(lane_id)).await;

    let (status, _, _, error, ..) = event_row(&pool, event).await;
    assert_eq!(status, "delivered", "{error:?}");
    let (spec, key) = spawned(&mut daemon.await.unwrap()).await;
    let granted = spawn_capabilities::get(&pool, &key).await.unwrap().expect("a grant");
    assert_eq!(
        (granted.max_children, granted.max_depth, granted.max_tree_budget_usd),
        (Some(3), Some(1), Some(5.0))
    );
    assert_eq!(spec.effort.as_deref(), Some("high"));
    let labels: Vec<Uuid> =
        sqlx::query_scalar("SELECT label_ids FROM session_label_intents WHERE spawn_key = $1")
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(labels, [label]);
    let prompt = spec.prompt.unwrap_or_default();
    assert!(prompt.contains(&format!("{child} working")), "{prompt}");
}

#[tokio::test]
async fn a_wake_of_a_run_goes_on_from_it_though_every_run_starts_a_new_session() {
    use cctui_proto::api::SpawnCapability;
    use cctui_server_kernel::store::spawn_capabilities;
    let Some(pool) = pool("inbox_wake_of_a_new_run").await else { return };
    let (owner, sid, _) = archived_session_lane(&pool, "wake-new-run").await;
    let preset_id = machine_preset(&pool, &owner).await;
    sqlx::query("UPDATE presets SET on_stale = 'new' WHERE id = $1")
        .bind(preset_id)
        .execute(&pool)
        .await
        .unwrap();
    let limits = SpawnCapability { max_children: Some(2), ..SpawnCapability::machine_default() };
    spawn_capabilities::upsert(&pool, &sid, &limits).await.unwrap();
    let lane_id = lane(&pool, owner.user, preset_id, "default").await.unwrap();
    sqlx::query("UPDATE inbox_lanes SET session_id = $2 WHERE id = $1")
        .bind(lane_id)
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    let event = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    let state = AppState::for_test(pool.clone());
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));

    deliver_due(&state, 1, only(lane_id)).await;

    let (status, _, _, error, delivered_as, _) = event_row(&pool, event).await;
    let delivered = (status.as_str(), delivered_as.as_deref());
    assert_eq!(delivered, ("delivered", Some("followup")), "{error:?}");
    let (spec, key) = spawned(&mut daemon.await.unwrap()).await;
    let granted = spawn_capabilities::get(&pool, &key).await.unwrap().expect("a grant");
    assert_eq!(granted.max_children, Some(2));
    let prompt = spec.prompt.unwrap_or_default();
    assert!(prompt.contains("check the CI run"), "{prompt}");
    assert!(!prompt.contains("triage"), "the whole task would start again: {prompt}");
}

async fn seed_run_session(pool: &PgPool, owner: &Owner, id: &str, parent: Option<&str>) {
    sqlx::query(
        "INSERT INTO sessions (id, parent_id, machine_id, machine_uuid, user_id, working_dir, \
           status) VALUES ($1, $2, $3, $4, $5, '/w', 'archived')",
    )
    .bind(id)
    .bind(parent)
    .bind(owner.machine.to_string())
    .bind(owner.machine)
    .bind(owner.user)
    .execute(pool)
    .await
    .unwrap();
}

async fn found(pool: &PgPool, owner: &Owner, query: &str, started_by: StartedBy) -> Vec<String> {
    use cctui_server_sessions::routes::sessions::{SearchPage, window_matches};
    let page = SearchPage {
        limit: 50,
        offset: 0,
        cursor: None,
        uid: Some(owner.user),
        exclude_dispatched: false,
        started_by,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let page = window_matches(pool, &cctui_query::parse(query), None, &page, deadline).await;
    let mut ids: Vec<String> = page.unwrap().rows.into_iter().map(|r| r.id).collect();
    ids.sort();
    ids
}

/// A Claude session gets its id at the launch and registers with that id alone.
async fn launched_as(pool: &PgPool, owner: &Owner, command: Uuid, session: &str) {
    sqlx::query(
        "INSERT INTO machine_launches (command_id, session_id, machine_id, user_id, \
             acting_user_id, adapter_id, working_dir, state) \
         VALUES ($1, $2, $3, $4, $4, 'claude-code', '/w', 'accepted')",
    )
    .bind(command)
    .bind(session)
    .bind(owner.machine)
    .bind(owner.user)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_presets_session_is_marked_with_its_trigger_and_can_be_filtered() {
    let Some(pool) = pool("preset_run_marks").await else { return };
    let owner = seed_owner(&pool, "preset-runs").await;
    let preset = machine_preset(&pool, &owner).await;
    let name: String = sqlx::query_scalar("SELECT name FROM presets WHERE id = $1")
        .bind(preset)
        .fetch_one(&pool)
        .await
        .unwrap();
    let lane_id = lane(&pool, owner.user, preset, "default").await.unwrap();
    let (_, manual) =
        super::schedule::run_now(&pool, Some(owner.user), preset).await.unwrap().unwrap();
    let cron = add_event(&pool, lane_id, owner.user).await;
    let chained = NewEvent {
        lane_id,
        user_id: owner.user,
        source: Source::Outcome,
        source_id: Some("o-1"),
        body: "done",
        payload: None,
        not_before: None,
        expires_at: None,
    };
    let chained = insert_event(&pool, &chained).await.unwrap().id;
    let hook = NewEvent {
        lane_id,
        user_id: owner.user,
        source: Source::Webhook,
        source_id: Some("w-1"),
        body: "push",
        payload: None,
        not_before: None,
        expires_at: None,
    };
    let hook = insert_event(&pool, &hook).await.unwrap().id;

    let id = |kind: &str| format!("{kind}-{}", owner.user);
    for (event, trigger) in
        [(manual.id, "run_now"), (cron, "cron"), (chained, "chain"), (hook, "inbox")]
    {
        let batch = Uuid::new_v4();
        strand(&pool, event, batch).await;
        preset_runs::remember(&pool, batch, Some(preset), &name).await;
        seed_run_session(&pool, &owner, &id(trigger), None).await;
        let own_key = batch.to_string();
        let spawn_key = if trigger == "cron" {
            launched_as(&pool, &owner, batch, &id(trigger)).await;
            None
        } else {
            Some(own_key.as_str())
        };
        preset_runs::claim(&pool, &id(trigger), spawn_key).await;
        preset_runs::claim(&pool, &id(trigger), spawn_key).await;
    }
    seed_run_session(&pool, &owner, &id("child"), Some(&id("cron"))).await;
    seed_run_session(&pool, &owner, &id("hand"), None).await;

    let all: Vec<String> = ["run_now", "cron", "chain", "inbox", "child", "hand"].map(&id).into();
    let marks = preset_runs::of_sessions(&pool, &all).await.unwrap();
    for trigger in ["run_now", "cron", "chain", "inbox"] {
        assert_eq!(
            marks[&id(trigger)],
            json!({ "preset_id": preset, "name": name, "trigger": trigger })
        );
    }
    assert_eq!(marks[&id("child")]["trigger"], "cron", "a child belongs to its parent's run");
    assert!(!marks.contains_key(&id("hand")));

    let dir = "dir:/w";
    assert_eq!(found(&pool, &owner, dir, StartedBy::All).await.len(), 6);
    assert_eq!(found(&pool, &owner, dir, StartedBy::Mine).await, [id("hand")]);
    assert_eq!(found(&pool, &owner, dir, StartedBy::Scheduled).await.len(), 5);
    let by_name = format!("schedule:{name}");
    assert_eq!(found(&pool, &owner, &by_name, StartedBy::All).await.len(), 5);
    assert!(found(&pool, &owner, "schedule:nothing", StartedBy::All).await.is_empty());
}

#[test]
fn the_migration_of_the_runs_blocks_sessions_only_at_its_end() {
    let sql = include_str!("../../../../schema/0060_session_runs.sql");
    let last_write = sql.find("INSERT INTO session_runs_backfill").unwrap();
    for lock in ["REFERENCES sessions", "TRIGGER session_runs_inherit"] {
        assert!(sql.find(lock).unwrap() > last_write, "{lock} blocks writes to sessions");
    }
    assert!(!sql.contains("stream_events"), "too large to read while a server starts");
}

#[tokio::test]
async fn past_runs_are_found_by_their_marker_in_batches_that_go_on() {
    let Some(pool) = pool("preset_runs_backfill").await else { return };
    let owner = seed_owner(&pool, "preset-runs-backfill").await;
    let ids = ["run", "child", "grandchild", "mine", "quoted"]
        .map(|name| format!("{name}-{}", Uuid::new_v4()));
    let prompts = [
        "[cctui inbox: 2 events]\ngo",
        "helper",
        "helper",
        "hello",
        "why [cctui inbox: 2 events]?",
    ];
    for (i, (id, prompt)) in ids.iter().zip(prompts).enumerate() {
        let parent = matches!(i, 1 | 2).then(|| ids[i - 1].clone());
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, parent_id, working_dir, \
             status, registered_at) VALUES ($1, $2, $3, $4, $5, '/w', 'ended', \
             timestamptz '1990-01-01' + make_interval(mins => $6))",
        )
        .bind(id)
        .bind(owner.machine.to_string())
        .bind(owner.machine)
        .bind(owner.user)
        .bind(parent)
        .bind(i32::try_from(i).unwrap())
        .execute(&pool)
        .await
        .unwrap();
        for text in [prompt, "[cctui inbox: 1 event]"].into_iter().take(1 + usize::from(i == 3)) {
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'message', jsonb_build_object('role', 'user', 'text', $2::text))",
            )
            .bind(id)
            .bind(text)
            .execute(&pool)
            .await
            .unwrap();
        }
    }
    sqlx::raw_sql(
        "DELETE FROM session_runs_backfill; \
         INSERT INTO session_runs_backfill VALUES ('1990-01-02', '')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut batches = 0;
    while preset_runs::backfill_batch(&pool, 2).await.unwrap() {
        batches += 1;
    }
    assert!(batches >= 3, "five sessions, two at a time: {batches}");
    let mut found: Vec<String> =
        sqlx::query_scalar("SELECT session_id FROM session_runs WHERE session_id = ANY($1)")
            .bind(ids.to_vec())
            .fetch_all(&pool)
            .await
            .unwrap();
    found.sort();
    let mut runs = ids[..3].to_vec();
    runs.sort();
    assert_eq!(found, runs, "the run, its child and the child of that");
    assert!(!preset_runs::backfill_batch(&pool, 2).await.unwrap(), "it ended by itself");
    sqlx::query("DELETE FROM users WHERE id = $1").bind(owner.user).execute(&pool).await.ok();
}

/// Each of these is due, and nothing about it says that nobody wants it any more.
#[tokio::test]
async fn a_due_event_is_never_held_without_a_word() {
    let Some(pool) = pool("inbox_never_held").await else { return };
    let mut held = Vec::new();
    for (name, source, hours, archived, busy, followed) in [
        ("busy-timer", "timer", 0, true, true, false),
        ("busy-human", "human", 0, true, true, false),
        ("late-human", "human", 30, true, false, false),
        ("late-human-in-live-followup", "human", 30, false, false, true),
        ("late-timer-in-live-followup", "timer", 30, false, false, true),
    ] {
        let (owner, sid, lane_id) = archived_session_lane(&pool, name).await;
        let target = if followed { Uuid::new_v4().to_string() } else { sid.clone() };
        if followed {
            sqlx::query(
                "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, \
                     status, adapter_id) VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code')",
            )
            .bind(&target)
            .bind(owner.machine)
            .bind(owner.user)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE inbox_lanes SET session_id = $2 WHERE id = $1")
                .bind(lane_id)
                .bind(&target)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE sessions SET status = $2, tempo = $3, agent_state = $4 WHERE id = $1")
            .bind(&target)
            .bind(if archived { "archived" } else { "inactive" })
            .bind(if busy { "active" } else { "idle" })
            .bind(if busy { "working" } else { "done" })
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO inbox_events \
                 (lane_id, user_id, source, body, payload, parent_session_id, not_before) \
             VALUES ($1, $2, $3, 'x', \
                     CASE WHEN $3 = 'human' THEN '{\"kind\":\"scheduled_message\"}'::jsonb END, \
                     $4, now() - make_interval(hours => $5))",
        )
        .bind(lane_id)
        .bind(owner.user)
        .bind(source)
        .bind(&sid)
        .bind(hours)
        .execute(&pool)
        .await
        .unwrap();
        assert!(drop_overdue(&pool, only(lane_id)).await.unwrap().is_empty(), "{name}");
        if claim_lanes(&pool, 10, only(lane_id)).await.unwrap().is_empty() {
            held.push(name);
        }
    }
    assert!(held.is_empty(), "held for ever: {held:?}");
}

/// The old one is dropped alone, and whoever retries it gets it delivered.
#[tokio::test]
async fn an_overdue_event_takes_no_fresh_one_with_it_and_can_be_retried() {
    let Some(pool) = pool("inbox_overdue_alone").await else { return };
    let (owner, sid, lane_id) = archived_session_lane(&pool, "overdue-alone").await;
    let old = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    let fresh = timer_event(&pool, lane_id, owner.user, Some(&sid)).await;
    sqlx::query("UPDATE inbox_events SET not_before = now() - interval '2 days' WHERE id = $1")
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();

    let state = AppState::for_test(pool.clone());
    deliver_due(&state, 1, only(lane_id)).await;
    let (status, _, _, error, ..) = event_row(&pool, old).await;
    assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(OVERDUE)));
    let first = launches(&pool, owner.machine).await.len();
    assert_eq!(first, 1, "the fresh one starts the follow-up");
    assert_ne!(event_row(&pool, fresh).await.0, "dead");

    super::store::retry(&pool, Some(owner.user), old).await.unwrap();
    assert!(drop_overdue(&pool, only(lane_id)).await.unwrap().is_empty());
    assert_eq!(event_row(&pool, old).await.0, "pending", "due anew");
}
