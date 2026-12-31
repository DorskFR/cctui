use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use cctui_proto::adapter::{AdapterCommand, AdapterEvent, AdapterId, RemoveInitiator, SessionSpec};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::adapter_runtime::{Adapter, AdapterCtx};

const GHOST: &str = "ghost";
const SPAWN: Uuid = Uuid::from_u128(1);
const FORK: Uuid = Uuid::from_u128(2);
const REPLY: Uuid = Uuid::from_u128(3);
const INTERRUPT: Uuid = Uuid::from_u128(4);
const REMOVE: Uuid = Uuid::from_u128(5);
const SET_MODEL: Uuid = Uuid::from_u128(6);
const DIAGNOSE: Uuid = Uuid::from_u128(7);
const PURGE: Uuid = Uuid::from_u128(0x99);
const RESUME: Uuid = Uuid::from_u128(8);

const FORK_TO_CHANGE_MODEL: &str =
    "in-place model/effort switch is not supported for claude sessions — fork to change model";
const CODEX_LOST: &str = "codex session lost: no live app-server and no resumable thread record";

fn spec_without_dir(adapter: &str) -> SessionSpec {
    SessionSpec {
        adapter_id: AdapterId::new(adapter),
        working_dir: None,
        prompt: None,
        name: None,
        permission_mode: None,
        effort: None,
        model: None,
        service_tier: None,
        env: BTreeMap::new(),
        bootstrap: serde_json::Value::Null,
        parent_local_id: None,
        hook_policy: None,
    }
}

fn every_command(adapter: &str) -> Vec<AdapterCommand> {
    vec![
        AdapterCommand::ResumeMarks { marks: vec![] },
        AdapterCommand::AckMarks { marks: vec![] },
        AdapterCommand::SendMessage { local_id: GHOST.into(), text: "hi".into(), message_id: None },
        AdapterCommand::Kill { local_id: GHOST.into(), signal: None },
        AdapterCommand::Spawn {
            spec: spec_without_dir(adapter),
            command_id: Some(SPAWN),
            session_id: None,
        },
        AdapterCommand::Fork {
            parent_local_id: GHOST.into(),
            spec: spec_without_dir(adapter),
            command_id: Some(FORK),
            session_id: None,
            extract: None,
        },
        AdapterCommand::Reply {
            local_id: GHOST.into(),
            recover_auth: false,
            text: "hi".into(),
            ask_picks: None,
            env: BTreeMap::new(),
            command_id: Some(REPLY),
            turn_id: None,
            prompt_id: None,
        },
        AdapterCommand::Interrupt { local_id: GHOST.into(), command_id: Some(INTERRUPT) },
        AdapterCommand::Resume {
            local_id: GHOST.into(),
            working_dir: None,
            env: BTreeMap::new(),
            command_id: Some(RESUME),
        },
        AdapterCommand::PermissionResponse {
            local_id: GHOST.into(),
            request_id: "r1".into(),
            allow: true,
            option_id: None,
        },
        AdapterCommand::Rename { local_id: GHOST.into(), name: "renamed".into() },
        AdapterCommand::Remove {
            local_id: GHOST.into(),
            command_id: Some(REMOVE),
            initiator: RemoveInitiator::User,
        },
        AdapterCommand::SetModel {
            local_id: GHOST.into(),
            model: Some("m".into()),
            effort: None,
            command_id: Some(SET_MODEL),
        },
        AdapterCommand::Diagnose { local_id: GHOST.into(), request_id: DIAGNOSE },
        AdapterCommand::Purge {
            local_id: GHOST.into(),
            command_id: PURGE,
            working_dir: "/w".into(),
            quiet_secs: 0,
            seen_bytes: 0,
            expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
        },
        AdapterCommand::WatchPty { local_id: GHOST.into(), watch: true },
        AdapterCommand::WatchText { local_id: GHOST.into(), watch: true },
    ]
}

fn tag(id: Uuid) -> &'static str {
    match id {
        SPAWN => "spawn",
        FORK => "fork",
        REPLY => "reply",
        INTERRUPT => "interrupt",
        REMOVE => "remove",
        RESUME => "resume",
        SET_MODEL => "set_model",
        DIAGNOSE => "diagnose",
        _ => "?",
    }
}

