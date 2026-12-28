use axum::http::{Method, StatusCode};
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_sessions::inbox::claim::LaneFilter;
use cctui_server_sessions::inbox::deliver::deliver_due;
use cctui_server_sessions::inbox::preset::{RESAVED, WRITER_GONE, lane, load, load_run, run_as};
use cctui_server_sessions::inbox::queued::OWNER_GONE;
use cctui_server_sessions::inbox::store::{NewEvent, insert_event};
use cctui_server_sessions::presets::test_support::{Owner, seed_owner};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::enroll_authority::{Key, USER, call, cleanup, key, set_ceiling, state};

async fn owner(pool: &PgPool) -> Owner {
    let owner = seed_owner(pool, "preset-writer-scopes").await;
    set_ceiling(pool, owner.user, &USER).await;
    owner
}

fn saved_by(owner: &Owner, writer: &Key, scopes: &[Scope]) -> AuthContext {
    AuthContext {
        user_id: owner.user,
        key_id: writer.id,
        machine_id: None,
        scopes: scopes.iter().copied().collect(),
        expires_at: None,
    }
}

fn machine_request(owner: &Owner) -> cctui_server_sessions::presets::ValidPreset {
    let req = cctui_proto::api::presets::LaunchPresetRequest {
        name: format!("writer-scopes-{}", Uuid::new_v4()),
        prompt: "triage".into(),
        machine_id: Some(owner.machine),
        working_dir: Some("/w".into()),
        no_account: true,
        ..Default::default()
    };
    cctui_server_sessions::presets::validate(&req).unwrap()
}

async fn saved_scopes(pool: &PgPool, preset: Uuid) -> Option<Vec<String>> {
    sqlx::query_scalar("SELECT writer_scopes FROM presets WHERE id = $1")
        .bind(preset)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn runs_as(pool: &PgPool, preset: Uuid) -> Result<Vec<Scope>, &'static str> {
    let preset = load(pool, preset).await.unwrap().expect("the preset exists");
    run_as(pool, &preset).await.unwrap().map(|ctx| ctx.scopes.into_iter().collect())
}

async fn exec(pool: &PgPool, sql: &'static str, id: Uuid) {
    sqlx::query(sql).bind(id).execute(pool).await.unwrap();
}

