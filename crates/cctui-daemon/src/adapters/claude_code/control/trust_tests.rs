use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use super::test_support::*;
use super::*;

type Ops = Arc<Mutex<Vec<String>>>;
type Typed = Arc<Mutex<Vec<u8>>>;

const BOUND: Duration = Duration::from_secs(5);
const SHORT: &str = "abcd1234";
/// Claude Code 2.1.345's folder-trust dialog, as an attach repaints it.
const STARTUP_DIALOG: &[u8] = include_bytes!("../fixtures/trust_dialog_2.1.345.bin");

/// A claude daemon whose `attach` repaints `screen` and records what the
/// attacher types.
fn fake_daemon(d: &Driver, screen: Vec<u8>) -> (Ops, Typed) {
    let dir = d.cfg.jobs_root.parent().unwrap().join("daemon").join("00000000");
    std::fs::create_dir_all(&dir).unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("control.sock")).unwrap();
    let ops = Ops::default();
    let typed = Typed::default();
    let (seen, keys) = (Arc::clone(&ops), Arc::clone(&typed));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { return };
            let (seen, keys, screen) = (Arc::clone(&seen), Arc::clone(&keys), screen.clone());
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut read = tokio::io::BufReader::new(read);
                let mut line = String::new();
                if read.read_line(&mut line).await.is_err() {
                    return;
                }
                let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                let op = req["op"].as_str().unwrap_or_default().to_owned();
                let killed = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(op.clone());
                    seen.iter().any(|o| o == "kill")
                };
                let answer = json!({ "ok": true, "alive": !killed, "jobs": [] });
                let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
                if op != "attach" {
                    return;
                }
                let _ = write.write_all(&screen).await;
                let mut buf = [0_u8; 256];
                while let Ok(n @ 1..) = read.read(&mut buf).await {
                    keys.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            });
        }
    });
    (ops, typed)
}

async fn raise_trust_card(
    d: &mut Driver,
    rx: &mut mpsc::Receiver<AdapterEvent>,
) -> (String, String) {
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    d.attach.set_trust_prompt(SHORT, true);
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    next_event(rx, |e| match e {
        AdapterEvent::PermissionRequest { local_id, request_id, .. } => {
            Some((local_id, request_id))
        }
        _ => None,
    })
    .await
}

/// A `claude` whose `rm <short>` deletes that job's state, as the CLI does.
fn fake_claude(d: &mut Driver) {
    use std::os::unix::fs::PermissionsExt;
    let bin = d.cfg.jobs_root.parent().unwrap().join("claude");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = rm ] && rm -f '{}'/\"$2\"/state.json\n",
        d.cfg.jobs_root.display()
    );
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    d.cfg.claude_bin = bin.to_string_lossy().into_owned();
}

async fn next_event<T>(
    rx: &mut mpsc::Receiver<AdapterEvent>,
    mut pick: impl FnMut(AdapterEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(BOUND, async {
        loop {
            if let Some(found) = pick(rx.recv().await.expect("event stream open")) {
                return found;
            }
        }
    })
    .await
    .expect("the event arrives within the bound")
}

#[tokio::test]
async fn cancelled_trust_session_stays_ended_after_a_reply() {
    let (mut d, mut rx) = driver();
    fake_claude(&mut d);
    let (ops, _) = fake_daemon(&d, STARTUP_DIALOG.to_vec());
    let events = d.events.clone();

    let (local_id, request_id) = raise_trust_card(&mut d, &mut rx).await;
    let state = d.cfg.jobs_root.join(SHORT).join("state.json");
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, "{}").unwrap();

    let cancel = AdapterCommand::PermissionResponse {
        local_id: local_id.clone(),
        request_id,
        allow: false,
        option_id: Some("cancel".to_owned()),
    };
    d.route_command(&events, cancel).await;
    let reason = next_event(&mut rx, |e| match e {
        AdapterEvent::SessionEnded { reason, .. } => Some(reason),
        _ => None,
    })
    .await;
    assert_eq!(
        reason,
        EndReason::Other { detail: super::super::trust_prompt::DECLINED.to_owned() }
    );
    let done = tokio::time::timeout(BOUND, d.lanes.done_rx.recv()).await.unwrap().unwrap();
    d.finish_lane(&events, done).await;
    assert!(ops.lock().unwrap().contains(&"kill".to_owned()), "the worker is stopped");
    assert!(!state.exists(), "the job state is cleared, so nothing can resume it");

    d.apply_snapshot(Vec::new()).await;
    let before = ops.lock().unwrap().len();
    let reply_id = uuid::Uuid::new_v4();
    let reply = AdapterCommand::Reply {
        local_id: local_id.clone(),
        recover_auth: false,
        text: "are you there?".to_owned(),
        ask_picks: None,
        env: BTreeMap::new(),
        command_id: Some(reply_id),
        turn_id: None,
        prompt_id: None,
    };
    d.route_command(&events, reply).await;
    let mut seen = Vec::new();
    let ok = next_event(&mut rx, |e| {
        let found = match &e {
            AdapterEvent::CommandResult { command_id, ok, .. } if *command_id == reply_id => {
                Some(*ok)
            }
            _ => None,
        };
        seen.push(e);
        found
    })
    .await;
    assert!(!ok, "a reply to a declined session is refused");
    let after: Vec<String> = ops.lock().unwrap()[before..].to_vec();
    assert!(after.iter().all(|op| op == "has" || op == "list"), "nothing relaunched: {after:?}");
    assert!(
        !seen.iter().any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
        "the trust card does not come back"
    );
}