/// `opaque` results drop their error text: it comes from the OS.
fn line(evt: &AdapterEvent, opaque: &[Uuid]) -> Option<String> {
    match evt {
        AdapterEvent::CommandResult { command_id, ok, error } => {
            let error = if opaque.contains(command_id) {
                error.as_ref().map(|_| "<os>".to_owned())
            } else {
                error.clone()
            };
            Some(format!("result {} ok={ok} error={error:?}", tag(*command_id)))
        }
        AdapterEvent::Purged { local_id, command_id: PURGE, outcome } if local_id == GHOST => {
            Some(format!("purged {outcome:?}"))
        }
        AdapterEvent::Diagnose { local_id, request_id, .. } if local_id == GHOST => {
            Some(format!("diagnose {}", tag(*request_id)))
        }
        AdapterEvent::SessionEnded { local_id, reason } if local_id == GHOST => {
            Some(format!("ended {reason:?}"))
        }
        AdapterEvent::Status { local_id, state, detail, .. } if local_id == GHOST => {
            Some(format!("status {state:?} {detail:?}"))
        }
        AdapterEvent::SessionStarted { local_id, .. } if local_id == GHOST => {
            Some("started".to_owned())
        }
        _ => None,
    }
}

async fn collect(
    rx: &mut mpsc::Receiver<AdapterEvent>,
    expected: usize,
    opaque: &[Uuid],
) -> Vec<String> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while out.len() < expected {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(evt)) => out.extend(line(&evt, opaque)),
            _ => break,
        }
    }
    while let Ok(Some(evt)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
        out.extend(line(&evt, opaque));
    }
    out.sort();
    out
}

fn sorted(lines: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = lines.iter().map(|s| (*s).to_owned()).collect();
    v.sort();
    v
}

struct Harness {
    events: mpsc::Receiver<AdapterEvent>,
    commands: mpsc::Sender<AdapterCommand>,
    shutdown: CancellationToken,
    _connected: broadcast::Sender<()>,
}

fn ctx(config: serde_json::Value) -> (AdapterCtx, Harness) {
    let (events_tx, events) = mpsc::channel(256);
    let (commands, commands_rx) = mpsc::channel(64);
    let (connected_tx, connected) = broadcast::channel(4);
    let shutdown = CancellationToken::new();
    let ctx = AdapterCtx {
        events: events_tx,
        commands: commands_rx,
        pty_watch: None,
        interrupts: None,
        shutdown: shutdown.clone(),
        config,
        server: None,
        machine_key: None,
        connected,
    };
    (ctx, Harness { events, commands, shutdown, _connected: connected_tx })
}

async fn drive(
    adapter: &str,
    harness: &mut Harness,
    expected: usize,
    opaque: &[Uuid],
) -> Vec<String> {
    for cmd in every_command(adapter) {
        harness.commands.send(cmd).await.expect("adapter accepts commands");
    }
    let lines = collect(&mut harness.events, expected, opaque).await;
    harness.shutdown.cancel();
    lines
}

fn fake_control_socket(base: &Path) {
    let dir = base.join("0000aaaa");
    std::fs::create_dir_all(&dir).unwrap();
    let listener = tokio::net::UnixListener::bind(dir.join("control.sock")).unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(_)) = lines.next_line().await {
                    if write.write_all(b"{\"ok\":true,\"jobs\":[]}\n").await.is_err() {
                        return;
                    }
                }
            });
        }
    });
}

fn claude_config(mode: &str, tmp: &Path) -> serde_json::Value {
    serde_json::json!({
        "mode": mode,
        "jobs_root": tmp.join("jobs"),
        "projects_root": tmp.join("projects"),
        "discovery_base": tmp.join("daemon"),
        "offsets_path": tmp.join("offsets.json"),
        "backfill_cursor_path": tmp.join("backfill.json"),
        "skip_backfill": true,
        "claude_bin": tmp.join("no-such-claude"),
        "socket_path": tmp.join("hook.sock"),
        "purge_ledger": tmp.join("purged"),
        "supervise_daemon": false,
    })
}

