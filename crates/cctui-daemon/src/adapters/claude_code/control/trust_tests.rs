use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

use super::test_support::*;
use super::*;

type Ops = Arc<Mutex<Vec<String>>>;

const BOUND: Duration = Duration::from_secs(5);
const SHORT: &str = "abcd1234";

fn fake_daemon(d: &Driver) -> Ops {
    let dir = d.cfg.jobs_root.parent().unwrap().join("daemon").join("00000000");
    std::fs::create_dir_all(&dir).unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("control.sock")).unwrap();
    let ops = Ops::default();
    let seen = Arc::clone(&ops);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { return };
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                if tokio::io::BufReader::new(read).read_line(&mut line).await.is_err() {
                    return;
                }
                let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                let op = req["op"].as_str().unwrap_or_default().to_owned();
                let killed = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(op);
                    seen.iter().any(|o| o == "kill")
                };
                let answer = json!({ "ok": true, "alive": !killed, "jobs": [] });
                let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
            });
        }
    });
    ops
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
    let ops = fake_daemon(&d);
    let events = d.events.clone();

    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    d.attach.set_trust_prompt(SHORT, true);
    d.apply_snapshot(vec![snap(SHORT, "running", None)]).await;
    let (local_id, request_id) = next_event(&mut rx, |e| match e {
        AdapterEvent::PermissionRequest { local_id, request_id, .. } => {
            Some((local_id, request_id))
        }
        _ => None,
    })
    .await;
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
