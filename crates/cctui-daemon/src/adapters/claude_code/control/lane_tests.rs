use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::sync::Notify;

use super::test_support::*;
use super::*;

type Ops = Arc<Mutex<Vec<(String, String, String)>>>;

const BOUND: Duration = Duration::from_secs(5);

/// A `reply` to `held` waits for `release`; a worker is alive until killed.
fn fake_daemon(d: &Driver, held: &str, release: Arc<Notify>) -> Ops {
    let dir = d.cfg.jobs_root.parent().unwrap().join("daemon").join("00000000");
    std::fs::create_dir_all(&dir).unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("control.sock")).unwrap();
    let ops = Ops::default();
    let seen = Arc::clone(&ops);
    let held = held.to_owned();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { return };
            let (seen, held, release) = (Arc::clone(&seen), held.clone(), Arc::clone(&release));
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                if tokio::io::BufReader::new(read).read_line(&mut line).await.is_err() {
                    return;
                }
                let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                let field = |k: &str| req[k].as_str().unwrap_or_default().to_owned();
                let (op, short) = (field("op"), field("short"));
                let killed = {
                    let mut seen = seen.lock().unwrap();
                    let killed = seen.iter().any(|(o, s, _)| o == "kill" && *s == short);
                    seen.push((op.clone(), short.clone(), field("text")));
                    killed
                };
                if op == "reply" && short == held {
                    release.notified().await;
                }
                let answer = json!({ "ok": true, "alive": !killed, "jobs": [] });
                let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
            });
        }
    });
    ops
}

/// Mid-turn, so a reply skips the composer clear and the Enter.
fn live(d: &mut Driver, short: &str) -> String {
    let local_id = format!("{short}-0000-4000-8000-000000000000");
    d.short_by_session.insert(local_id.clone(), short.to_owned());
    d.roster.insert(short.to_owned());
    let status = StatusSnapshot {
        tempo: Some("active".into()),
        state: Some("working".into()),
        detail: None,
        name: None,
        activity: None,
        model: None,
        effort: None,
        source: None,
        version: None,
        started_at: None,
        asking: false,
    };
    d.last_status.insert(short.to_owned(), status);
    local_id
}

fn reply(local_id: &str, text: &str) -> (AdapterCommand, uuid::Uuid) {
    let id = uuid::Uuid::new_v4();
    let cmd = AdapterCommand::Reply {
        local_id: local_id.to_owned(),
        recover_auth: false,
        text: text.to_owned(),
        ask_picks: None,
        env: BTreeMap::new(),
        command_id: Some(id),
        turn_id: None,
        prompt_id: None,
    };
    (cmd, id)
}