#[test]
fn claude_conformance_config_never_supervises_the_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    for mode in ["bg", "oneshot", "sdk"] {
        assert_eq!(
            claude_config(mode, tmp.path()).get("supervise_daemon"),
            Some(&serde_json::Value::Bool(false)),
            "{mode}: conformance must not reach the user service manager"
        );
    }
}

async fn run_claude(mode: &str, expected: usize) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    fake_control_socket(&tmp.path().join("daemon"));
    let (ctx, mut harness) = ctx(claude_config(mode, tmp.path()));
    let task = tokio::spawn(async move { super::claude_code::ClaudeCodeAdapter.start(ctx).await });
    let lines = drive("claude-code", &mut harness, expected, &[]).await;
    task.abort();
    lines
}

#[tokio::test]
async fn claude_bg_answers_every_command() {
    let expected = sorted(&[
        "diagnose diagnose",
        "result fork ok=false error=Some(\"fork: working_dir required\")",
        "result interrupt ok=false error=Some(\"unknown session ghost\")",
        "result remove ok=false error=Some(\"cannot resolve short for ghost\")",
        "purged Kept { why: BadId }",
        "result reply ok=false error=Some(\"cannot resolve short for ghost\")",
        "result resume ok=false error=Some(\"cannot resolve short for ghost\")",
        &format!("result set_model ok=false error=Some({FORK_TO_CHANGE_MODEL:?})"),
        "result spawn ok=false error=Some(\"spawn: working_dir required\")",
    ]);
    assert_eq!(run_claude("bg", expected.len()).await, expected);
}

#[tokio::test]
async fn claude_oneshot_answers_every_command() {
    let expected = sorted(&[
        "ended Killed",
        "result fork ok=false error=Some(\"spawn: working_dir required\")",
        "result interrupt ok=true error=None",
        "result remove ok=true error=None",
        "purged Kept { why: BadId }",
        "result reply ok=false error=Some(\"reply: unknown session ghost\")",
        "result resume ok=false error=Some(\"resume: no working_dir for ghost\")",
        &format!("result set_model ok=false error=Some({FORK_TO_CHANGE_MODEL:?})"),
        "result spawn ok=false error=Some(\"spawn: working_dir required\")",
    ]);
    assert_eq!(run_claude("oneshot", expected.len()).await, expected);
}

#[tokio::test]
async fn claude_sdk_answers_every_command() {
    let expected = sorted(&[
        "ended Killed",
        "result fork ok=false error=Some(\"spawn: working_dir required\")",
        "result interrupt ok=true error=None",
        "result remove ok=true error=None",
        "purged Kept { why: BadId }",
        "result reply ok=false error=Some(\"cannot (re)launch ghost: no known working_dir/posture\")",
        "result resume ok=false error=Some(\"cannot (re)launch ghost: no known working_dir/posture\")",
        "result set_model ok=true error=None",
        "result spawn ok=false error=Some(\"spawn: working_dir required\")",
    ]);
    assert_eq!(run_claude("sdk", expected.len()).await, expected);
}

#[tokio::test]
async fn opencode_answers_every_command() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, mut harness) = ctx(serde_json::json!({
        "bin": tmp.path().join("no-such-opencode"),
        "state_root": tmp.path(),
    }));
    let task = tokio::spawn(async move { super::opencode::OpenCodeAdapter.start(ctx).await });
    let expected = sorted(&[
        "diagnose diagnose",
        "ended Killed",
        "ended Killed",
        "result fork ok=false error=Some(\"opencode fork requires the parent session to be live on this daemon\")",
        "result interrupt ok=false error=Some(\"no live opencode session\")",
        "result reply ok=false error=Some(\"no live opencode session\")",
        "result resume ok=false error=Some(\"resume is not supported by this adapter\")",
        "result remove ok=true error=None",
        "purged Kept { why: NotSupported }",
        "result set_model ok=false error=Some(\"set_model is not supported by this adapter\")",
        "result spawn ok=false error=Some(\"working_dir required\")",
    ]);
    let lines = drive("opencode", &mut harness, expected.len(), &[]).await;
    task.abort();
    assert_eq!(lines, expected);
}

