use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

use super::super::settings::ConfigRootOverride;
use super::super::test_support::{driver, launch_argv_spec, snap};
use super::super::{AdapterEvent, Driver, reply, socket};
use super::{NotBegun, keep, kept, waits};

const CONTEXT: &str = "<cctui-session-context>\nsession: a\n</cctui-session-context>";
const SPOKEN: &str =
    "<cctui-session-context voice=\"spoken\">\nbody\n</cctui-session-context>\n\nhi";
const PEER: &str = "<cctui-peer-message from=\"a\">\nhi\n</cctui-peer-message>";

fn not_begun() -> NotBegun {
    NotBegun {
        context: CONTEXT.into(),
        cwd: "/tmp".into(),
        name: Some("a".into()),
        model: Some("claude-sonnet-5-6".into()),
        effort: Some("low".into()),
    }
}

fn session() -> (String, String) {
    let id = uuid::Uuid::new_v4().to_string();
    (id[..8].to_owned(), id)
}

/// A claude daemon that records each request. The worker is not alive before a `dispatch`, unless
/// `alive`; a `reply` is answered with `taken`.
fn claude(sock: &Path, alive: bool, taken: &'static str) -> Arc<Mutex<Vec<Value>>> {
    let listener = tokio::net::UnixListener::bind(sock).unwrap();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut reader = tokio::io::BufReader::new(read);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let op = request["op"].as_str().unwrap().to_owned();
            log.lock().unwrap().push(request);
            let up = alive || log.lock().unwrap().iter().any(|r| r["op"] == "dispatch");
            let answer = if op == "reply" {
                taken.to_owned()
            } else {
                json!({"ok": true, "alive": up, "jobs": []}).to_string()
            };
            let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
            if op == "attach" {
                let _ = reader.read_to_end(&mut Vec::new()).await;
            }
        }
    });
    seen
}

fn typed(seen: &Mutex<Vec<Value>>) -> Vec<String> {
    let seen = seen.lock().unwrap().clone();
    let replies = seen.iter().filter(|r| r["op"] == "reply");
    replies.map(|r| r["text"].as_str().unwrap().to_owned()).collect()
}

fn job(d: &Driver, sock: &Path, id: &str, text: &str) -> reply::ReplyJob {
    let mut job = d.reply_job(sock, id, text, None, BTreeMap::new(), None).unwrap();
    job.type_at_once();
    job
}

async fn deliver(job: reply::ReplyJob) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(20), Box::pin(job.deliver())).await.unwrap()
}

const TAKEN: &str = "{\"ok\":true}";
const REFUSED: &str = "{\"ok\":false,\"error\":\"no\"}";

#[tokio::test]
async fn the_first_message_alone_carries_the_context() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let sock = tmp.path().join("s");
    let seen = claude(&sock, true, TAKEN);
    let (d, _events) = driver();
    let (short, id) = session();
    keep(&short, &not_begun()).unwrap();

    deliver(job(&d, &sock, &id, "/model opus")).await.unwrap();
    assert!(waits(&short), "a command carries nothing and leaves it");
    // Both are built before the first one is typed.
    let (one, two) = (job(&d, &sock, &id, "one"), job(&d, &sock, &id, "two"));
    deliver(one).await.unwrap();
    assert!(!waits(&short), "it is delivered");
    deliver(two).await.unwrap();
    d.short_by_session.insert(id.clone(), short);
    deliver(job(&d, &sock, &id, "three")).await.unwrap();

    let first = format!("{CONTEXT}\n\none");
    assert_eq!(typed(&seen), ["/model opus", &first, "two", "three"]);
}

/// A message is made ready while another one is delivered.
#[test]
fn two_at_the_same_time_do_not_both_get_it() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let (short, _) = session();
    let begin = std::sync::Barrier::new(2);
    let mut twice = 0;
    for _ in 0..3000 {
        keep(&short, &not_begun()).unwrap();
        let carried = || {
            let _root = ConfigRootOverride::set(tmp.path());
            begin.wait();
            super::take(&short, "hi").inspect(super::FirstContext::sent).is_some()
        };
        let both = std::thread::scope(|s| {
            let (one, two) = (s.spawn(carried), s.spawn(carried));
            [one.join().unwrap(), two.join().unwrap()]
        });
        assert!(both.contains(&true));
        twice += usize::from(both == [true, true]);
    }
    assert_eq!(twice, 0, "times both carried it");
    assert!(super::take(&short, "hi").is_none());
    keep(&short, &not_begun()).unwrap();
    assert!(super::take(&short, "hi").is_some(), "finding nothing holds nothing back");
}

#[tokio::test]
async fn a_message_that_did_not_get_through_leaves_the_context_to_the_next_one() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let (d, _events) = driver();
    let (short, id) = session();
    keep(&short, &not_begun()).unwrap();
    let sock = tmp.path().join("refuses");
    let refused = claude(&sock, true, REFUSED);
    deliver(job(&d, &sock, &id, "lost")).await.unwrap_err();
    assert_eq!(typed(&refused).len(), 1);
    assert!(waits(&short));

    let sock = tmp.path().join("takes");
    let seen = claude(&sock, true, TAKEN);
    deliver(job(&d, &sock, &id, "again")).await.unwrap();
    assert_eq!(typed(&seen), [format!("{CONTEXT}\n\nagain")]);
}

