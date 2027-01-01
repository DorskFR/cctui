//! Starts on a machine whose connection is dead and not yet noticed, over a real socket: a client
//! that stops reading is what such a connection looks like from here.

use cctui_proto::ws::DaemonFrameUp;
use cctui_server_dispatch::child_exec::ChildExecutionContext;
use cctui_server_kernel::auth::machine_token;
use cctui_server_sessions::routes::spawn::store_spawn_row;
use cctui_server_sessions::store::sessions::SessionRowStatus;
use tokio::sync::{mpsc, watch};

use super::*;

/// What a start arrived under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Start {
    command: Uuid,
    session: Option<Uuid>,
    /// Its files that the daemon has to fetch.
    named: usize,
}

/// A daemon's end of the connection. While it is not awake it reads nothing, so it answers no ping.
struct Line {
    awake: watch::Sender<bool>,
    /// How long each of its pongs takes.
    slow: watch::Sender<Duration>,
    starts: UnboundedReceiver<Start>,
    say: mpsc::UnboundedSender<DaemonFrameUp>,
    end: tokio::task::AbortHandle,
}

impl Line {
    async fn next(&mut self) -> Start {
        tokio::time::timeout(Duration::from_secs(10), self.starts.recv())
            .await
            .expect("the start goes out")
            .unwrap()
    }

    fn heartbeat(&self, can: &Value) {
        let mut heartbeat = json!({ "type": "heartbeat", "sent_at": chrono::Utc::now() });
        heartbeat.as_object_mut().unwrap().extend(can.as_object().unwrap().clone());
        self.say.send(serde_json::from_value(heartbeat).unwrap()).unwrap();
    }

    async fn nothing_for(&mut self, wait: Duration) {
        let came = tokio::time::timeout(wait, self.starts.recv()).await;
        assert!(came.is_err(), "one more start: {came:?}");
    }

    fn confirm(&self, start: Start) {
        let event = cctui_proto::adapter::AdapterEvent::CommandResult {
            command_id: start.command,
            ok: true,
            error: None,
        };
        self.say
            .send(DaemonFrameUp::Event { adapter_id: "claude-code".to_owned(), event })
            .unwrap();
    }
}