async fn command_result(rx: &mut mpsc::Receiver<AdapterEvent>, id: uuid::Uuid) -> bool {
    tokio::time::timeout(BOUND, async {
        loop {
            match rx.recv().await.expect("event stream open") {
                AdapterEvent::CommandResult { command_id, ok, .. } if command_id == id => {
                    return ok;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the command reports within the bound")
}

fn ops_for(ops: &Ops, short: &str) -> Vec<(String, String)> {
    let ops = ops.lock().unwrap();
    ops.iter().filter(|(_, s, _)| s == short).map(|(o, _, t)| (o.clone(), t.clone())).collect()
}

async fn until_op(ops: &Ops, short: &str, op: &str, count: usize) {
    tokio::time::timeout(BOUND, async {
        while ops_for(ops, short).iter().filter(|(o, _)| o == op).count() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{short} never saw {count} `{op}`: {:?}", ops_for(ops, short)));
}

async fn finish_next_lane(d: &mut Driver) {
    let done = tokio::time::timeout(BOUND, d.lanes.done_rx.recv())
        .await
        .expect("the lane frees within the bound")
        .expect("lane channel open");
    let events = d.events.clone();
    d.finish_lane(&events, done).await;
}

#[tokio::test]
async fn a_slow_reply_to_one_session_holds_up_no_other_session_and_no_poll() {
    let (mut d, mut rx) = driver();
    let release = Arc::new(Notify::new());
    let ops = fake_daemon(&d, "a1a1a1a1", Arc::clone(&release));
    let slow = live(&mut d, "a1a1a1a1");
    let other = live(&mut d, "b2b2b2b2");
    let events = d.events.clone();

    let (cmd, slow_id) = reply(&slow, "slow");
    tokio::time::timeout(BOUND, d.route_command(&events, cmd))
        .await
        .expect("a reply only enqueues its delivery");
    until_op(&ops, "a1a1a1a1", "reply", 1).await;

    let (cmd, other_id) = reply(&other, "meanwhile");
    tokio::time::timeout(BOUND, d.route_command(&events, cmd)).await.unwrap();
    assert!(command_result(&mut rx, other_id).await, "another session is delivered meanwhile");
    let _ = tokio::time::timeout(BOUND, d.poll_once()).await.expect("the poll runs meanwhile");
    assert!(d.lanes.is_busy(&slow), "the slow reply is still in flight");

    release.notify_one();
    assert!(command_result(&mut rx, slow_id).await);
}

#[tokio::test]
async fn two_replies_to_one_session_are_delivered_in_order() {
    let (mut d, mut rx) = driver();
    let release = Arc::new(Notify::new());
    let ops = fake_daemon(&d, "c3c3c3c3", Arc::clone(&release));
    let session = live(&mut d, "c3c3c3c3");
    let events = d.events.clone();

    let (first, first_id) = reply(&session, "first");
    let (second, second_id) = reply(&session, "second");
    d.route_command(&events, first).await;
    d.route_command(&events, second).await;
    assert_eq!(d.lanes.queued(&session), 1, "the second reply waits behind the first");
    until_op(&ops, "c3c3c3c3", "reply", 1).await;

    release.notify_one();
    assert!(command_result(&mut rx, first_id).await);
    finish_next_lane(&mut d).await;
    until_op(&ops, "c3c3c3c3", "reply", 2).await;
    release.notify_one();
    assert!(command_result(&mut rx, second_id).await);

    let texts: Vec<String> = ops_for(&ops, "c3c3c3c3")
        .into_iter()
        .filter(|(op, _)| op == "reply")
        .map(|(_, text)| text)
        .collect();
    assert_eq!(texts, ["first", "second"]);
}

#[tokio::test]
async fn a_remove_racing_a_reply_on_one_session_runs_after_the_reply() {
    let (mut d, mut rx) = driver();
    d.cfg.claude_bin = "/nonexistent/claude-bin".to_owned();
    let release = Arc::new(Notify::new());
    let ops = fake_daemon(&d, "d4d4d4d4", Arc::clone(&release));
    let session = live(&mut d, "d4d4d4d4");
    let events = d.events.clone();

    let (cmd, reply_id) = reply(&session, "last words");
    d.route_command(&events, cmd).await;
    let remove_id = uuid::Uuid::new_v4();
    let remove = AdapterCommand::Remove {
        local_id: session.clone(),
        command_id: Some(remove_id),
        initiator: RemoveInitiator::User,
    };
    d.route_command(&events, remove).await;
    assert_eq!(d.lanes.queued(&session), 1, "the remove waits behind the reply");
    until_op(&ops, "d4d4d4d4", "reply", 1).await;

    release.notify_one();
    assert!(command_result(&mut rx, reply_id).await);
    finish_next_lane(&mut d).await;
    assert!(!command_result(&mut rx, remove_id).await, "the test has no `claude` to rm with");

    let order: Vec<String> = ops_for(&ops, "d4d4d4d4").into_iter().map(|(op, _)| op).collect();
    let at = |op: &str| order.iter().position(|o| o == op).unwrap_or_else(|| panic!("{order:?}"));
    assert!(at("reply") < at("kill"), "the worker is killed only after the reply: {order:?}");
}

/// A message queued behind another is not typed any more once the session is removed.
#[tokio::test]
async fn a_removal_drops_a_message_not_typed_yet() {
    let (mut d, mut rx) = driver();
    d.cfg.claude_bin = "/nonexistent/claude-bin".to_owned();
    let release = Arc::new(Notify::new());
    let ops = fake_daemon(&d, "d5d5d5d5", Arc::clone(&release));
    let session = live(&mut d, "d5d5d5d5");
    let events = d.events.clone();
    for text in ["on its way", "too late"] {
        d.route_command(&events, reply(&session, text).0).await;
    }
    let remove_id = uuid::Uuid::new_v4();
    let remove = AdapterCommand::Remove {
        local_id: session.clone(),
        command_id: Some(remove_id),
        initiator: RemoveInitiator::User,
    };
    d.route_command(&events, remove).await;
    until_op(&ops, "d5d5d5d5", "reply", 1).await;
    // One permit for each reply that comes, so that a wrong second one shows instead of hanging.
    release.notify_one();
    finish_next_lane(&mut d).await;
    release.notify_one();
    while next_result(&mut d, &mut rx).await != remove_id {}
    let typed: Vec<_> =
        ops_for(&ops, "d5d5d5d5").into_iter().filter(|(op, _)| op == "reply").collect();
    assert_eq!(typed, [("reply".to_owned(), "on its way".to_owned())]);
}

/// The session whose prompt the worker's daemon lists, and the prompt.
const PROMPTED: (&str, &str) = ("abababab", "approve Bash: make");

/// A worker with a permission prompt over a typed message. The prompt goes with `1`, the message
/// with the Enter after its `answer` keys. Returns every key typed.
fn worker_with_a_prompt(d: &Driver, answer: usize) -> Arc<Mutex<Vec<u8>>> {
    worker_with_prompt_state(d, answer, Arc::default())
}

fn worker_with_prompt_state(
    d: &Driver,
    answer: usize,
    cleared: Arc<AtomicBool>,
) -> Arc<Mutex<Vec<u8>>> {
    use tokio::io::AsyncReadExt as _;
    let dir = d.cfg.jobs_root.parent().unwrap().join("daemon").join("00000000");
    std::fs::create_dir_all(&dir).unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("control.sock")).unwrap();
    let keys = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&keys);
    let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { return };
            let (seen, killed, cleared) =
                (Arc::clone(&seen), Arc::clone(&killed), Arc::clone(&cleared));
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut reader = tokio::io::BufReader::new(read);
                let mut line = String::new();
                let _ = reader.read_line(&mut line).await;
                killed.fetch_or(line.contains("\"kill\""), Ordering::SeqCst);
                let alive = !killed.load(Ordering::SeqCst);
                let mut said = json!({ "ok": true, "alive": alive, "jobs": [] });
                let via_hook = cleared.load(Ordering::SeqCst);
                if !via_hook && seen.lock().unwrap().is_empty() {
                    let (short, needs) = PROMPTED;
                    said["jobs"] = json!([{ "short": short, "tempo": "blocked", "needs": needs }]);
                }
                let _ = write.write_all(format!("{said}\n").as_bytes()).await;
                if !line.contains("\"attach\"") {
                    return;
                }
                let screen = match seen.lock().unwrap().as_slice() {
                    [] if !via_hook => " Do you want to proceed?\n > 1. Yes\n   2. No\n",
                    typed if typed.len() == if via_hook { 1 } else { answer + 1 } => {
                        "────\n❯ \n────\n"
                    }
                    _ => "────\n❯ line one\n  line two\n────\n",
                };
                let _ = write.write_all(screen.as_bytes()).await;
                let mut key = [0_u8; 16];
                while let Ok(n @ 1..) = reader.read(&mut key).await {
                    seen.lock().unwrap().extend_from_slice(&key[..n]);
                }
            });
        }
    });
    keys
}