#[tokio::test]
async fn codex_answers_every_command() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, mut harness) = ctx(serde_json::Value::Null);
    let bin = tmp.path().join("no-such-codex").to_string_lossy().into_owned();
    let AdapterCtx { events, commands, shutdown, .. } = ctx;
    let task = tokio::spawn(async move {
        super::codex::run_command_pump_for_test(&bin, events, commands, shutdown).await;
    });
    let lost = format!("status Some(\"failed\") Some({CODEX_LOST:?})");
    let expected = sorted(&[
        "diagnose diagnose",
        "ended Killed",
        "ended Killed",
        "result fork ok=false error=Some(\"<os>\")",
        "result interrupt ok=false error=Some(\"no live codex session to interrupt\")",
        "result reply ok=false error=Some(\"no codex session for command\")",
        "result resume ok=false error=Some(\"<os>\")",
        "result remove ok=true error=None",
        "purged Kept { why: NotSupported }",
        "result set_model ok=false error=Some(\"no codex session for command\")",
        "result spawn ok=false error=Some(\"working_dir required\")",
        &lost,
        &lost,
        &lost,
        &lost,
        &lost,
    ]);
    let lines = drive("codex", &mut harness, expected.len(), &[FORK, RESUME]).await;
    task.abort();
    assert_eq!(lines, expected);
}

/// The adapter answers every command with a bogus binary and no live
/// session: a correlated command gets a failed result, a kill of an unknown
/// session still reports it ended, and nothing hangs.
#[tokio::test]
async fn acp_answers_every_command() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, mut harness) = ctx(serde_json::json!({ "bin": tmp.path().join("no-such-gemini") }));
    let adapter = super::acp::AcpAdapter::new(&super::acp::rows::GEMINI);
    let task = tokio::spawn(async move { adapter.start(ctx).await });
    let expected = sorted(&[
        "diagnose diagnose",
        "ended Killed",
        "ended Killed",
        "result fork ok=false error=Some(\"fork is not supported by this adapter\")",
        "result interrupt ok=false error=Some(\"no live gemini session\")",
        "result reply ok=false error=Some(\"no live gemini session\")",
        "result resume ok=false error=Some(\"no recorded gemini session ghost\")",
        "result remove ok=true error=None",
        "purged Kept { why: NotSupported }",
        "result set_model ok=false error=Some(\"no live gemini session\")",
        "result spawn ok=false error=Some(\"working_dir required\")",
    ]);
    let lines = drive("gemini", &mut harness, expected.len(), &[]).await;
    task.abort();
    assert_eq!(lines, expected);
}

/// A posture the agent row cannot express is refused before any process is
/// spawned, with the mode named in the error.
#[tokio::test]
async fn acp_refuses_an_inexpressible_permission_mode_at_spawn() {
    let tmp = tempfile::tempdir().unwrap();
    let (ctx, mut harness) = ctx(serde_json::json!({ "bin": tmp.path().join("no-such-gemini") }));
    let adapter = super::acp::AcpAdapter::new(&super::acp::rows::GEMINI);
    let task = tokio::spawn(async move { adapter.start(ctx).await });
    let mut spec = spec_without_dir("gemini");
    spec.working_dir = Some(tmp.path().display().to_string());
    spec.permission_mode = Some(cctui_proto::adapter::PermissionMode::Whip);
    harness
        .commands
        .send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None })
        .await
        .unwrap();
    let lines = collect(&mut harness.events, 1, &[]).await;
    harness.shutdown.cancel();
    task.abort();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("result spawn ok=false"), "{}", lines[0]);
    assert!(
        lines[0].contains("permission mode `whip` cannot be expressed by gemini"),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains("refusing to spawn"), "{}", lines[0]);
}

const GONE_ID: &str = "0b7e1c5e-1111-4222-8333-444455556666";

/// Puts a day-old session on the machine, sends its deletion and gives back the
/// answer. `claude rm` runs `script`.
async fn purge_on(mode: &str, tmp: &Path, script: &str) -> cctui_proto::adapter::PurgeOutcome {
    purges_on(mode, tmp, script, &[GONE_ID]).await[0]
}