#[tokio::test]
async fn a_saved_preset_records_the_scopes_of_the_key_that_saved_it() {
    let name = "a_saved_preset_records_the_scopes_of_the_key_that_saved_it";
    let Some((pool, state)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let narrow = key(&pool, owner.user, &[Scope::Read, Scope::Spawn], None).await;
    let wide = key(&pool, owner.user, &USER, None).await;
    let body = json!({
        "name": format!("writer-scopes-{}", Uuid::new_v4()),
        "prompt": "triage",
        "machine_id": owner.machine,
        "working_dir": "/w",
        "no_account": true,
    });

    let (code, created) =
        call(&state, &narrow.token, Method::POST, "/presets", Some(body.clone())).await;
    assert_eq!(code, StatusCode::CREATED, "{created}");
    let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(saved_scopes(&pool, id).await, Some(vec!["read".into(), "spawn".into()]));

    let uri = format!("/presets/{id}");
    let (code, updated) = call(&state, &wide.token, Method::PUT, &uri, Some(body)).await;
    assert_eq!(code, StatusCode::OK, "{updated}");
    let all = ["dispatch", "enroll", "read", "spawn"].map(str::to_owned).to_vec();
    assert_eq!(saved_scopes(&pool, id).await, Some(all), "the last writer's scopes");
    cleanup(&pool, &[owner.user]).await;
}

#[tokio::test]
async fn a_preset_runs_within_its_saved_scopes_whatever_became_of_its_writer() {
    let name = "a_preset_runs_within_its_saved_scopes_whatever_became_of_its_writer";
    let Some((pool, _)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let saved = [Scope::Read, Scope::Spawn];
    let endings: [(&str, &'static str); 4] = [
        ("revoked", "UPDATE auth_keys SET revoked_at = now() WHERE id = $1"),
        ("expired", "UPDATE auth_keys SET expires_at = now() - interval '1 second' WHERE id = $1"),
        ("narrowed", "DELETE FROM key_acls WHERE key_id = $1 AND scope <> 'read'"),
        ("deleted", "DELETE FROM auth_keys WHERE id = $1"),
    ];
    for (ending, sql) in endings {
        let writer = key(&pool, owner.user, &saved, None).await;
        let ctx = saved_by(&owner, &writer, &saved);
        let preset = cctui_server_sessions::presets::store::create_written(
            &pool,
            owner.user,
            &machine_request(&owner),
            Some(&ctx),
        )
        .await
        .unwrap();
        exec(&pool, sql, writer.id).await;
        assert_eq!(runs_as(&pool, preset.id).await, Ok(saved.to_vec()), "a {ending} writer");
    }

    let writer = key(&pool, owner.user, &saved, None).await;
    let ctx = saved_by(&owner, &writer, &saved);
    let preset = cctui_server_sessions::presets::store::create_written(
        &pool,
        owner.user,
        &machine_request(&owner),
        Some(&ctx),
    )
    .await
    .unwrap();
    set_ceiling(&pool, owner.user, &[Scope::Read]).await;
    assert_eq!(runs_as(&pool, preset.id).await, Ok(vec![Scope::Read]), "the current ceiling");
    cleanup(&pool, &[owner.user]).await;
}

#[tokio::test]
async fn a_saved_scope_the_writer_key_never_held_is_not_recorded() {
    let name = "a_saved_scope_the_writer_key_never_held_is_not_recorded";
    let Some((pool, _)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let writer = key(&pool, owner.user, &[Scope::Read, Scope::Spawn], None).await;
    let claimed = saved_by(&owner, &writer, &USER);
    let preset = cctui_server_sessions::presets::store::create_written(
        &pool,
        owner.user,
        &machine_request(&owner),
        Some(&claimed),
    )
    .await
    .unwrap();
    assert_eq!(saved_scopes(&pool, preset.id).await, Some(vec!["read".into(), "spawn".into()]));
    cleanup(&pool, &[owner.user]).await;
}

#[tokio::test]
async fn a_preset_with_no_recorded_writer_runs_within_the_owners_ceiling() {
    let name = "a_preset_with_no_recorded_writer_runs_within_the_owners_ceiling";
    let Some((pool, _)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let preset =
        cctui_server_sessions::presets::store::create(&pool, owner.user, &machine_request(&owner))
            .await
            .unwrap();
    assert_eq!(saved_scopes(&pool, preset.id).await, None);
    assert_eq!(runs_as(&pool, preset.id).await, Ok(USER.to_vec()));
    cleanup(&pool, &[owner.user]).await;
}

async fn recorded_writer_preset(pool: &PgPool, owner: &Owner, writer: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO presets (user_id, name, prompt, machine_id, working_dir, adapter_id, \
           writer_key_id) VALUES ($1, $2, 'triage', $3, '/w', 'claude-code', $4) RETURNING id",
    )
    .bind(owner.user)
    .bind(format!("recorded-{}", Uuid::new_v4()))
    .bind(owner.machine)
    .bind(writer)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_recorded_writer_without_saved_scopes_is_backfilled_or_refused() {
    let name = "a_recorded_writer_without_saved_scopes_is_backfilled_or_refused";
    let Some((pool, _)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let writer = key(&pool, owner.user, &[Scope::Read, Scope::Dispatch], None).await;
    let preset = recorded_writer_preset(&pool, &owner, writer.id).await;
    exec(&pool, "UPDATE auth_keys SET revoked_at = now() WHERE id = $1", writer.id).await;
    let held = vec![Scope::Read, Scope::Dispatch];
    assert_eq!(runs_as(&pool, preset).await, Ok(held.clone()), "from the writer's grant");
    assert_eq!(saved_scopes(&pool, preset).await, Some(vec!["dispatch".into(), "read".into()]));
    exec(&pool, "DELETE FROM auth_keys WHERE id = $1", writer.id).await;
    assert_eq!(runs_as(&pool, preset).await, Ok(held), "the backfill outlives the writer");

    let gone = key(&pool, owner.user, &USER, None).await;
    let orphan = recorded_writer_preset(&pool, &owner, gone.id).await;
    exec(&pool, "DELETE FROM auth_keys WHERE id = $1", gone.id).await;
    assert_eq!(runs_as(&pool, orphan).await, Err(WRITER_GONE));
    assert_eq!(saved_scopes(&pool, orphan).await, None);
    cleanup(&pool, &[owner.user]).await;
}

async fn queue_run(pool: &PgPool, owner: &Owner, preset: Uuid) -> (Uuid, Uuid) {
    let lane_id = lane(pool, owner.user, preset, "ci").await.unwrap();
    let event = insert_event(
        pool,
        &NewEvent {
            lane_id,
            user_id: owner.user,
            source: cctui_server_sessions::inbox::Source::Schedule,
            source_id: Some(&Uuid::new_v4().to_string()),
            body: "nightly run",
            payload: None,
            not_before: None,
            expires_at: None,
        },
    )
    .await
    .unwrap()
    .id;
    (lane_id, event)
}

async fn outcome(pool: &PgPool, event: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, last_error FROM inbox_events WHERE id = $1")
        .bind(event)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_machine_preset_recorded_by_a_key_without_spawn_never_spawns() {
    let name = "a_machine_preset_recorded_by_a_key_without_spawn_never_spawns";
    let Some((pool, state)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let writer = key(&pool, owner.user, &[Scope::Read], None).await;
    let preset = recorded_writer_preset(&pool, &owner, writer.id).await;
    let (lane_id, event) = queue_run(&pool, &owner, preset).await;

    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    state.bus.register_daemon(owner.machine, Uuid::new_v4(), tx);
    deliver_due(&state, 1, LaneFilter { lane: Some(lane_id), machine: None }).await;

    let (status, error) = outcome(&pool, event).await;
    assert_eq!(status, "dead", "{error:?}");
    let launches: i64 =
        sqlx::query_scalar("SELECT count(*) FROM machine_launches WHERE machine_id = $1")
            .bind(owner.machine)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(launches, 0, "nothing was sent to the machine");
    assert!(rx.try_recv().is_err(), "the connected daemon got no frame");
    cleanup(&pool, &[owner.user]).await;
}

#[tokio::test]
async fn a_dispatcher_preset_whose_recorded_writer_is_gone_dead_letters() {
    let name = "a_dispatcher_preset_whose_recorded_writer_is_gone_dead_letters";
    let Some((pool, state)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let preset: Uuid = sqlx::query_scalar(
        "INSERT INTO presets (user_id, name, prompt, dispatcher_id, profile, writer_key_id) \
         VALUES ($1, $2, 'triage', $3, 'tonbo', $4) RETURNING id",
    )
    .bind(owner.user)
    .bind(format!("container-{}", Uuid::new_v4()))
    .bind(owner.dispatcher)
    .bind(Uuid::new_v4())
    .fetch_one(&pool)
    .await
    .unwrap();
    let (lane_id, event) = queue_run(&pool, &owner, preset).await;

    deliver_due(&state, 1, LaneFilter { lane: Some(lane_id), machine: None }).await;

    let (status, error) = outcome(&pool, event).await;
    assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(WRITER_GONE)));
    let workers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_keys WHERE user_id = $1 AND kind = 'ephemeral'",
    )
    .bind(owner.user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(workers, 0, "no worker key was issued");
    cleanup(&pool, &[owner.user]).await;
}

async fn chained_session(pool: &PgPool, owner: &Owner, parent: Option<&str>, text: &str) -> String {
    let sid = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
           adapter_id, agent_state, activity, parent_id, last_heartbeat, metadata) \
         VALUES ($1, $2, $3, $4, '/w', 'active', 'claude-code', 'idle', 'success', $5, now(), \
           CASE WHEN $5::text IS NULL THEN '{}'::jsonb \
           ELSE jsonb_build_object('relation', 'followup') END)",
    )
    .bind(&sid)
    .bind(owner.machine.to_string())
    .bind(owner.machine)
    .bind(owner.user)
    .bind(parent)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) VALUES ($1, 'message', $2)",
    )
    .bind(&sid)
    .bind(json!({"role": "user", "text": text}))
    .execute(pool)
    .await
    .unwrap();
    sid
}

fn spawned_uploads(frame: &cctui_proto::ws::DaemonFrameDown) -> String {
    use base64::Engine;
    let cctui_proto::ws::DaemonFrameDown::Command { command, .. } = frame else {
        panic!("expected a spawn command, got {frame:?}");
    };
    let cctui_proto::adapter::AdapterCommand::Spawn { spec, .. } = command.as_ref() else {
        panic!("expected a spawn command, got {command:?}");
    };
    let uploads: cctui_proto::adapter::BootstrapUploads =
        serde_json::from_value(spec.bootstrap.clone()).expect("the spawn carries uploads");
    uploads
        .uploads
        .iter()
        .map(|f| {
            let bytes = base64::engine::general_purpose::STANDARD.decode(&f.content_b64).unwrap();
            String::from_utf8_lossy(&bytes).into_owned()
        })
        .collect()
}

#[tokio::test]
async fn an_auto_followup_of_a_preset_reply_stays_within_the_saved_scopes() {
    let name = "an_auto_followup_of_a_preset_reply_stays_within_the_saved_scopes";
    let Some((pool, state)) = state(name).await else { return };
    let owner = owner(&pool).await;
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(owner.user)
        .bind(json!({"autoFollowup": {"enabled": true, "threshold": {"unit": "tokens", "value": 150_000}}}))
        .execute(&pool)
        .await
        .unwrap();
    let mut admin = USER.to_vec();
    admin.push(Scope::Admin);
    set_ceiling(&pool, owner.user, &admin).await;
    let other = seed_owner(&pool, "preset-writer-scopes-other").await;
    let root = chained_session(&pool, &other, None, "the grandparent's secret").await;
    let parent = chained_session(&pool, &owner, Some(&root), "the parent's turn").await;
    sqlx::query(
        "INSERT INTO session_token_usage (session_id, message_id, input_tokens, output_tokens, \
         cache_read_tokens, cache_creation_tokens) VALUES ($1, $2, 16000, 10, 144000, 0)",
    )
    .bind(&parent)
    .bind(format!("{parent}-m1"))
    .execute(&pool)
    .await
    .unwrap();
    let saved = [Scope::Read, Scope::Spawn];
    let writer = key(&pool, owner.user, &saved, None).await;
    let preset = cctui_server_sessions::presets::store::create_written(
        &pool,
        owner.user,
        &machine_request(&owner),
        Some(&saved_by(&owner, &writer, &saved)),
    )
    .await
    .unwrap();
    let (lane_id, event) = queue_run(&pool, &owner, preset.id).await;
    sqlx::query("UPDATE inbox_lanes SET session_id = $2 WHERE id = $1")
        .bind(lane_id)
        .bind(&parent)
        .execute(&pool)
        .await
        .unwrap();

    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));
    deliver_due(&state, 1, LaneFilter { lane: Some(lane_id), machine: None }).await;

    let (status, error) = outcome(&pool, event).await;
    assert_eq!(status, "delivered", "{error:?}");
    let mut rx = daemon.await.unwrap();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("the follow-up reached the daemon")
        .unwrap();
    let uploads = spawned_uploads(&frame);
    assert!(uploads.contains("the parent's turn"), "the parent is briefed: {uploads}");
    assert!(
        !uploads.contains("the grandparent's secret"),
        "a preset saved without admin does not brief from another user's session: {uploads}"
    );
    cleanup(&pool, &[owner.user, other.user]).await;
}

async fn resave(pool: &PgPool, preset: Uuid, writer: Uuid, scopes: &[&str]) {
    sqlx::query(
        "UPDATE presets SET prompt = 'resaved', writer_key_id = $2, writer_scopes = $3 \
         WHERE id = $1",
    )
    .bind(preset)
    .bind(writer)
    .bind(scopes)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_backfill_racing_a_resave_never_lends_the_new_scopes_to_the_old_prompt() {
    let name = "a_backfill_racing_a_resave_never_lends_the_new_scopes_to_the_old_prompt";
    let Some((pool, _)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let narrow = key(&pool, owner.user, &[Scope::Read], None).await;
    let wide = key(&pool, owner.user, &USER, None).await;
    let all = ["dispatch", "enroll", "read", "spawn"];

    let preset = recorded_writer_preset(&pool, &owner, narrow.id).await;
    let stale = load(&pool, preset).await.unwrap().unwrap();
    resave(&pool, preset, wide.id, &all).await;
    let ran = run_as(&pool, &stale).await.unwrap().map(|ctx| ctx.scopes);
    assert_eq!(ran, Err(RESAVED), "the old prompt never runs with the new writer's scopes");
    assert_eq!(saved_scopes(&pool, preset).await, Some(all.map(str::to_owned).to_vec()));

    let same_writer = recorded_writer_preset(&pool, &owner, narrow.id).await;
    let stale = load(&pool, same_writer).await.unwrap().unwrap();
    resave(&pool, same_writer, narrow.id, &["read"]).await;
    let ran = run_as(&pool, &stale).await.unwrap().map(|ctx| ctx.scopes);
    assert_eq!(ran, Err(RESAVED), "a resave by the same writer also wins over the backfill");

    let (fresh, ctx) = load_run(&pool, preset).await.unwrap().unwrap();
    assert_eq!(fresh.prompt, "resaved");
    assert_eq!(ctx.map(|ctx| ctx.scopes.into_iter().collect()), Ok(USER.to_vec()));
    cleanup(&pool, &[owner.user]).await;
}

async fn disable(pool: &PgPool, user: Uuid) {
    exec(pool, "UPDATE users SET disabled_at = now() WHERE id = $1", user).await;
}

#[tokio::test]
async fn a_preset_of_a_disabled_owner_never_runs() {
    let name = "a_preset_of_a_disabled_owner_never_runs";
    let Some((pool, state)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let writer = key(&pool, owner.user, &USER, None).await;
    let saved = cctui_server_sessions::presets::store::create_written(
        &pool,
        owner.user,
        &machine_request(&owner),
        Some(&saved_by(&owner, &writer, &USER)),
    )
    .await
    .unwrap();
    let legacy =
        cctui_server_sessions::presets::store::create(&pool, owner.user, &machine_request(&owner))
            .await
            .unwrap();
    let (lane_id, event) = queue_run(&pool, &owner, saved.id).await;
    disable(&pool, owner.user).await;

    assert_eq!(runs_as(&pool, saved.id).await, Err(OWNER_GONE), "a saved snapshot");
    assert_eq!(runs_as(&pool, legacy.id).await, Err(OWNER_GONE), "a legacy preset");
    deliver_due(&state, 1, LaneFilter { lane: Some(lane_id), machine: None }).await;
    let (status, error) = outcome(&pool, event).await;
    assert_eq!((status.as_str(), error.as_deref()), ("dead", Some(OWNER_GONE)));
    let launches: i64 =
        sqlx::query_scalar("SELECT count(*) FROM machine_launches WHERE machine_id = $1")
            .bind(owner.machine)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(launches, 0, "nothing was sent to the machine");
    cleanup(&pool, &[owner.user]).await;
}

#[tokio::test]
async fn the_server_issuer_of_a_disabled_owner_holds_no_scope() {
    use cctui_server_kernel::key_authority::{DispatchIssuer, ServerIssuer};
    let name = "the_server_issuer_of_a_disabled_owner_holds_no_scope";
    let Some((pool, _)) = state(name).await else { return };
    let owner = owner(&pool).await;
    let acting = AuthContext {
        user_id: owner.user,
        key_id: Uuid::nil(),
        machine_id: None,
        scopes: USER.into_iter().collect(),
        expires_at: None,
    };
    let mut tx = pool.begin().await.unwrap();
    let live = DispatchIssuer::Server(ServerIssuer::lock(&mut tx, &acting).await.unwrap());
    assert_eq!(live.scopes, acting.scopes, "a live owner keeps its ceiling");
    tx.rollback().await.unwrap();

    disable(&pool, owner.user).await;
    let mut tx = pool.begin().await.unwrap();
    let gone = DispatchIssuer::Server(ServerIssuer::lock(&mut tx, &acting).await.unwrap());
    assert!(gone.scopes.is_empty(), "{:?}", gone.scopes);
    tx.rollback().await.unwrap();
    cleanup(&pool, &[owner.user]).await;
}