/// A message behind a permission prompt waits, is not confirmed, and lets the answer pass that it
/// waits for; its own Enter follows the answer.
#[tokio::test]
async fn a_message_behind_a_prompt_lets_the_answer_pass() {
    let (mut d, mut rx) = driver();
    let cleared = Arc::new(AtomicBool::new(false));
    let keys = worker_with_prompt_state(&d, 2, Arc::clone(&cleared));
    let (short, _) = PROMPTED;
    let session = live(&mut d, short);
    let request_id = "hook-permission".to_owned();
    let (decision, reply_from_hook) = tokio::sync::oneshot::channel();
    d.pending_perm_hooks.lock().unwrap().insert(
        (session.clone(), request_id.clone()),
        super::super::ParkedHook {
            decision,
            asked: super::super::Asked::new("Bash", &json!({ "command": "make" })),
            dialog: false,
        },
    );
    let hook = tokio::spawn(async move {
        assert!(reply_from_hook.await.unwrap());
        cleared.store(true, Ordering::SeqCst);
    });
    let events = d.events.clone();
    let (cmd, id) = reply(&session, "line one\nline two");
    d.route_command(&events, cmd).await;
    let answer = AdapterCommand::PermissionResponse {
        local_id: session.clone(),
        request_id,
        allow: true,
        option_id: None,
    };
    d.route_command(&events, answer).await;
    assert_eq!(d.lanes.queued(&session), 1, "no answer into a message being typed");
    finish_next_lane(&mut d).await;
    assert_eq!(d.lanes.queued(&session), 0, "the answer went ahead");
    assert!(d.lanes.is_busy(&session), "the message still waits");
    assert!(command_result(&mut rx, id).await, "taken once the prompt was gone");
    hook.await.unwrap();
    assert_eq!(keys.lock().unwrap().as_slice(), b"\r");
}

