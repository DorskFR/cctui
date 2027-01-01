use cctui_proto::adapter::AdapterCommand;
use cctui_proto::features::Feature;
use cctui_proto::ws::{ScrubPattern, SecretScrubConfig};
use serde_json::{Value, json};

use super::*;

const ID: &str = "00000000-0000-0000-0000-000000000007";

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn frame(kind: &str, fields: &str, command: bool) -> DaemonFrameDown {
    let mut value: Value = serde_json::from_str(&fields.replace("ID", ID)).unwrap();
    if command {
        value["kind"] = kind.into();
        value = json!({ "type": "command", "adapter_id": "a", "command": value });
    } else {
        value["type"] = kind.into();
    }
    serde_json::from_value(value).unwrap()
}

/// What the server hears of a refused frame.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Error(&'static str),
    CommandResult,
    Nothing,
}

type Row = (&'static str, &'static str, &'static [Feature], Answer);

/// Every frame a server sends, the features that own it and the answer when all of them are off.
fn frames() -> [Row; 22] {
    use Answer::{Error, Nothing};
    use Feature::{ChildSessions, Context, Files, Previews, SelfUpdate, Uploads};
    [
        ("list_dirs", r#"{"request_id":"ID","path":"/"}"#, &[Files], Error("list_dirs_result")),
        ("git_info", r#"{"request_id":"ID","path":"/"}"#, &[Files], Error("git_info_result")),
        (
            "read_file",
            r#"{"request_id":"ID","path":"/a","max_bytes":1}"#,
            &[Files],
            Error("read_file_result"),
        ),
        (
            "stage_files",
            r#"{"request_id":"ID","adapter_id":"a","local_id":"s","uploads":[]}"#,
            &[Uploads, Context],
            Error("stage_files_result"),
        ),
        (
            "preview_request",
            r#"{"stream_id":"ID","port":1,"method":"GET","path":"/"}"#,
            &[Previews],
            Error("preview_error"),
        ),
        ("preview_opened", r#"{"request_id":"ID","ok":true}"#, &[Previews], Nothing),
        ("preview_closed", r#"{"session_id":"s","port":1}"#, &[Previews], Nothing),
        ("preview_chunk", r#"{"stream_id":"x"}"#, &[Previews], Nothing),
        ("preview_abort", r#"{"stream_id":"x"}"#, &[Previews], Nothing),
        ("child_owner", r#"{"child":"s"}"#, &[ChildSessions], Nothing),
        (
            "run_update_hook",
            r#"{"run_id":"ID","version":"1","release_url":"u"}"#,
            &[SelfUpdate],
            Nothing,
        ),
        ("harness_update_policy", r#"{"policy":{}}"#, &[SelfUpdate], Nothing),
        ("drain_restart", r#"{"harness":"codex"}"#, &[SelfUpdate], Nothing),
        ("features", r#"{"off":["files"]}"#, &[], Nothing),
        ("reconcile", r#"{"adapters":[]}"#, &[], Nothing),
        ("ack", r#"{"seq":1}"#, &[], Nothing),
        ("chunk_ack", r#"{"transfer_id":"t"}"#, &[], Nothing),
        ("resume_marks", r#"{"session_marks":[["s",4]]}"#, &[], Nothing),
        ("transcript_ack", r#"{"adapter_id":"a","session_marks":[]}"#, &[], Nothing),
        ("archived_jobs", r#"{"session_ids":["s"]}"#, &[], Nothing),
        ("refresh_codex_models", "{}", &[], Nothing),
        ("transcript_audit", r#"{"request_id":"ID","dry_run":true}"#, &[], Nothing),
    ]
}

/// The same for the commands to an adapter.
fn commands() -> [Row; 22] {
    use Answer::{CommandResult, Nothing};
    use Feature::{ChildSessions, MachineSpawn, Terminal};
    const SPEC: &str = r#"{"command_id":"ID","spec":{"adapter_id":"a","working_dir":"/w"}}"#;
    const CHILD: &str = r#"{"command_id":"ID","spec":{"adapter_id":"a","parent_local_id":"p"}}"#;
    [
        ("spawn", SPEC, &[MachineSpawn], CommandResult),
        ("spawn", CHILD, &[ChildSessions], CommandResult),
        ("spawn", r#"{"spec":{"adapter_id":"a"}}"#, &[MachineSpawn], Nothing),
        (
            "fork",
            r#"{"command_id":"ID","parent_local_id":"s","spec":{"adapter_id":"a"}}"#,
            &[MachineSpawn],
            CommandResult,
        ),
        ("resume", r#"{"local_id":"s"}"#, &[MachineSpawn], Nothing),
        ("watch_pty", r#"{"local_id":"s","watch":true}"#, &[Terminal], Nothing),
        ("send_message", r#"{"local_id":"s","text":"t"}"#, &[], Nothing),
        ("kill", r#"{"local_id":"s"}"#, &[], Nothing),
        ("reply", r#"{"local_id":"s","text":"t","command_id":"ID"}"#, &[], Nothing),
        ("reply", r#"{"local_id":"s","text":"t"}"#, &[], Nothing),
        ("interrupt", r#"{"local_id":"s","command_id":"ID"}"#, &[], Nothing),
        ("permission_response", r#"{"local_id":"s","request_id":"r","allow":true}"#, &[], Nothing),
        ("rename", r#"{"local_id":"s","name":"n"}"#, &[], Nothing),
        ("remove", r#"{"local_id":"s","command_id":"ID"}"#, &[], Nothing),
        ("set_model", r#"{"local_id":"s","model":"m","command_id":"ID"}"#, &[], Nothing),
        ("diagnose", r#"{"local_id":"s","request_id":"ID"}"#, &[], Nothing),
        ("watch_text", r#"{"local_id":"s","watch":true}"#, &[], Nothing),
        ("guard_transition", r#"{"local_id":"s","step":"1"}"#, &[], Nothing),
        ("guard_transition", r#"{"local_id":"s","step":"1","command_id":"ID"}"#, &[], Nothing),
        (
            "purge",
            r#"{"local_id":"s","command_id":"ID","working_dir":"/w","quiet_secs":1,"seen_bytes":1,"expires_at":"2026-01-01T00:00:00Z"}"#,
            &[],
            Nothing,
        ),
        ("resume_marks", r#"{"marks":[]}"#, &[], Nothing),
        ("ack_marks", r#"{"marks":[]}"#, &[], Nothing),
    ]
}

/// A frame is refused exactly when features own it and all of them are off. The refusal names the
/// first owner and goes back the way the server waits for: the frame's own reply with its id, a
/// failed command result for a command with an id, else nothing. Bound: every frame and command
/// there is, under every on and off of the eight features that own one, the others on.
#[test]
fn a_frame_is_refused_when_all_its_owners_are_off() {
    use Feature::{
        ChildSessions, Context, Files, MachineSpawn, Previews, SelfUpdate, Terminal, Uploads,
    };
    let owning =
        [MachineSpawn, ChildSessions, Files, Uploads, Context, Terminal, Previews, SelfUpdate];
    let mut cases = 0;
    let rows = frames().into_iter().map(|r| (r, false));
    for ((kind, fields, owners, answer), is_command) in
        rows.chain(commands().into_iter().map(|r| (r, true)))
    {
        let frame = frame(kind, fields, is_command);
        assert_eq!(frame.features(), owners, "{kind}");
        for bits in 0..256_u32 {
            cases += 1;
            let off =
                |f: &Feature| owning.iter().zip(0..).any(|(o, i)| o == f && bits >> i & 1 == 1);
            let features =
                owning.iter().filter(|f| off(f)).fold(FeatureSet::all(), |set, f| set.without(*f));
            let refused = !owners.is_empty() && owners.iter().all(off);
            assert_eq!(served(&frame, features), !refused);
            let Some(refusal) = refusal(&frame, features) else {
                assert!(!refused, "{kind} is served under {features}");
                continue;
            };
            assert!(refused, "{kind} is refused under {features}");
            let says = format!("{} is switched off on this server", owners[0]);
            match refusal {
                Refusal::Drop => assert!(answer == Answer::Nothing, "{kind} is dropped"),
                Refusal::Command { adapter_id, command_id, error } => {
                    assert!(answer == Answer::CommandResult, "{kind}");
                    assert_eq!(
                        (adapter_id, command_id.to_string(), error),
                        ("a".into(), ID.into(), says)
                    );
                }
                Refusal::Reply(up) => {
                    let up = serde_json::to_value(*up).unwrap();
                    assert!(
                        matches!(answer, Answer::Error(name) if up["type"] == name),
                        "{kind}: {up}"
                    );
                    let id = if kind == "preview_request" { "stream_id" } else { "request_id" };
                    assert_eq!((&up[id], &up["error"]), (&json!(ID), &json!(says)));
                    assert_ne!(up["ok"], true);
                    assert_eq!(up["error_kind"] == "denied", kind == "read_file", "{up}");
                }
            }
        }
    }
    searched(cases);
}

/// What reaches the hold. The owned and the plain frame stand for all of their class.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    Announcement,
    Reconcile,
    Plain,
    Owned,
    /// The grace ran out, or the connection ended.
    Release,
}

/// A frame that carries its place in the history.
fn numbered(event: Event, at: usize) -> DaemonFrameDown {
    match event {
        Event::Announcement => DaemonFrameDown::Features { off: vec![at.to_string()] },
        Event::Reconcile => {
            let pattern = ScrubPattern { name: at.to_string(), regex: String::new() };
            DaemonFrameDown::Reconcile {
                adapters: vec![],
                secret_scrub: SecretScrubConfig {
                    patterns: vec![pattern],
                    ..SecretScrubConfig::default()
                },
            }
        }
        Event::Plain | Event::Release => DaemonFrameDown::Ack { seq: at as u64 },
        Event::Owned => {
            let command = AdapterCommand::WatchPty { local_id: at.to_string(), watch: true };
            DaemonFrameDown::Command {
                adapter_id: "a".into(),
                command: Box::new(command),
                trace: None,
            }
        }
    }
}

fn place(frame: &DaemonFrameDown) -> usize {
    match frame {
        DaemonFrameDown::Features { off } => off[0].parse().unwrap(),
        DaemonFrameDown::Reconcile { secret_scrub, .. } => {
            secret_scrub.patterns[0].name.parse().unwrap()
        }
        DaemonFrameDown::Ack { seq } => usize::try_from(*seq).unwrap(),
        DaemonFrameDown::Command { command, .. } => command.local_id().unwrap().parse().unwrap(),
        other => panic!("{other:?}"),
    }
}

/// The rule over a whole history: which places are handled at the last one, and whether anything
/// still waits. Waiting ends at the first announcement, release, or arrival once the grace is
/// over. Until then a frame waits if an owned one came before it or is it, a reconcile never.
fn judge(history: &[(Event, Duration)]) -> (Vec<usize>, bool) {
    let last = history.len() - 1;
    let ends = |(event, at): &(Event, Duration)| {
        matches!(event, Event::Announcement | Event::Release) || *at >= Duration::from_secs(3)
    };
    let end = history.iter().position(ends);
    let first_owned = history.iter().position(|(e, _)| *e == Event::Owned);
    let waits = |i: usize| {
        end.is_none_or(|end| i < end)
            && first_owned.is_some_and(|first| first <= i)
            && history[i].0 != Event::Reconcile
    };
    let mut handled: Vec<usize> = match (end == Some(last), history[last].0) {
        (true, Event::Announcement) => {
            std::iter::once(last).chain((0..last).filter(|i| waits(*i))).collect()
        }
        (true, Event::Release) => (0..last).filter(|i| waits(*i)).collect(),
        (true, _) => (0..last).filter(|i| waits(*i)).chain([last]).collect(),
        (false, _) => vec![last],
    };
    handled.retain(|i| *i != last || !waits(last) && history[last].0 != Event::Release);
    (handled, end.is_none() && (0..=last).any(waits))
}

/// Frames are handled in the order they came, once each; only the announcement overtakes the
/// frames that wait for it, and a reconcile never waits. Bound: every history of up to five
/// events out of an announcement, a reconcile, a plain and an owned frame and a release, each at
/// the same moment as the one before or one step later: at the start, a nanosecond before the end
/// of the grace, at its end, a nanosecond after.
#[test]
fn frames_wait_for_the_announcement_and_keep_their_order() {
    let nano = Duration::from_nanos(1);
    let clock = [
        Duration::ZERO,
        Duration::from_nanos(2_999_999_999),
        ANNOUNCE_GRACE,
        ANNOUNCE_GRACE + nano,
    ];
    let kinds = [Event::Announcement, Event::Reconcile, Event::Plain, Event::Owned, Event::Release];
    let start = Instant::now();
    let mut cases = 0;
    for code in 0..10_usize.pow(5) {
        let digits = [10_000, 1_000, 100, 10, 1].map(|unit| code / unit % 10);
        let mut step = 0;
        let mut history = Vec::with_capacity(5);
        let mut hold = Hold::new(start);
        for (at, digit) in digits.into_iter().enumerate() {
            step = (step + digit / 5).min(3);
            let event = kinds[digit % 5];
            history.push((event, clock[step]));
            let got = match event {
                Event::Release => hold.release(),
                _ => hold.admit(numbered(event, at), start + clock[step]),
            };
            // A history is judged once, where the digits after it are all 0.
            if digits[at + 1..].iter().any(|d| *d != 0) {
                continue;
            }
            cases += 1;
            let (want, waiting) = judge(&history);
            assert_eq!(got.iter().map(place).collect::<Vec<_>>(), want, "{history:?}");
            assert_eq!(hold.deadline(), waiting.then(|| start + ANNOUNCE_GRACE), "{history:?}");
        }
    }
    searched(cases);
}

/// The hold takes 1024 frames; the next one, of any kind, ends the wait and everything is handled
/// in order. Bound: plain or owned frames behind an owned one, every kind of last frame, one
/// frame below the limit and at it.
#[test]
fn a_full_hold_stops_waiting() {
    let start = Instant::now();
    let kinds = [Event::Reconcile, Event::Plain, Event::Owned, Event::Announcement];
    for held in [1023, 1024] {
        for (filler, next) in
            [Event::Plain, Event::Owned].iter().flat_map(|f| kinds.map(|n| (*f, n)))
        {
            let mut hold = Hold::new(start);
            assert!(hold.admit(numbered(Event::Owned, 0), start).is_empty());
            for at in 1..held {
                assert!(hold.admit(numbered(filler, at), start).is_empty());
            }
            let got: Vec<_> = hold.admit(numbered(next, held), start).iter().map(place).collect();
            let want: Vec<usize> = match next {
                Event::Announcement => std::iter::once(held).chain(0..held).collect(),
                _ if held == 1024 => (0..=held).collect(),
                Event::Reconcile => vec![held],
                _ => vec![],
            };
            assert_eq!(got, want, "{held} {filler:?} {next:?}");
            assert_eq!(hold.deadline().is_some(), held == 1023 && next != Event::Announcement);
        }
    }
    searched(2 * 2 * kinds.len());
}