/// `dies`: at the first start it stops reading, so that nobody hears it has it.
async fn line(w: &World, key: &str, awake: bool, dies: bool, knows_repeats: bool) -> Line {
    let mut request = format!("ws://{}/api/v1/daemon/ws", w.addr).into_client_request().unwrap();
    request.headers_mut().insert("authorization", format!("Bearer {key}").parse().unwrap());
    let before = w.state.bus.machine_conn(w.machine);
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.expect("connected");
    while w.state.bus.machine_conn(w.machine) == before {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (awake, mut is_awake) = watch::channel(awake);
    let (slow, lag) = watch::channel(Duration::ZERO);
    let (say, mut said) = unbounded_channel::<DaemonFrameUp>();
    let (out, starts) = unbounded_channel();
    if knows_repeats {
        let heartbeat = json!({ "type": "heartbeat", "sent_at": chrono::Utc::now(),
            "start_repeats": true });
        say.send(serde_json::from_value(heartbeat).unwrap()).unwrap();
    }
    let asleep = awake.clone();
    let end = tokio::spawn(async move {
        loop {
            if is_awake.wait_for(|awake| *awake).await.is_err() {
                return;
            }
            let msg = tokio::select! {
                up = said.recv() => {
                    let Some(up) = up else { return };
                    let up = serde_json::to_string(&up).unwrap();
                    ws.send(Message::Text(up.into())).await.unwrap();
                    continue;
                }
                msg = ws.next() => msg,
            };
            let Some(Ok(msg)) = msg else { return };
            if matches!(msg, Message::Ping(_)) {
                // Its pong goes out with the flush.
                let lag = *lag.borrow();
                tokio::time::sleep(lag).await;
                ws.flush().await.unwrap();
            }
            let Message::Text(text) = msg else { continue };
            match serde_json::from_str(&text).unwrap() {
                DaemonFrameDown::ListDirs { request_id, .. } => {
                    let up = DaemonFrameUp::ListDirsResult {
                        request_id,
                        ok: true,
                        dirs: Vec::new(),
                        error: None,
                    };
                    let up = serde_json::to_string(&up).unwrap();
                    ws.send(Message::Text(up.into())).await.unwrap();
                }
                DaemonFrameDown::Command { command, .. } => {
                    if let AdapterCommand::Spawn { command_id, session_id, spec } = *command {
                        if dies {
                            asleep.send_replace(false);
                        }
                        let start = Start {
                            command: command_id.unwrap(),
                            session: session_id,
                            named: spec.bootstrap["uploads"].as_array().map_or(0, |files| {
                                files.iter().filter(|f| f["blob"].is_object()).count()
                            }),
                        };
                        let _ = out.send(start);
                    }
                }
                _ => {}
            }
        }
    })
    .abort_handle();
    Line { awake, slow, starts, say, end }
}

async fn machine_key(w: &World) -> String {
    let token = machine_token(&mint_secret());
    let key = NewKey {
        user_id: w.user,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("daemon"),
        kind: "machine",
        machine_id: Some(w.machine),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let scopes = [Scope::Read, Scope::Spawn, Scope::Dispatch];
    register_key(&w.pool, key, Grant::fixture(scopes, None)).await.unwrap();
    token
}

async fn draft(w: &World) -> String {
    draft_with(w, &[]).await
}

/// Together more than one frame of the connection holds.
fn large_files() -> Vec<cctui_server_sessions::uploads::RawUpload> {
    (0..3_u8)
        .map(|n| cctui_server_sessions::uploads::RawUpload {
            name: format!("{n}.bin"),
            bytes: vec![n; 4 * 1024 * 1024].into(),
            content_type: None,
            stored: None,
        })
        .collect()
}

async fn draft_with(w: &World, files: &[cctui_server_sessions::uploads::RawUpload]) -> String {
    let req: cctui_proto::api::SpawnRequest = serde_json::from_value(json!({
        "machine_id": w.machine.to_string(),
        "working_dir": FOLDER,
        "permission_mode": "yolo",
        "adapter_id": "claude-code",
        "name": "water the plants",
        "prompt": "hello",
        "save_draft": true,
    }))
    .unwrap();
    store_spawn_row(&w.state, &req, w.machine, files, SessionRowStatus::Draft)
        .await
        .unwrap()
        .to_string()
}

async fn launch(w: &World, draft: &str) -> String {
    let started = std::time::Instant::now();
    let res = w
        .http
        .post(format!("http://{}/api/v1/sessions/{draft}/launch", w.addr))
        .bearer_auth(&w.person)
        .json(&json!({ "env": {} }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "the person waited {took:?}");
    res.json::<Value>().await.unwrap()["status"].as_str().unwrap().to_owned()
}

async fn status(w: &World, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_optional(&w.pool)
        .await
        .unwrap()
}

async fn until_gone(w: &World, id: &str) {
    let gone = async {
        while status(w, id).await.is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), gone).await.expect("nothing waits any more");
}

fn due(w: &World) -> cctui_server_sessions::inbox::claim::LaneFilter {
    cctui_server_sessions::inbox::claim::LaneFilter { lane: None, machine: Some(w.machine) }
}

/// The wake of a connection made to the other server is lost while this one holds the lane.
#[tokio::test]
async fn a_try_in_vain_uses_up_nothing_and_sees_that_the_machine_came_back_meanwhile() {
    use cctui_server_sessions::inbox::{claim, deliver};
    let Some(w) = world("start_tried_in_vain").await else { return };
    let key = machine_key(&w).await;
    let dead = line(&w, &key, false, false, false).await;
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    dead.end.abort();
    while w.state.bus.daemon_connected(w.machine) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    deliver::deliver_due(&w.state, 10, due(&w)).await;
    let tries: i32 = sqlx::query_scalar(
        "SELECT e.attempts FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
         WHERE l.session_id = $1",
    )
    .bind(&id)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!(tries, 0, "an absent machine uses up nothing");

    for (tried, back) in [(Duration::from_mins(1), Some(w.machine)), (Duration::ZERO, None)] {
        let mut lanes = Vec::new();
        while lanes.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
            lanes = claim::claim_lanes(&w.pool, 10, due(&w)).await.unwrap();
        }
        let held = claim::claim_batch(&w.pool, lanes[0].id).await.unwrap()[0].held();
        assert_eq!(claim::wait(&w.pool, held, "why", tried).await.unwrap(), back);
        claim::release_lane(&w.pool, lanes[0].id, lanes[0].claim_token).await.unwrap();
    }
    w.gone().await;
}

/// What a daemon can do with files is known a moment after it has connected.
#[tokio::test]
async fn large_files_wait_until_the_machines_new_daemon_says_that_it_fetches_them() {
    use cctui_server_sessions::routes::daemon::heartbeat::record_blob_fetch;
    let Some(w) = world("start_files_updated").await else { return };
    let key = machine_key(&w).await;
    record_blob_fetch(&w.pool, w.machine, Some(false)).await;
    let mut updated = line(&w, &key, true, false, false).await;
    let id = draft_with(&w, &large_files()).await;
    assert_eq!(launch(&w, &id).await, "queued");
    updated.nothing_for(Duration::from_millis(300)).await;
    updated.heartbeat(&json!({ "blob_fetch": true }));
    assert_eq!(updated.next().await.named, 3);
    until_gone(&w, &id).await;
    w.gone().await;
}

#[tokio::test]
async fn a_daemon_put_back_to_an_older_one_gets_no_file_by_name() {
    use cctui_server_sessions::routes::daemon::heartbeat::record_blob_fetch;
    let Some(w) = world("start_files_put_back").await else { return };
    let key = machine_key(&w).await;
    record_blob_fetch(&w.pool, w.machine, Some(true)).await;
    let mut older = line(&w, &key, true, false, false).await;
    let id = draft_with(&w, &large_files()).await;
    assert_eq!(launch(&w, &id).await, "queued");
    older.heartbeat(&json!({}));
    let failed = async {
        while status(&w, &id).await.as_deref() != Some("failed") {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), failed).await.expect("it says why at once");
    older.nothing_for(Duration::from_millis(300)).await;
    w.gone().await;
}

#[tokio::test]
async fn a_start_into_a_dead_connection_waits_and_goes_out_once_at_the_next() {
    let Some(w) = world("start_dead_line").await else { return };
    let key = machine_key(&w).await;
    let mut dead = line(&w, &key, false, false, false).await;
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    assert_eq!(status(&w, &id).await.as_deref(), Some("queued"), "the draft is what waits");
    // The queue tries it, and holds its lane, while the connection still counts as open.
    let trying = tokio::spawn({
        let (state, due) = (w.state.clone(), due(&w));
        async move { cctui_server_sessions::inbox::deliver::deliver_due(&state, 10, due).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!trying.is_finished(), "it waits for the machine to answer");

    let mut back = line(&w, &key, true, false, false).await;
    tokio::time::timeout(Duration::from_secs(3), back.starts.recv())
        .await
        .expect("the try that is on its way moves to the new connection");
    until_gone(&w, &id).await;
    back.nothing_for(Duration::from_secs(2)).await;
    dead.nothing_for(Duration::from_millis(1)).await;
    w.gone().await;
}

#[tokio::test]
async fn a_start_for_a_busy_machine_goes_out_when_the_same_connection_answers_again() {
    let Some(w) = world("start_busy_line").await else { return };
    let key = machine_key(&w).await;
    let mut busy = line(&w, &key, false, false, false).await;
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    busy.awake.send_replace(true);
    busy.next().await;
    until_gone(&w, &id).await;
    busy.nothing_for(Duration::from_secs(2)).await;
    w.gone().await;
}

#[tokio::test]
async fn a_link_that_always_needs_longer_than_a_person_waits_still_gets_its_start() {
    let Some(w) = world("start_slow_link").await else { return };
    let key = machine_key(&w).await;
    let mut slow = line(&w, &key, true, false, false).await;
    slow.slow.send_replace(Duration::from_millis(1500));
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    slow.next().await;
    until_gone(&w, &id).await;
    slow.nothing_for(Duration::from_secs(2)).await;
    w.gone().await;
}

#[tokio::test]
async fn a_start_whose_connection_dies_before_the_receipt_is_repeated_as_the_same_one() {
    let Some(w) = world("start_no_receipt").await else { return };
    let key = machine_key(&w).await;
    let mut dying = line(&w, &key, true, true, true).await;
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    let first = dying.next().await;
    let (state, row): (String, bool) = sqlx::query_as(
        "SELECT state, EXISTS (SELECT 1 FROM sessions s WHERE s.id = ml.session_id) \
         FROM machine_launches ml WHERE command_id = $1",
    )
    .bind(first.command)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), row), ("prepared", false), "the deadline of a lost start is off");

    let mut back = line(&w, &key, true, false, true).await;
    assert_eq!(back.next().await, first, "the daemon knows it by its ids");
    back.confirm(first);
    until_gone(&w, &id).await;
    back.nothing_for(Duration::from_secs(2)).await;
    w.gone().await;
}