/// Removing a session ends the wait of a message in its input line. Nothing is reported for it:
/// a sender told of a failure would send again and wake the session.
#[tokio::test]
async fn removing_a_session_calls_a_waiting_message_off() {
    let (mut d, mut rx) = driver();
    d.cfg.claude_bin = "/nonexistent/claude-bin".to_owned();
    let keys = worker_with_a_prompt(&d, 2);
    let session = live(&mut d, "cdcdcdcd");
    let events = d.events.clone();
    let (cmd, reply_id) = reply(&session, "line one\nline two");
    d.route_command(&events, cmd).await;
    finish_next_lane(&mut d).await;
    let remove_id = uuid::Uuid::new_v4();
    let remove = AdapterCommand::Remove {
        local_id: session.clone(),
        command_id: Some(remove_id),
        initiator: RemoveInitiator::User,
    };
    d.route_command(&events, remove).await;
    assert_eq!(next_result(&mut d, &mut rx).await, remove_id, "never {reply_id}");
    assert!(keys.lock().unwrap().is_empty(), "no key into the prompt");
}

/// A message of another session that waits for its worker is on disk for the next daemon, until
/// the session is removed.
#[tokio::test]
async fn a_peer_message_that_waits_in_its_lane_outlives_the_daemon() {
    let (mut d, mut rx) = driver();
    d.cfg.claude_bin = "/nonexistent/claude-bin".to_owned();
    let _keys = worker_with_a_prompt(&d, 9);
    let session = live(&mut d, "bcbcbcbc");
    let store = d.cfg.peer_queue_path.clone();
    let kept = |id: &str| super::peer_queue::PeerQueue::open(store.clone()).contains_key(id);
    let peer = "<cctui-peer-message from=\"x\">\nhi\n</cctui-peer-message>";
    d.send_message(session.clone(), peer.to_owned()).await.unwrap();
    finish_next_lane(&mut d).await;
    assert!(d.lanes.is_waiting(&session));
    assert!(kept(&session), "a restart now must not lose it");

    let events = d.events.clone();
    let remove_id = uuid::Uuid::new_v4();
    let remove = AdapterCommand::Remove {
        local_id: session.clone(),
        command_id: Some(remove_id),
        initiator: RemoveInitiator::User,
    };
    d.route_command(&events, remove).await;
    assert_eq!(next_result(&mut d, &mut rx).await, remove_id);
    assert!(!kept(&session), "called off with its session");
}

/// The daemon stops while messages wait, and nobody else has them any more: its server restarts
/// first at every release. What it has not begun to type is delivered by the next one, in order. What
/// stands in the input line may still be sent from there.
#[tokio::test]
async fn messages_not_typed_yet_are_delivered_by_the_next_daemon() {
    use crate::replyledger::{Repeat, repeated};
    for (short, typed) in [("fafafafa", false), ("fbfbfbfb", true)] {
        let (mut d, _rx) = driver();
        let _keys = worker_with_a_prompt(&d, 9);
        let session = live(&mut d, short);
        if !typed {
            d.last_status.get_mut(short).unwrap().tempo = Some("blocked".into());
        }
        let events = d.events.clone();
        let mut ids = Vec::new();
        // Of one line, the worker sends it off by itself.
        let first = if typed { "line one\nline two" } else { "line one" };
        for text in [first, "line three", "line four"] {
            let (mut cmd, id) = reply(&session, text);
            if let AdapterCommand::Reply { env, .. } = &mut cmd {
                env.insert("ANTHROPIC_AUTH_TOKEN".into(), "cctui_s_secret".into());
            }
            assert_eq!(repeated(id), None);
            d.route_command(&events, cmd).await;
            ids.push(id);
        }
        finish_next_lane(&mut d).await;
        assert!(d.lanes.is_waiting(&session));
        d.shutdown.cancel();
        d.leave_waiting().await;
        let store = d.cfg.jobs_root.with_file_name("waiting-replies.json");
        let kept = std::fs::read_to_string(&store).unwrap();
        assert!(!kept.contains("secret"), "no token on disk");

        let (mut next, mut rx) = driver();
        next.waiting_replies =
            Arc::new(super::waiting_replies::WaitingReplies::open(Some(store.clone())));
        assert_eq!(repeated(ids[1]), Some(Repeat::Working), "a repeat is not refused");
        let ops = fake_daemon(&next, "nobody", Arc::default());
        assert_eq!(live(&mut next, short), session);
        let events = next.events.clone();
        next.deliver_left(&events).await;
        assert!(!store.exists(), "once");
        let left = &ids[usize::from(typed)..];
        for id in left {
            assert_eq!(next_result(&mut next, &mut rx).await, *id);
        }
        let texts: Vec<String> = ops_for(&ops, short)
            .into_iter()
            .filter(|(op, _)| op == "reply")
            .map(|(_, text)| text)
            .collect();
        let all = ["line one", "line three", "line four"];
        assert_eq!(texts, all[usize::from(typed)..], "{short}");
        assert!(next.waiting_replies.take().is_empty());
    }
}

