use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot::error::TryRecvError;

use super::super::ask_dialog::tests::{ANSWERED, BASH, MCP, READ};
use super::super::{Asked, ParkedHook};
use super::test_support::*;
use super::*;

const SHORT: &str = "abcd1234";
const LOCAL: &str = "abcd1234-uuid";
const OTHER: &str = "mcp__zz__other";

/// A driver beside a claude daemon that shows `screen` and records keys and looks.
struct Stage {
    d: Driver,
    rx: mpsc::Receiver<AdapterEvent>,
    sock: PathBuf,
    screen: Arc<Mutex<Vec<u8>>>,
    typed: Arc<Mutex<Vec<u8>>>,
    looks: Arc<Mutex<usize>>,
    needs: Option<&'static str>,
}

#[derive(Debug, PartialEq)]
enum Card {
    Asked(String, String, serde_json::Value),
    Closed(String),
}

impl Stage {
    fn new(screen: &[u8], transcript: &[&str]) -> Self {
        let (d, rx) = driver();
        let dir = d.cfg.jobs_root.parent().unwrap().join("daemon").join("00000000");
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let screen = Arc::new(Mutex::new(screen.to_vec()));
        let (typed, looks) = (Arc::<Mutex<Vec<u8>>>::default(), Arc::<Mutex<usize>>::default());
        let (shown, keys, seen) = (screen.clone(), typed.clone(), looks.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (shown, keys, seen) = (shown.clone(), keys.clone(), seen.clone());
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut read = tokio::io::BufReader::new(read);
                    let mut line = String::new();
                    let _ = read.read_line(&mut line).await;
                    let _ = write.write_all(b"{\"ok\":true,\"alive\":true,\"jobs\":[]}\n").await;
                    // The held attach reports the size of a real terminal; a look is 120 by 40.
                    if !line.contains("\"attach\"") {
                        return;
                    }
                    *seen.lock().unwrap() += 1;
                    let screen = shown.lock().unwrap().clone();
                    let _ = write.write_all(&screen).await;
                    let mut buf = [0_u8; 64];
                    while let Ok(n @ 1..) = read.read(&mut buf).await {
                        keys.lock().unwrap().extend_from_slice(&buf[..n]);
                    }
                });
            }
        });
        write_main_transcript(&d, SHORT, transcript);
        Self { d, rx, sock, screen, typed, looks, needs: None }
    }

    fn show(&self, screen: &[u8]) {
        *self.screen.lock().unwrap() = screen.to_vec();
    }

    fn write(&self, line: &str) {
        write_main_transcript(&self.d, SHORT, &[line]);
    }

    /// Polls long enough for a look and what follows from it.
    async fn poll(&mut self) -> Vec<Card> {
        let mut cards = Vec::new();
        for _ in 0..14 {
            let mut job = snap(SHORT, "working", None);
            if let Some(needs) = self.needs {
                job.tempo = Some("blocked".into());
                job.needs = Some(needs.into());
            }
            self.d.apply_snapshot(vec![job]).await;
            // The held attach of the real driver would count as looks.
            self.d.attach.cancel_all();
            cards.extend(self.cards());
            tokio::time::sleep(Duration::from_millis(15)).await;
            for _ in 0..100 {
                if !self.d.screen_asks.looks_running() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        cards
    }

    /// One poll, no time for a look.
    async fn poll_once(&mut self) -> Vec<Card> {
        self.d.apply_snapshot(vec![snap(SHORT, "working", None)]).await;
        self.d.attach.cancel_all();
        self.cards()
    }

    fn cards(&mut self) -> Vec<Card> {
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .filter_map(|event| match event {
                AdapterEvent::PermissionRequest { request_id, tool, input, .. } => {
                    Some(Card::Asked(request_id, tool, input))
                }
                AdapterEvent::PermissionResolved { request_id, .. } => {
                    Some(Card::Closed(request_id))
                }
                _ => None,
            })
            .collect()
    }

    async fn answer(&mut self, id: &str, allow: bool) -> anyhow::Result<()> {
        let sock = self.sock.clone();
        let done = self.d.answer_permission(&sock, LOCAL, id, allow).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        done
    }

    fn typed(&self) -> Vec<u8> {
        self.typed.lock().unwrap().clone()
    }

    fn park(&self, say: &str) -> tokio::sync::oneshot::Receiver<bool> {
        let (decision, rx) = tokio::sync::oneshot::channel();
        let asked = Asked::new(OTHER, &json!({ "say": say }));
        let key = (LOCAL.to_owned(), format!("hook-{say}"));
        self.d
            .pending_perm_hooks
            .lock()
            .unwrap()
            .insert(key, ParkedHook { decision, asked, dialog: true });
        rx
    }
}

fn call_of(tool: &str, id: &str, input: &serde_json::Value) -> String {
    json!({ "type": "assistant", "message": { "content": [
        { "type": "tool_use", "id": id, "name": tool, "input": input }
    ] } })
    .to_string()
}

fn call(id: &str, say: &str) -> String {
    call_of(OTHER, id, &json!({ "say": say }))
}

fn started(id: &str) -> String {
    let now = chrono::Utc::now().to_rfc3339();
    json!({ "type": "call-started", "toolUseId": id, "timestamp": now }).to_string()
}

fn asked(n: u8, say: &str) -> Card {
    Card::Asked(format!("{SHORT}#perm{n}"), OTHER.to_owned(), json!({ "say": say }))
}

fn closed(n: u8) -> Card {
    Card::Closed(format!("{SHORT}#perm{n}"))
}

/// The recorded dialog with another argument of the same length.
fn asks(say: &str) -> Vec<u8> {
    assert_eq!(say.len(), 3);
    String::from_utf8(MCP.to_vec()).unwrap().replace("\"two\"", &format!("\"{say}\"")).into_bytes()
}

#[tokio::test]
async fn a_dialog_nobody_reported_raises_one_card_that_approve_and_deny_answer() {
    for (allow, keys) in [(true, &b"1\r"[..]), (false, b"\x1b")] {
        let mut s = Stage::new(MCP, &[&call("a", "two")]);
        assert_eq!(s.poll().await, [asked(1, "two")], "once, with the call's own input");
        s.answer("abcd1234#perm1", allow).await.unwrap();
        assert_eq!(s.typed(), keys);
        assert_eq!(s.poll_once().await, [closed(1)], "at once, without another look");
        s.write(&started("a"));
        assert!(s.poll().await.is_empty());
    }
}

/// The server drops the prompt of a worker that is not blocked after a minute.
#[tokio::test]
async fn a_session_with_a_card_from_the_screen_is_blocked_until_the_answer() {
    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    let tempo = |s: &Stage| s.d.last_status[SHORT].tempo.clone().unwrap();
    s.poll_once().await;
    assert_eq!(tempo(&s), "active");
    s.poll().await;
    assert_eq!(tempo(&s), "blocked");
    s.answer("abcd1234#perm1", true).await.unwrap();
    s.poll_once().await;
    assert_eq!(tempo(&s), "active");
}

#[tokio::test]
async fn a_question_whose_keys_were_missed_is_raised_again() {
    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    s.poll().await;
    s.answer("abcd1234#perm1", true).await.unwrap();
    assert_eq!(s.poll_once().await, [closed(1)]);
    tokio::time::sleep(ANSWER_SETTLES).await;
    assert_eq!(s.poll().await, [asked(2, "two")]);
}

#[tokio::test]
async fn an_answer_in_the_terminal_closes_the_card_while_another_call_waits() {
    let mut s = Stage::new(MCP, &[&call("a", "two"), &call("b", "six")]);
    assert_eq!(s.poll().await, [asked(1, "two")]);
    s.write(&started("a"));
    assert_eq!(s.poll_once().await, [closed(1)], "at once, without another look");
}

#[tokio::test]
async fn the_dialog_of_a_tool_nobody_thought_of_is_shown_in_the_screens_words() {
    let read = call_of("Read", "r", &json!({ "file_path": "/etc/hostname" }));
    let mut s = Stage::new(READ, &[&read]);
    let words = json!({ "description": "Read(/etc/hostname)" });
    let card = Card::Asked(
        "abcd1234#perm1".into(),
        cctui_proto::adapter::TERMINAL_PERMISSION_TOOL.into(),
        json!({ "tool": "Read file", "input": words }),
    );
    assert_eq!(s.poll().await, [card]);
    s.show(ANSWERED);
    s.write(&started("r"));
    assert_eq!(s.poll().await, [closed(1)]);
}

#[tokio::test]
async fn an_mcp_dialog_of_a_call_not_known_yet_never_borrows_another_calls_input() {
    let mut s = Stage::new(&asks("six"), &[&call("a", "two")]);
    let cards = s.poll().await;
    let [Card::Asked(_, tool, input)] = &cards[..] else { panic!("{cards:?}") };
    assert_eq!(tool, cctui_proto::adapter::TERMINAL_PERMISSION_TOOL);
    assert!(input["input"]["description"].as_str().unwrap().contains("\"six\""), "{input}");
    assert!(s.answer("abcd1234#perm1", true).await.is_err());
    assert!(s.typed().is_empty());
}

#[tokio::test]
async fn a_quoted_dialog_and_a_running_call_raise_nothing() {
    let mut s = Stage::new(ANSWERED, &[&call("a", "two")]);
    assert!(s.poll().await.is_empty());
    assert!(*s.looks.lock().unwrap() > 0, "it did look");

    let mut s = Stage::new(MCP, &[&call("a", "two"), &started("a")]);
    assert!(s.poll().await.is_empty());
    assert_eq!(*s.looks.lock().unwrap(), 0, "a call that runs is no reason to look");
}

#[tokio::test]
async fn another_question_than_the_one_on_the_card_gets_no_key() {
    let mut s = Stage::new(MCP, &[&call("a", "two"), &call("b", "six")]);
    assert_eq!(s.poll().await, [asked(1, "two")]);
    s.show(&asks("six"));
    let refused = s.answer("abcd1234#perm1", true).await.unwrap_err();
    assert!(refused.to_string().contains("no key was sent"), "{refused}");
    assert!(s.typed().is_empty(), "{:?}", s.typed());
}

#[tokio::test]
async fn indistinguishable_pending_calls_get_no_terminal_input() {
    let mut s = Stage::new(MCP, &[&call("a", "two"), &call("b", "two")]);
    assert_eq!(
        s.poll().await,
        [Card::Asked(
            format!("{SHORT}#perm1"),
            cctui_proto::adapter::TERMINAL_PERMISSION_TOOL.into(),
            json!({ "tool": OTHER, "input": { "say": "two" } }),
        )]
    );
    assert!(s.answer("abcd1234#perm1", true).await.is_err());
    assert!(s.typed().is_empty());
}

/// The next call may ask for the very same: the screen alone cannot tell them apart.
#[tokio::test]
async fn an_answer_for_a_call_that_went_on_gets_no_key_though_the_screen_reads_the_same() {
    let mut s = Stage::new(MCP, &[&call("a", "two"), &call("b", "two")]);
    assert_eq!(
        s.poll().await,
        [Card::Asked(
            format!("{SHORT}#perm1"),
            cctui_proto::adapter::TERMINAL_PERMISSION_TOOL.into(),
            json!({ "tool": OTHER, "input": { "say": "two" } }),
        )]
    );
    s.write(&started("a"));
    assert!(s.answer("abcd1234#perm1", true).await.is_err());
    assert!(s.typed().is_empty(), "{:?}", s.typed());
    assert_eq!(s.poll().await, [closed(1), asked(2, "two")], "the second call has its own card");
}

#[tokio::test]
async fn an_answered_question_takes_no_second_answer() {
    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    s.poll().await;
    s.answer("abcd1234#perm1", true).await.unwrap();
    let again = s.answer("abcd1234#perm1", true).await.unwrap_err();
    assert!(again.to_string().contains("no key was sent"), "{again}");
    assert_eq!(s.typed(), b"1\r");
}

#[tokio::test]
async fn an_answer_in_the_terminal_and_the_end_of_the_session_close_the_card() {
    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    assert_eq!(s.poll().await, [asked(1, "two")]);
    s.write(&started("a"));
    assert_eq!(s.poll().await, [closed(1)]);

    // A Claude Code that does not write down when a call begins.
    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    assert_eq!(s.poll().await, [asked(1, "two")]);
    s.show(ANSWERED);
    assert_eq!(s.poll().await, [closed(1)]);

    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    assert_eq!(s.poll().await, [asked(1, "two")]);
    s.d.apply_snapshot(vec![]).await;
    assert_eq!(s.cards(), [closed(1)]);
    assert!(s.d.screen_asks.ask(SHORT, "screen 1: mcp__zz__other").is_none());
}

#[tokio::test]
async fn a_question_a_hook_holds_has_no_second_card_until_the_hook_gives_up() {
    let mut s = Stage::new(MCP, &[&call("a", "two"), &call("b", "six")]);
    let _hook = s.park("two");
    assert!(s.poll().await.is_empty());
    s.d.screen_asks.postpone();
    s.d.pending_perm_hooks.lock().unwrap().clear();
    assert_eq!(s.poll().await, [asked(1, "two")]);
}

#[tokio::test]
async fn an_answer_in_the_terminal_lets_the_hook_go_and_an_earlier_call_does_not() {
    let mut s = Stage::new(MCP, &[&call("a", "two"), &started("a")]);
    s.poll().await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mut hook = s.park("two");
    s.poll().await;
    assert_eq!(hook.try_recv(), Err(TryRecvError::Empty));
    s.write(&call("b", "two"));
    s.poll().await;
    assert_eq!(hook.try_recv(), Err(TryRecvError::Empty));
    s.write(&call("c", "two"));
    s.write(&started("b"));
    s.poll().await;
    assert_eq!(hook.try_recv(), Err(TryRecvError::Empty), "it may ask for the one that waits");
    s.write(&started("c"));
    s.poll().await;
    assert_eq!(hook.try_recv(), Err(TryRecvError::Closed));
}

#[tokio::test]
async fn a_command_whose_hook_is_gone_gets_a_card_of_its_own() {
    let ls = |id: &str| call_of("Bash", id, &json!({ "command": "touch /workspace/a/w310" }));
    let mut s = Stage::new(BASH, &[&ls("a")]);
    let (decision, mut held) = tokio::sync::oneshot::channel();
    let asked = Asked::new("Bash", &json!({ "command": "touch /workspace/a/w310" }));
    let hook = ParkedHook { decision, asked, dialog: false };
    s.d.pending_perm_hooks.lock().unwrap().insert((LOCAL.to_owned(), "h".to_owned()), hook);
    assert!(s.poll().await.is_empty(), "its hook has the card");
    assert_eq!(held.try_recv(), Err(TryRecvError::Empty));

    s.d.pending_perm_hooks.lock().unwrap().clear();
    let cards = s.poll().await;
    let [Card::Asked(id, tool, input)] = &cards[..] else { panic!("{cards:?}") };
    assert_eq!((tool.as_str(), &input["command"]), ("Bash", &json!("touch /workspace/a/w310")));

    s.show(READ);
    s.answer(id, true).await.unwrap_err();
    assert!(s.typed().is_empty(), "another question stands there by now");
}

#[tokio::test]
async fn questions_with_a_form_keep_their_own_way() {
    for tool in ["Agent", "AskUserQuestion", "ExitPlanMode"] {
        let mut s = Stage::new(READ, &[&call_of(tool, "x", &json!({ "command": "ls" }))]);
        assert!(s.poll().await.is_empty(), "{tool}");
        assert_eq!(*s.looks.lock().unwrap(), 0, "{tool}");
        s.write(&call("a", "two"));
        assert!(s.poll().await.is_empty(), "{tool}: its dialog, not the MCP tool's");
    }
    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    s.needs = Some("approve Bash: ls");
    let cards = s.poll().await;
    assert!(
        matches!(
            &cards[..],
            [Card::Asked(_, tool, _), Card::Closed(_), Card::Asked(_, matched, _)]
                if tool == cctui_proto::adapter::TERMINAL_PERMISSION_TOOL && matched == OTHER
        ),
        "{cards:?}"
    );
}

#[tokio::test]
async fn the_call_of_a_subagent_is_found_in_its_own_transcript() {
    let mut s = Stage::new(MCP, &[&text_line("started an agent")]);
    write_subagent(&s.d, SHORT, "a57371599efb724a1", &[&call("sub", "two")]);
    assert_eq!(s.poll().await, [asked(1, "two")]);
}

#[tokio::test]
async fn a_session_cctui_did_not_start_is_not_looked_at() {
    let mut s = Stage::new(MCP, &[&call("a", "two")]);
    for _ in 0..10 {
        let mut job = snap(SHORT, "working", None);
        job.source = Some("bg".into());
        s.d.apply_snapshot(vec![job]).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(s.cards().is_empty());
    assert_eq!(*s.looks.lock().unwrap(), 0);
}

/// Not a check: what one poll of 30 sessions pays for the net.
#[tokio::test]
#[ignore = "a measurement"]
async fn cost_of_thirty_sessions() {
    let (mut d, mut rx) = driver();
    let filler: Vec<String> = (0..4000).map(|n| text_line(&"word ".repeat(60 + n % 9))).collect();
    let filler: Vec<&str> = filler.iter().map(String::as_str).collect();
    let shorts: Vec<String> = (0..30).map(|n| format!("cost{n:04}")).collect();
    for s in &shorts {
        write_main_transcript(&d, s, &filler);
    }
    let jobs: Vec<LiveSnapshot> = shorts.iter().map(|s| snap(s, "working", None)).collect();
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    for _ in 0..3 {
        d.apply_snapshot(jobs.clone()).await;
    }
    d.attach.cancel_all();
    d.screen_asks = screen_ask::Watch::default();
    for round in ["first", "quiet", "quiet", "grown"] {
        if round == "grown" {
            for s in &shorts {
                write_main_transcript(&d, s, &filler[..20]);
            }
        }
        let at = Instant::now();
        for job in &jobs {
            let id = job.session_id().unwrap().to_owned();
            assert!(d.screen_question(job, &id).is_none());
        }
        println!("{round}: {:?} for 30 sessions", at.elapsed());
    }
}