fn transcript_of(d: &Driver) -> std::path::PathBuf {
    let path = super::super::transcript::transcript_path(
        &d.cfg.projects_root,
        "/tmp",
        &format!("{SHORT}-uuid"),
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    path
}

#[tokio::test]
async fn trust_text_after_first_turn_does_not_raise_a_card() {
    let (mut d, mut rx) = driver();
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    std::fs::write(transcript_of(&d), "{\"type\":\"user\"}\n").unwrap();
    d.attach.set_trust_prompt(SHORT, true);
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok())
            .any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
        "dialog text drawn after a prompt ran is not Claude Code's startup dialog"
    );
    assert!(d.attach.snapshot(SHORT).unwrap().trust_disarmed);
}

#[tokio::test]
async fn resumed_worker_with_an_old_transcript_still_gets_its_trust_card() {
    let (mut d, mut rx) = driver();
    std::fs::write(transcript_of(&d), "{\"type\":\"user\"}\n").unwrap();
    let (_, request_id) = raise_trust_card(&mut d, &mut rx).await;
    assert_eq!(d.pending_trust_short(&request_id).as_deref(), Some(SHORT));
}

#[tokio::test]
async fn trust_answer_presses_accept_on_the_startup_dialog() {
    let (mut d, mut rx) = driver();
    let (_, typed) = fake_daemon(&d, STARTUP_DIALOG.to_vec());
    let (local_id, request_id) = raise_trust_card(&mut d, &mut rx).await;
    let short = d.pending_trust_short(&request_id).unwrap();
    let sock = d.ensure_socket().await.unwrap();

    let outcome = d.answer_trust(sock, &local_id, short, true).await;
    assert!(matches!(outcome, Ok(Handled::Done)), "{:?}", outcome.err());
    let want: &[u8] = b"\x1b[B\r";
    tokio::time::timeout(BOUND, async {
        while typed.lock().unwrap().as_slice() != want {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("typed {:?}", typed.lock().unwrap()));
}

#[tokio::test]
async fn trust_answer_refuses_when_screen_changed_since_the_dialog() {
    let (mut d, mut rx) = driver();
    let (_, typed) = fake_daemon(&d, super::super::trust_prompt::spoofed_permission_frame());
    let (local_id, request_id) = raise_trust_card(&mut d, &mut rx).await;
    let short = d.pending_trust_short(&request_id).unwrap();
    let sock = d.ensure_socket().await.unwrap();

    let outcome = d.answer_trust(sock, &local_id, short, true).await;
    assert!(outcome.is_err(), "Trust over a changed screen must be refused");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(typed.lock().unwrap().is_empty(), "no key reaches the worker");

    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    let resolved = next_event(&mut rx, |e| match e {
        AdapterEvent::PermissionResolved { request_id, .. } => Some(request_id),
        _ => None,
    })
    .await;
    assert_eq!(resolved, request_id, "the stale card is withdrawn");
}

#[tokio::test]
async fn unconfirmed_trust_cancel_keeps_job_files() {
    let (mut d, mut rx) = driver();
    fake_claude(&mut d);
    let (ops, typed) = fake_daemon(&d, super::super::trust_prompt::spoofed_permission_frame());
    let events = d.events.clone();
    let (local_id, request_id) = raise_trust_card(&mut d, &mut rx).await;
    let state = d.cfg.jobs_root.join(SHORT).join("state.json");
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, "{}").unwrap();

    let cancel = AdapterCommand::PermissionResponse {
        local_id,
        request_id,
        allow: false,
        option_id: Some("cancel".to_owned()),
    };
    d.route_command(&events, cancel).await;
    let done = tokio::time::timeout(BOUND, d.lanes.done_rx.recv()).await.unwrap().unwrap();
    d.finish_lane(&events, done).await;

    assert!(ops.lock().unwrap().contains(&"kill".to_owned()), "the worker is stopped");
    assert!(state.exists(), "the job state survives, so the session can be resumed");
    assert!(typed.lock().unwrap().is_empty(), "no key reaches the worker");
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok())
            .any(|e| matches!(e, AdapterEvent::SessionEnded { .. })),
        "the session is not ended as declined"
    );
}

