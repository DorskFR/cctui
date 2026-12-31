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
                    if let AdapterCommand::Spawn { command_id, session_id, .. } = *command {
                        if dies {
                            asleep.send_replace(false);
                        }
                        let start = Start { command: command_id.unwrap(), session: session_id };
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
    let req: cctui_proto::api::SpawnRequest = serde_json::from_value(json!({
        "machine_id": w.machine.to_string(),
        "working_dir": FOLDER,
        "permission_mode": "yolo",
        "adapter_id": "claude-code",
        "prompt": "hello",
        "save_draft": true,
    }))
    .unwrap();
    store_spawn_row(&w.state, &req, w.machine, &[], SessionRowStatus::Draft)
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
    back.next().await;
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

    let mut back = line(&w, &key, true, false, true).await;
    assert_eq!(back.next().await, first, "the daemon knows it by its ids");
    back.confirm(first);
    until_gone(&w, &id).await;
    back.nothing_for(Duration::from_secs(2)).await;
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