/// The Claude daemon answers, but its list fails: the messages wait for it a while, not for good.
#[tokio::test]
async fn left_messages_do_not_wait_for_a_list_that_keeps_failing() {
    let (mut d, mut rx) = driver();
    let ops = fake_daemon(&d, "nobody", Arc::default());
    let session = live(&mut d, "fdfdfdfd");
    let store = d.cfg.jobs_root.with_file_name("waiting-replies.json");
    let (left, left_id) = reply(&session, "left behind");
    std::fs::write(&store, serde_json::to_vec(&[left]).unwrap()).unwrap();
    d.waiting_replies = Arc::new(super::waiting_replies::WaitingReplies::open(Some(store)));
    let (new, new_id) = reply(&session, "a new one");
    assert!(d.waiting_replies.behind(new).is_none(), "it lines up");

    let events = d.events.clone();
    d.after_poll(&events, false).await;
    assert!(ops_for(&ops, "fdfdfdfd").is_empty(), "the next list may succeed");
    d.left_until = Instant::now();
    d.after_poll(&events, false).await;
    assert_eq!(next_result(&mut d, &mut rx).await, left_id);
    assert_eq!(next_result(&mut d, &mut rx).await, new_id);
}

/// An option picked in a card is a bare number: after a restart it could land on another question.
#[tokio::test]
async fn a_picked_option_does_not_wait_for_the_next_daemon() {
    let (mut d, mut rx) = driver();
    let _keys = worker_with_a_prompt(&d, 9);
    let session = live(&mut d, "fcfcfcfc");
    d.last_status.get_mut("fcfcfcfc").unwrap().tempo = Some("blocked".into());
    let events = d.events.clone();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let (mut cmd, id) = reply(&session, "Yes");
        if let AdapterCommand::Reply { ask_picks, .. } = &mut cmd {
            *ask_picks = Some(vec![vec![0]]);
        }
        d.route_command(&events, cmd).await;
        ids.push(id);
    }
    finish_next_lane(&mut d).await;
    d.shutdown.cancel();
    d.leave_waiting().await;
    assert!(!d.cfg.jobs_root.with_file_name("waiting-replies.json").exists());
    let mut told = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AdapterEvent::CommandResult { command_id, ok: false, .. } = event {
            told.push(command_id);
        }
    }
    ids.sort_unstable();
    told.sort_unstable();
    assert_eq!(told, ids, "the page shows both red");
}

/// The next command that reports, with the lanes served meanwhile.
async fn next_result(d: &mut Driver, rx: &mut mpsc::Receiver<AdapterEvent>) -> uuid::Uuid {
    let events = d.events.clone();
    let reported = tokio::time::timeout(BOUND * 4, async {
        loop {
            tokio::select! {
                done = d.lanes.done_rx.recv() => {
                    let done = done.unwrap();
                    d.finish_lane(&events, done).await;
                }
                event = rx.recv() => {
                    if let AdapterEvent::CommandResult { command_id, .. } = event.unwrap() {
                        return command_id;
                    }
                }
            }
        }
    });
    reported.await.expect("a command reports")
}

/// What was said before the session is removed is not typed into it any more, and holds up nothing.
#[tokio::test]
async fn a_removal_drops_every_message_before_it() {
    let (mut d, mut rx) = driver();
    d.cfg.claude_bin = "/nonexistent/claude-bin".to_owned();
    let keys = worker_with_a_prompt(&d, 2);
    let session = live(&mut d, "efefefef");
    let events = d.events.clone();
    for text in ["line one\nline two", "line three\nline four"] {
        let (cmd, _) = reply(&session, text);
        d.route_command(&events, cmd).await;
    }
    finish_next_lane(&mut d).await;
    let remove_id = uuid::Uuid::new_v4();
    let remove = AdapterCommand::Remove {
        local_id: session.clone(),
        command_id: Some(remove_id),
        initiator: RemoveInitiator::User,
    };
    d.route_command(&events, remove).await;
    assert_eq!(d.lanes.queued(&session), 2);
    assert_eq!(next_result(&mut d, &mut rx).await, remove_id);
    assert!(keys.lock().unwrap().is_empty(), "no key into the prompt");
}