/// [`purge_on`] for several sessions, their deletions sent in one go.
async fn purges_on(
    mode: &str,
    tmp: &Path,
    script: &str,
    ids: &[&str],
) -> Vec<cctui_proto::adapter::PurgeOutcome> {
    let bin = tmp.join("claude");
    let project = tmp.join("projects/-w");
    for id in ids {
        std::fs::create_dir_all(project.join(id)).unwrap();
        let transcript = project.join(format!("{id}.jsonl"));
        std::fs::write(&transcript, "{\"type\":\"user\"}\n").unwrap();
    }
    // By a child process: a write handle copied into another test's fork would
    // make the run fail with ETXTBSY.
    let written = std::process::Command::new("/bin/sh")
        .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod +x \"$2\"", "sh", script])
        .arg(&bin)
        .status()
        .unwrap();
    assert!(written.success());
    let mut config = claude_config(mode, tmp);
    config["claude_bin"] = serde_json::json!(bin);
    fake_control_socket(&tmp.join("daemon"));
    let (ctx, mut harness) = ctx(config);
    let task = tokio::spawn(async move { super::claude_code::ClaudeCodeAdapter.start(ctx).await });
    for id in ids {
        let order = AdapterCommand::Purge {
            local_id: (*id).into(),
            command_id: PURGE,
            working_dir: "/w".into(),
            quiet_secs: 0,
            seen_bytes: 16,
            expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
        };
        harness.commands.send(order).await.unwrap();
    }
    let answer = tokio::time::timeout(Duration::from_secs(30), async {
        let mut answers = std::collections::HashMap::new();
        while answers.len() < ids.len() {
            let event = harness.events.recv().await.expect("the adapter runs");
            if let AdapterEvent::Purged { local_id, command_id, outcome } = event {
                assert_eq!(command_id, PURGE);
                answers.insert(local_id, outcome);
            }
        }
        ids.iter().map(|id| answers[*id]).collect()
    })
    .await
    .expect("an answer");
    harness.shutdown.cancel();
    task.abort();
    answer
}

#[tokio::test]
async fn a_purge_removes_the_job_and_then_the_files() {
    let tmp = tempfile::tempdir().unwrap();
    let files = tmp.path().join("projects/-w");
    // The files have to be there still while the job is removed.
    let script = format!(
        "#!/bin/sh\necho \"$1 $2 $(ls {} | wc -l)\" >> {}\n",
        files.display(),
        tmp.path().join("asked").display()
    );
    let outcome = purge_on("bg", tmp.path(), &script).await;
    assert_eq!(outcome, cctui_proto::adapter::PurgeOutcome::Done { files: 1, bytes: 16 });
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 0);
    let asked = std::fs::read_to_string(tmp.path().join("asked")).unwrap();
    assert_eq!(asked.split_whitespace().collect::<Vec<_>>(), ["rm", "0b7e1c5e", "2"]);
}

#[tokio::test]
async fn a_job_that_cannot_be_removed_keeps_every_file() {
    let tmp = tempfile::tempdir().unwrap();
    let outcome = purge_on("bg", tmp.path(), "#!/bin/sh\necho no >&2\nexit 1\n").await;
    let why = cctui_proto::adapter::PurgeKept::Failed;
    assert_eq!(outcome, cctui_proto::adapter::PurgeOutcome::Kept { why });
    assert_eq!(std::fs::read_dir(tmp.path().join("projects/-w")).unwrap().count(), 2);
}