/// A closed laptop wakes for some seconds every few minutes, and its connection dies each time.
#[tokio::test]
async fn a_start_reaches_a_machine_that_only_wakes_for_moments_once() {
    let Some(w) = world("start_dark_wake").await else { return };
    let key = machine_key(&w).await;
    let _dead = line(&w, &key, false, false, true).await;
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    let mut first = None;
    for _ in 0..2 {
        let mut moment = line(&w, &key, true, true, true).await;
        let start = moment.next().await;
        assert_eq!(*first.get_or_insert(start), start, "always the same start");
    }
    let mut back = line(&w, &key, true, false, true).await;
    let start = back.next().await;
    assert_eq!(Some(start), first);
    back.confirm(start);
    until_gone(&w, &id).await;
    back.nothing_for(Duration::from_secs(1)).await;
    w.gone().await;
}

#[tokio::test]
async fn a_start_nobody_ever_confirms_ends_with_its_name_and_the_reason() {
    let Some(w) = world("start_never_confirmed").await else { return };
    let key = machine_key(&w).await;
    let mut dying = line(&w, &key, true, true, false).await;
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    dying.next().await;
    let _back = line(&w, &key, true, false, false).await;
    let ended = async {
        loop {
            for sql in [
                "UPDATE events SET occurred_at = occurred_at - interval '1 hour' WHERE machine_id = $1",
                "UPDATE machine_launches SET updated_at = updated_at - interval '1 hour' \
         WHERE machine_id = $1",
            ] {
                sqlx::query(sql).bind(w.machine).execute(&w.pool).await.unwrap();
            }
            cctui_server_sessions::inbox::deliver::deliver_due(&w.state, 10, due(&w)).await;
            let rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT id, status, session_name, end_detail FROM sessions WHERE machine_uuid = $1",
            )
            .bind(w.machine)
            .fetch_all(&w.pool)
            .await
            .unwrap();
            if rows.iter().any(|row| row.1 != "queued") {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let rows = tokio::time::timeout(Duration::from_secs(10), ended).await.expect("it ends");
    let why = cctui_server_kernel::dispatch_types::NEVER_CONFIRMED.to_owned();
    assert_eq!(rows, [(id, "failed".into(), Some("water the plants".into()), Some(why))]);
    w.gone().await;
}

/// It has the start, but only its answer got lost. An older daemon would start a second session.
#[tokio::test]
async fn an_older_daemon_is_never_sent_a_start_twice() {
    let Some(w) = world("start_old_daemon").await else { return };
    let key = machine_key(&w).await;
    let mut dying = line(&w, &key, true, true, false).await;
    let id = draft(&w).await;
    assert_eq!(launch(&w, &id).await, "queued");
    let first = dying.next().await;

    let mut back = line(&w, &key, true, false, false).await;
    back.nothing_for(Duration::from_secs(3)).await;
    assert_eq!(status(&w, &id).await.as_deref(), Some("queued"), "it is waited for");
    back.confirm(first);
    until_gone(&w, &id).await;
    back.nothing_for(Duration::from_secs(1)).await;
    w.gone().await;
}

#[tokio::test]
async fn a_childs_start_waits_for_its_machine_inside_the_call() {
    let Some(w) = world("start_child").await else { return };
    let key = machine_key(&w).await;
    let mut busy = line(&w, &key, false, false, false).await;
    let parent = cctui_server_kernel::dispatch_types::Parent {
        session_id: Uuid::new_v4().to_string(),
        machine_uuid: w.machine,
        working_dir: Some(FOLDER.to_owned()),
        user_id: w.user,
        permission_mode: None,
    };
    let spec = serde_json::from_value(json!({
        "adapter_id": "claude-code", "working_dir": FOLDER, "prompt": "hello"
    }))
    .unwrap();
    let awake = busy.awake.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        awake.send_replace(true);
    });
    let (child, asked) = (Uuid::new_v4(), std::time::Instant::now());
    w.state.deliver_child(&parent, child, spec).await.expect("the call waited");
    assert!(asked.elapsed() >= Duration::from_millis(1500), "sent into a silent connection");
    assert_eq!(busy.next().await.command, child);
    busy.nothing_for(Duration::from_millis(500)).await;
    w.gone().await;
}