#[tokio::test]
async fn a_message_is_known_for_what_it_is_behind_the_context() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let (d, _events) = driver();
    let mut wrong = Vec::new();
    for (text, peer, spoken) in [("hi", false, false), (PEER, true, false), (SPOKEN, false, true)] {
        let (short, id) = session();
        keep(&short, &not_begun()).unwrap();
        let turn = uuid::Uuid::new_v4();
        let sock = tmp.path().join("unused");
        let job = d.reply_job(&sock, &id, text, None, BTreeMap::new(), Some(turn)).unwrap();
        let words = job.words();
        let is = (
            crate::adapters::is_peer_envelope(words),
            cctui_proto::injected::is_spoken_prompt(words),
        );
        if is != (peer, spoken) {
            wrong.push(format!("{text:?} is taken for {is:?}"));
        }
        // What the transcript gives back is the whole of it. A later turn must not get its place.
        d.note_turn(&id, "later", Some(uuid::Uuid::new_v4()));
        if d.turn_for(&id, &format!("{CONTEXT}\n\n{text}")) != Some(turn) {
            wrong.push(format!("{text:?} is not known by its turn"));
        }
        d.voice.start(&id, text, None);
        if d.voice.tailed(&id, &format!("{CONTEXT}\n\n{text}")) != spoken {
            wrong.push(format!("the way of {text:?} is not timed to its end"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_pick_of_an_option_carries_no_context() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let (d, _events) = driver();
    let (short, id) = session();
    keep(&short, &not_begun()).unwrap();
    let picks = Some(vec![vec![0]]);
    let sock = tmp.path().join("unused");
    let job = d.reply_job(&sock, &id, "Yes", picks, BTreeMap::new(), None).unwrap();
    assert_eq!(job.words(), "Yes");
    assert!(super::take(&short, "hi").is_some(), "the pick did not take it");
}

/// Claude Code has neither a job state nor a conversation of it: `--resume` would find nothing.
#[tokio::test]
async fn a_session_that_slept_before_its_first_message_is_started_anew_with_it() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let sock = tmp.path().join("s");
    let seen = claude(&sock, false, TAKEN);
    let (d, _events) = driver();
    let (short, id) = session();
    keep(&short, &not_begun()).unwrap();
    deliver(job(&d, &sock, &id, "good morning")).await.unwrap();

    let requests = seen.lock().unwrap().clone();
    let start = &requests.iter().find(|r| r["op"] == "dispatch").expect("a worker")["d"];
    let args: Vec<&str> =
        start["launch"]["args"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(args.windows(2).any(|w| w == ["--session-id", &id]), "{args:?}");
    assert!(args.windows(2).any(|w| w == ["--name", "a"]), "{args:?}");
    assert!(!args.contains(&"--resume"), "{args:?}");
    assert_eq!((start["cwd"].as_str(), start["seed"]["name"].as_str()), (Some("/tmp"), Some("a")));
    let settings =
        std::fs::read_to_string(tmp.path().join(format!("hook-settings-{short}.json"))).unwrap();
    let settings: Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(settings["model"], "claude-sonnet-5-6", "{settings}");
    assert_eq!(typed(&seen), [format!("{CONTEXT}\n\ngood morning")]);
}

#[tokio::test]
async fn a_start_without_a_text_has_no_turn_and_keeps_the_context() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(&tmp.path().join("cfg"));
    let (d, _events) = driver();
    let file = json!({ "uploads": [{ "name": "a.txt", "content_b64": "aGk=" }] });
    let mut wrong = Vec::new();
    for (case, prompt, bootstrap, turn) in [
        ("a text", Some("go"), Value::Null, true),
        ("nothing", None, Value::Null, false),
        ("blanks", Some("  \n"), Value::Null, false),
        ("only files", None, file, true),
    ] {
        let (short, id) = session();
        let spec = cctui_proto::adapter::SessionSpec {
            prompt: prompt.map(str::to_owned),
            working_dir: Some(tmp.path().to_string_lossy().into_owned()),
            bootstrap,
            ..launch_argv_spec()
        };
        let plan = d.plan_spawn(&tmp.path().join("unused"), &spec, Some(&id)).unwrap();
        let start = plan.build().await.unwrap();
        let has_turn = start.req["d"]["launch"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg.as_str().is_some_and(|arg| arg.contains("<cctui-session-context>")));
        if (has_turn, waits(&short)) != (turn, !turn) {
            wrong.push(format!("{case}: turn {has_turn}, context waits {}", waits(&short)));
        }
        if !turn {
            let kept = kept(&short).unwrap();
            assert!(kept.context.starts_with("<cctui-session-context>\nsession: task\n"));
            assert_eq!(kept.cwd, tmp.path().to_str().unwrap());
        }
        crate::configsweep::remove_session_files(&short);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn before_its_first_message_a_session_waits_and_later_sleeps() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let (mut d, mut events) = driver();
    let (short, id) = session();
    keep(&short, &not_begun()).unwrap();
    let mut worker = snap(&short, "running", None);
    worker.session_id = Some(id.clone());
    d.apply_snapshot(vec![worker]).await;
    d.boot_grace.expire();
    d.apply_snapshot(Vec::new()).await;

    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            AdapterEvent::Status { tempo, state, .. } => {
                told.push((tempo.unwrap_or_default(), state.unwrap_or_default()));
            }
            AdapterEvent::SessionEnded { .. } => told.push(("ended".into(), String::new())),
            _ => {}
        }
    }
    let told: Vec<_> = told.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(told, [("idle", "done"), ("hibernated", "stopped")]);
    assert!(waits(&short));
    let sock = tmp.path().join("unused");
    assert!(d.reply_job(&sock, &id, "hi", None, BTreeMap::new(), None).is_ok(), "it is here");
    let _ = socket::take_known_empty(&short, None);
}