/// The first deletion's `claude rm` takes its time, and somebody writes to the
/// second session, whose deletion waits behind it.
#[tokio::test]
async fn a_word_said_while_the_deletion_waits_keeps_every_file() {
    const WAITS: &str = "1c8f2d6f-1111-4222-8333-444455556666";
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("projects/-w");
    let (waits, asked) = (project.join(format!("{WAITS}.jsonl")), tmp.path().join("asked"));
    let script = format!(
        "#!/bin/sh\nsleep 1\necho \"$2\" >> {}\nprintf '%s\\n' '{{\"type\":\"user\"}}' >> {}\n",
        asked.display(),
        waits.display()
    );
    let outcomes = purges_on("bg", tmp.path(), &script, &[GONE_ID, WAITS]).await;
    let why = cctui_proto::adapter::PurgeKept::Unread;
    assert_eq!(outcomes[1], cctui_proto::adapter::PurgeOutcome::Kept { why });
    assert_eq!(std::fs::read_to_string(waits).unwrap().lines().count(), 2);
    assert!(project.join(WAITS).is_dir());
    assert_eq!(
        std::fs::read_to_string(asked).unwrap().trim(),
        "0b7e1c5e",
        "its job is not touched"
    );
}

/// The worker still wrote a turn down on its way out.
#[tokio::test]
async fn a_word_written_while_the_worker_ends_keeps_every_file() {
    let tmp = tempfile::tempdir().unwrap();
    let transcript = tmp.path().join(format!("projects/-w/{GONE_ID}.jsonl"));
    let script =
        format!("#!/bin/sh\nprintf '%s\\n' '{{\"type\":\"user\"}}' >> {}\n", transcript.display());
    let why = cctui_proto::adapter::PurgeKept::Unread;
    let kept = cctui_proto::adapter::PurgeOutcome::Kept { why };
    assert_eq!(purge_on("bg", tmp.path(), &script).await, kept);
    assert_eq!(std::fs::read_to_string(transcript).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn the_other_modes_of_claude_code_delete_the_files_too() {
    for mode in ["sdk", "oneshot"] {
        let tmp = tempfile::tempdir().unwrap();
        let outcome = purge_on(mode, tmp.path(), "#!/bin/sh\nexit 1\n").await;
        assert_eq!(
            outcome,
            cctui_proto::adapter::PurgeOutcome::Done { files: 1, bytes: 16 },
            "{mode}"
        );
        assert_eq!(std::fs::read_dir(tmp.path().join("projects/-w")).unwrap().count(), 0);
    }
}

/// A command that lay around too long begins nothing.
#[tokio::test]
async fn a_purge_past_its_time_is_not_begun() {
    let (ctx, mut harness) = ctx(serde_json::json!({}));
    let mut driver = Late;
    let order = AdapterCommand::Purge {
        local_id: GHOST.into(),
        command_id: PURGE,
        working_dir: "/w".into(),
        quiet_secs: 0,
        seen_bytes: 0,
        expires_at: chrono::Utc::now() - chrono::Duration::seconds(1),
    };
    crate::adapter_runtime::dispatch_command(&mut driver, &ctx.events, order).await;
    let answer = harness.events.recv().await;
    let why = cctui_proto::adapter::PurgeKept::Late;
    assert!(
        matches!(answer, Some(AdapterEvent::Purged { outcome, .. })
            if outcome == cctui_proto::adapter::PurgeOutcome::Kept { why }),
        "{answer:?}"
    );
}

struct Late;

#[async_trait::async_trait]
impl crate::adapter_runtime::SessionDriver for Late {
    fn adapter_id(&self) -> &'static str {
        "late"
    }

    async fn spawn(
        &mut self,
        _: SessionSpec,
        _: Option<Uuid>,
        _: Option<Uuid>,
    ) -> crate::adapter_runtime::CommandOutcome {
        panic!("only purged")
    }

    async fn send_message(
        &mut self,
        _: String,
        _: String,
    ) -> crate::adapter_runtime::CommandOutcome {
        panic!("only purged")
    }

    async fn reply(
        &mut self,
        _: String,
        _: String,
        _: Option<Vec<Vec<usize>>>,
        _: BTreeMap<String, String>,
        _: Option<Uuid>,
        _: Option<Uuid>,
    ) -> crate::adapter_runtime::CommandOutcome {
        panic!("only purged")
    }

    async fn kill(&mut self, _: String, _: Option<i32>) -> crate::adapter_runtime::CommandOutcome {
        panic!("only purged")
    }

    async fn purge(
        &mut self,
        _: crate::adapter_runtime::PurgeOrder,
    ) -> Option<cctui_proto::adapter::PurgeOutcome> {
        panic!("begun")
    }
}