/// Its server sends a scheduled draft and dies before it can write down that it did.
#[tokio::test]
async fn a_scheduled_draft_whose_server_died_sending_it_starts_once() {
    use cctui_server_sessions::inbox::{claim, deliver};
    let Some(w) = world("start_scheduled_server_died").await else { return };
    let key = machine_key(&w).await;
    let mut taken = line(&w, &key, true, true, true).await;
    let id = draft(&w).await;
    let bus = &w.state.bus;
    cctui_server_sessions::scheduled_spawns::schedule(
        &w.pool,
        bus,
        &id,
        Some(w.user),
        chrono::Utc::now(),
    )
    .await
    .unwrap();
    let lane: Uuid = sqlx::query_scalar("SELECT id FROM inbox_lanes WHERE key = $1")
        .bind(cctui_server_sessions::scheduled_spawns::lane_key(&id))
        .fetch_one(&w.pool)
        .await
        .unwrap();
    let only = claim::LaneFilter { lane: Some(lane), machine: None };
    let held = claim::claim_lanes(&w.pool, 1, only).await.unwrap().remove(0);
    let server = tokio::spawn({
        let state = w.state.clone();
        async move { deliver::deliver_lane(&state, &held).await }
    });
    let first = taken.next().await;
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled(), "it died before it was through");
    assert_eq!(status(&w, &id).await.as_deref(), Some("draft"));
    for sql in [
        "UPDATE inbox_lanes SET claimed_until = NULL, claim_token = NULL WHERE id = $1",
        "UPDATE inbox_events SET status = 'pending', claim_token = NULL, next_attempt_at = now() \
         WHERE lane_id = $1",
    ] {
        sqlx::query(sql).bind(lane).execute(&w.pool).await.unwrap();
    }

    let mut back = line(&w, &key, true, false, true).await;
    deliver::deliver_due(&w.state, 1, only).await;
    deliver::deliver_due(&w.state, 10, due(&w)).await;
    assert_eq!(back.next().await, first, "the daemon knows it by its ids");
    back.confirm(first);
    until_gone(&w, &id).await;
    back.nothing_for(Duration::from_secs(1)).await;
    w.gone().await;
}