/// A message waits behind an open question. The answer picked on the page goes to the form at
/// once and is reported; the message follows it. Words of one's own close the form and are typed
/// behind the message.
#[tokio::test]
async fn an_answer_reaches_its_question_past_a_waiting_message() {
    let asked = json!([{ "question": "Do you want to proceed?", "options": [{"label":"Yes"},{"label":"No"}] }]);
    for picked in [true, false] {
        let (mut d, mut rx) = driver();
        let keys = worker_with_a_prompt(&d, 1);
        let session = live(&mut d, "a9a9a9a9");
        let events = d.events.clone();
        let (cmd, message) = reply(&session, "line one\nline two");
        d.route_command(&events, cmd).await;
        finish_next_lane(&mut d).await;
        assert!(d.lanes.is_waiting(&session));
        d.pending_asks.lock().unwrap().insert(session.clone(), Some(asked.clone()));

        let (mut cmd, answer) = reply(&session, "Yes");
        if let AdapterCommand::Reply { ask_picks, .. } = &mut cmd {
            *ask_picks = picked.then(|| vec![vec![0]]);
        }
        d.route_command(&events, cmd).await;
        assert_eq!(d.lanes.queued(&session), usize::from(!picked));
        let first = tokio::time::timeout(BOUND, async {
            while keys.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            keys.lock().unwrap().clone()
        });
        let want: &[u8] = if picked { b"1" } else { b"\x1b" };
        assert_eq!(first.await.expect("the form is answered"), want);
        let next = if picked { answer } else { message };
        assert!(command_result(&mut rx, next).await);
    }
}

/// The question was answered in the terminal, and a permission prompt is up by now. The pick types
/// no key into it: it goes through the lane again as a message, behind the one that waits.
#[tokio::test]
async fn a_late_pick_waits_behind_the_message_and_answers_no_other_prompt() {
    let (mut d, mut rx) = driver();
    let keys = worker_with_a_prompt(&d, 1);
    let session = live(&mut d, PROMPTED.0);
    let events = d.events.clone();
    let (cmd, _) = reply(&session, "line one\nline two");
    d.route_command(&events, cmd).await;
    finish_next_lane(&mut d).await;
    assert!(d.lanes.is_waiting(&session));
    let asked = json!([{ "question": "Go on?", "options": [{"label":"Yes"},{"label":"No"}] }]);
    d.pending_asks.lock().unwrap().insert(session.clone(), Some(asked));

    let (mut cmd, _) = reply(&session, "Yes");
    if let AdapterCommand::Reply { ask_picks, .. } = &mut cmd {
        *ask_picks = Some(vec![vec![0]]);
    }
    d.route_command(&events, cmd).await;
    assert_eq!(d.lanes.queued(&session), 0);
    finish_next_lane(&mut d).await;
    assert_eq!(d.lanes.queued(&session), 1, "the words are not lost");
    assert!(keys.lock().unwrap().is_empty(), "no key into the prompt");
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event, AdapterEvent::CommandResult { .. }), "not done yet: {event:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_reseed_skips_sessions_pulled_within_the_interval_and_runs_off_the_loop() {
    let (mut d, _rx) = driver();
    let fresh = live(&mut d, "e0e0e0e0");
    let stale: Vec<String> = (0..8).map(|n| live(&mut d, &format!("f000000{n}"))).collect();
    d.pulls.note(&fresh);
    let interval = Duration::from_hours(1);

    let mut targets = d.reseed_targets(interval);
    targets.sort();
    assert_eq!(targets, stale, "a session pulled at launch is not pulled again");

    let started = tokio::time::Instant::now();
    let task = reseed::spawn_reseed(targets, d.pulls.clone(), |_| async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        anyhow::Ok(true)
    });
    assert!(!task.is_finished(), "the pass runs on its own task");
    assert_eq!(task.await.unwrap(), 8);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(3),
        "eight 1s pulls, four at a time: {took:?}"
    );
    assert!(d.reseed_targets(interval).is_empty(), "every pulled session is fresh now");
}