/// The same in a folder inside a git repository, asking for all of it.
const REPOSITORY_DIALOG: &[u8] = include_bytes!("../fixtures/trust_dialog_repository_2.1.358.bin");

#[tokio::test]
async fn a_yes_to_the_folder_presses_nothing_on_a_question_for_the_repository() {
    use super::super::trust_prompt::{Scope, needs};
    for (asked, typed_len) in [(Scope::Folder, 0), (Scope::Repository, 4)] {
        let (mut d, mut rx) = driver();
        let (_, typed) = fake_daemon(&d, REPOSITORY_DIALOG.to_vec());
        d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
        let (local_id, request_id) = raise_trust_card(&mut d, &mut rx).await;
        let short = d.pending_trust_short(&request_id).unwrap();
        // The attach reads the real scope off the screen whenever it gets to it.
        d.attach.set_trust_scope(SHORT, Scope::Repository);
        d.pending_perms.get_mut(SHORT).unwrap().needs = needs(asked, "/w");
        let sock = d.ensure_socket().await.unwrap();
        let outcome = d.answer_trust(sock, &local_id, short, true).await;
        assert_eq!(outcome.is_ok(), asked == Scope::Repository);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(typed.lock().unwrap().len(), typed_len, "{asked:?}");
    }
}

fn start_notice(evt: AdapterEvent) -> Option<String> {
    match evt {
        AdapterEvent::Message { payload, .. } if payload["marker"] == "cctui/start-question" => {
            Some(payload["text"].as_str().unwrap().to_owned())
        }
        _ => None,
    }
}

/// The worker's screen stands still: the picture for the held attach is in, and is a minute old.
async fn stand_still(d: &Driver) {
    let drawn = async {
        while d.attach.snapshot(SHORT).is_none_or(|a| a.last_output_at.is_none()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(BOUND, drawn).await.expect("the held attach is drawn");
    d.attach.set_quiet_since(SHORT, std::time::SystemTime::now() - Duration::from_mins(1));
}

const UNKNOWN_QUESTION: &str = "\x1b[2J\x1b[H\u{2500}\u{2500}\u{2500}\r\n May the ferret drive?\r\n\r\n \
     \u{276f} No\r\n   Yes, let it\r\n\r\n Enter to confirm \u{b7} Esc to cancel\r\n";

#[tokio::test]
async fn an_unknown_question_at_the_start_is_told_once_with_its_text() {
    let (mut d, mut rx) = driver();
    let (_, typed) = fake_daemon(&d, UNKNOWN_QUESTION.as_bytes().to_vec());
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    stand_still(&d).await;
    let told = async {
        loop {
            d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let Some(text) = std::iter::from_fn(|| rx.try_recv().ok()).find_map(start_notice) {
                return text;
            }
            // On a slow machine a read may get no picture; then the next one does.
            if d.start_questions.got_no_picture(SHORT) {
                d.start_questions.hurry();
            }
        }
    };
    let text = tokio::time::timeout(BOUND, told).await.expect("the question is told");
    assert!(text.contains("May the ferret drive?") && text.contains("Yes, let it"), "{text}");
    assert!(!text.contains('\u{2500}'), "{text}");
    assert!(!d.start_questions.due(SHORT, Instant::now() + Duration::from_mins(1)), "told once");
    assert!(typed.lock().unwrap().is_empty(), "no key reaches the worker");
}

#[tokio::test]
async fn a_worker_whose_screen_does_not_come_is_read_again() {
    let (mut d, _rx) = driver();
    let _daemon = fake_daemon(&d, Vec::new());
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    d.attach.set_quiet_since(SHORT, std::time::SystemTime::now() - Duration::from_mins(1));
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    let read = async {
        while !d.start_questions.got_no_picture(SHORT) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(BOUND, read).await.expect("the read comes to its end");
}

#[tokio::test]
async fn no_start_question_is_told_when_nothing_waits_or_the_session_ran() {
    for (screen, transcript, quiet) in [
        ("\u{2500}\u{2500}\r\n> \r\n\u{2500}\u{2500}\r\n", false, true),
        (UNKNOWN_QUESTION, true, true),
        (UNKNOWN_QUESTION, false, false),
    ] {
        let (mut d, mut rx) = driver();
        let _daemon = fake_daemon(&d, screen.as_bytes().to_vec());
        if transcript {
            std::fs::write(transcript_of(&d), "{\"type\":\"user\"}\n").unwrap();
        }
        d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
        let back = Duration::from_secs(if quiet { 60 } else { 0 });
        d.attach.set_quiet_since(SHORT, std::time::SystemTime::now() - back);
        d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).find_map(start_notice).is_none());
    }
}