#[tokio::test]
async fn a_timer_is_not_spent_on_a_connection_that_died() {
    let Some(mut w) = world("start_timer_dead_line").await else { return };
    let key = machine_key(&w).await;
    let _dead = line(&w, &key, false, false, true).await;
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id, tempo, agent_state) \
         VALUES ($1, $2, $2, $3, $4, 'active', 'opencode', 'idle', 'done')",
    )
    .bind(&id)
    .bind(w.machine)
    .bind(w.user)
    .bind(FOLDER)
    .execute(&w.pool)
    .await
    .unwrap();
    let at = chrono::Utc::now() - chrono::Duration::seconds(1);
    cctui_server_sessions::keepalive::arm_timer(&w.pool, &id, at, "look again").await.unwrap();

    cctui_server_sessions::keepalive::sweep(&w.state).await;
    let (set, ticks): (bool, i32) = sqlx::query_as(
        "SELECT timer_at > now() AND timer_prompt = 'look again', timer_ticks \
         FROM session_timers WHERE session_id = $1",
    )
    .bind(&id)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!((set, ticks), (true, 0), "it waits for the machine and costs none of its wakes");

    w.commands = daemon(&w.state, w.machine);
    sqlx::query(
        "UPDATE session_timers SET timer_at = now(), put_off_to = now() WHERE session_id = $1",
    )
    .bind(&id)
    .execute(&w.pool)
    .await
    .unwrap();
    cctui_server_sessions::keepalive::sweep(&w.state).await;
    let woken = tokio::time::timeout(Duration::from_secs(5), w.commands.recv()).await;
    let woken = woken.expect("the machine is back").unwrap();
    assert!(matches!(woken, AdapterCommand::Reply { local_id, .. } if local_id == id));
    w.gone().await;
}
