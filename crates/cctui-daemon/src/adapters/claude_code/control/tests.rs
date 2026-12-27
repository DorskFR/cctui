use super::test_support::*;
use super::*;

#[tokio::test]
async fn fork_dispatch_preserves_the_child_gateway_hint_when_the_pull_is_unavailable() {
    let (d, _events) = driver();
    let mut spec = launch_argv_spec();
    spec.working_dir = Some(d.cfg.jobs_root.parent().unwrap().to_string_lossy().into_owned());
    spec.env = env_of(&[
        ("ANTHROPIC_BASE_URL", "https://gateway.invalid/anthropic"),
        ("ANTHROPIC_AUTH_TOKEN", "child-token"),
    ]);
    let child = uuid::Uuid::new_v4().to_string();
    let dispatch = d
        .prepare_fork(Path::new("/unused.sock"), "parent", &spec, Some(&child), None)
        .await
        .unwrap();
    assert_eq!(dispatch.req["d"]["env"]["ANTHROPIC_AUTH_TOKEN"], "child-token");
    assert_eq!(dispatch.req["d"]["reattachEnv"]["ANTHROPIC_AUTH_TOKEN"], "child-token");
    assert_eq!(dispatch.session_id, child);
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

fn refused_for_hook_settings<T>(launched: anyhow::Result<T>) {
    let Err(err) = launched else { panic!("the launch was not refused") };
    assert!(err.downcast_ref::<HookSettingsError>().is_some(), "{err:#}");
    assert!(format!("{err:#}").contains("refusing to launch without cctui's hooks"), "{err:#}");
}

fn stop_policy() -> cctui_proto::hook_policy::HookPolicy {
    use cctui_proto::hook_policy::{HookEvent, HookPolicy, HookRule, ToolClass};
    HookPolicy {
        rules: vec![HookRule {
            event: HookEvent::Stop,
            tool: ToolClass::Any,
            command: "p-stop".into(),
            timeout_secs: None,
        }],
    }
}

fn workdir_spec(d: &Driver) -> cctui_proto::adapter::SessionSpec {
    let mut spec = launch_argv_spec();
    spec.working_dir = Some(d.cfg.jobs_root.parent().unwrap().to_string_lossy().into_owned());
    spec
}

#[tokio::test]
async fn a_spawn_with_or_without_a_policy_is_refused_when_its_settings_cannot_be_written() {
    let (d, mut events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::unwritable(tmp.path());
    for policy in [Some(stop_policy()), None] {
        let mut spec = workdir_spec(&d);
        spec.hook_policy = policy;
        let id = uuid::Uuid::new_v4().to_string();
        refused_for_hook_settings(
            d.prepare_spawn(Path::new("/unused.sock"), &spec, Some(&id)).await,
        );
    }
    assert!(events.try_recv().is_err(), "a refused spawn reports through its command result");
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn a_fork_is_refused_when_its_settings_cannot_be_written() {
    let (d, _events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::unwritable(tmp.path());
    let child = uuid::Uuid::new_v4().to_string();
    refused_for_hook_settings(
        d.prepare_fork(Path::new("/unused.sock"), "parent", &workdir_spec(&d), Some(&child), None)
            .await,
    );
    assert!(d.fork_parent_by_short.lock().unwrap().is_empty(), "the fork never linked its parent");
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn a_dispatched_worker_spec_is_refused_when_its_settings_cannot_be_written() {
    use cctui_proto::hook_policy::DISPATCH_POLICY_FIELD;
    let (d, _events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::unwritable(tmp.path());
    let payload = json!({ DISPATCH_POLICY_FIELD: stop_policy(), "prompt": "go" });
    let mut spec = Driver::build_dispatch_spec(&payload).unwrap();
    assert!(spec.hook_policy.is_some());
    spec.working_dir = workdir_spec(&d).working_dir;
    let id = uuid::Uuid::new_v4().to_string();
    refused_for_hook_settings(d.prepare_spawn(Path::new("/unused.sock"), &spec, Some(&id)).await);
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn a_dispatched_pod_reports_a_refused_launch_and_sends_nothing() {
    use cctui_proto::hook_policy::DISPATCH_POLICY_FIELD;
    let (d, _events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("claude.sock");
    let ops = dead_worker_socket(&sock);
    let _root = ConfigRootOverride::unwritable(tmp.path());
    let payload = json!({ DISPATCH_POLICY_FIELD: stop_policy(), "prompt": "go" });
    let mut spec = Driver::build_dispatch_spec(&payload).unwrap();
    spec.working_dir = workdir_spec(&d).working_dir;
    let id = uuid::Uuid::new_v4().to_string();
    let mut reported = Vec::new();
    let dispatched = d
        .dispatch_started_session(&sock, &spec, &id, |err| reported.push(format!("{err:#}")))
        .await;
    refused_for_hook_settings(dispatched);
    assert_eq!(reported.len(), 1, "the refusal is reported exactly once");
    assert!(reported[0].starts_with("refusing to launch"), "{}", reported[0]);
    assert!(ops.lock().unwrap().is_empty(), "nothing reached the claude daemon");
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn a_policy_spawn_without_a_machine_key_is_refused_before_any_settings_exist() {
    let (d, _events) = driver();
    assert!(d.machine_key.is_none());
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(tmp.path());
    let mut spec = workdir_spec(&d);
    spec.hook_policy = Some(stop_policy());
    let id = uuid::Uuid::new_v4().to_string();
    let Err(err) = d.prepare_spawn(Path::new("/unused.sock"), &spec, Some(&id)).await else {
        panic!("a policy launch without a seal key was not refused");
    };
    assert!(
        matches!(
            err.downcast_ref::<HookSettingsError>(),
            Some(HookSettingsError::PolicyNotKept { .. })
        ),
        "{err:#}"
    );
    let settings = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("hook-settings-"))
        .count();
    assert_eq!(settings, 0, "no --settings file was written for the refused launch");
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

/// Answers every control-socket request with a dead worker and records its op.
fn dead_worker_socket(sock: &Path) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::UnixListener::bind(sock).unwrap();
    let ops = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = ops.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read_half, mut write_half) = stream.into_split();
            let mut line = String::new();
            let mut reader = tokio::io::BufReader::new(read_half);
            if reader.read_line(&mut line).await.is_err() {
                continue;
            }
            let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap_or_default();
            seen.lock().unwrap().push(req["op"].as_str().unwrap_or("?").to_owned());
            let _ = write_half.write_all(b"{\"ok\":true,\"alive\":false}\n").await;
        }
    });
    ops
}

#[tokio::test]
async fn a_cold_resume_is_refused_and_dispatches_nothing_when_its_settings_cannot_be_written() {
    let (d, _events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let short = "c01dfee0";
    let root = tmp.path().join("cfg");
    std::fs::create_dir_all(root.join(format!("hook-settings-{short}.json"))).unwrap();
    let _root = ConfigRootOverride::set(&root);
    let sock = tmp.path().join("claude.sock");
    let ops = dead_worker_socket(&sock);
    let cwd = workdir_spec(&d).working_dir.unwrap();
    let resumed = d
        .resume_worker(
            &sock,
            short,
            "local",
            Some("c01dfee0-0000-4000-8000-000000000000"),
            Some(&cwd),
            &std::collections::BTreeMap::new(),
        )
        .await;
    refused_for_hook_settings(resumed);
    assert_eq!(*ops.lock().unwrap(), ["has"], "no dispatch reached the claude daemon");
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

#[test]
fn supervise_daemon_defaults_on_and_is_disablable_by_config() {
    assert!(DriverConfig::default().supervise_daemon);
    assert!(DriverConfig::from_value(&serde_json::json!({})).supervise_daemon);
    assert!(
        !DriverConfig::from_value(&serde_json::json!({"supervise_daemon": false})).supervise_daemon
    );
    assert!(!driver().0.cfg.supervise_daemon, "the test driver must never supervise");
}

#[test]
fn a_machine_local_env_override_wins_over_the_server_side_config() {
    assert_eq!(supervise_env_override(None), None);
    assert_eq!(supervise_env_override(Some("")), None);
    assert_eq!(supervise_env_override(Some("  ")), None);
    assert_eq!(supervise_env_override(Some("maybe")), None);
    for off in ["0", "false", "no", "OFF", " false "] {
        assert_eq!(supervise_env_override(Some(off)), Some(false), "{off}");
    }
    for on in ["1", "true", "YES", "on"] {
        assert_eq!(supervise_env_override(Some(on)), Some(true), "{on}");
    }
}

#[test]
fn reseed_interval_defaults_and_honors_override() {
    assert_eq!(reseed_interval_from(None), Duration::from_hours(1));
    assert_eq!(reseed_interval_from(Some("120".into())), Duration::from_mins(2));
    // Zero / garbage fall back to the hourly default rather than a hot loop.
    assert_eq!(reseed_interval_from(Some("0".into())), Duration::from_hours(1));
    assert_eq!(reseed_interval_from(Some("nope".into())), Duration::from_hours(1));
}

#[test]
fn reseed_runs_on_first_pass_reattach_and_after_interval() {
    let interval = Duration::from_hours(1);
    // First pass (never re-seeded) always runs.
    assert!(reseed_due(None, interval, false));
    // A fresh pass is not due again until the interval elapses...
    assert!(!reseed_due(Some(Instant::now()), interval, false));
    // ...unless the daemon just (re)attached to the claude socket.
    assert!(reseed_due(Some(Instant::now()), interval, true));
    // Past the interval, the periodic renewal fires.
    let stale = Instant::now().checked_sub(Duration::from_secs(3601)).unwrap();
    assert!(reseed_due(Some(stale), interval, false));
}

#[test]
fn kill_signal_name_maps_to_claude_enum() {
    // The interrupt route sends 15; kill_session sends None (handled at the
    // call site). Anything that is not SIGKILL must map to SIGTERM so it
    // satisfies claude's `["SIGTERM","SIGKILL"]` enum; a numeric signal is
    // rejected outright.
    assert_eq!(kill_signal_name(15), "SIGTERM");
    assert_eq!(kill_signal_name(9), "SIGKILL");
    assert_eq!(kill_signal_name(2), "SIGTERM");
}

#[test]
fn only_spares_and_dying_jobs_are_hidden() {
    let fleet = snap("aaaaaaaa", "working", None);
    assert!(fleet.is_user_visible());
    assert!(!fleet.is_foreign());

    // A human's own job is visible — it is just never touched automatically.
    for foreign in ["shell", "cli", "bg", "interactive"] {
        let mut s = snap("bbbbbbbb", "working", None);
        s.source = Some(foreign.into());
        assert!(s.is_user_visible(), "{foreign} must stay visible");
        assert!(s.is_foreign());
    }

    let mut spare = snap("eeeeeeee", "working", None);
    spare.source = Some(SPARE_SOURCE.into());
    assert!(!spare.is_user_visible());
    assert!(spare.is_foreign());

    // Older claude builds omit `source`; those are ours.
    let mut no_source = snap("cccccccc", "working", None);
    no_source.source = None;
    assert!(no_source.is_user_visible());
    assert!(!no_source.is_foreign());

    let mut dying = snap("dddddddd", "working", None);
    dying.dying = true;
    assert!(!dying.is_user_visible());
}

#[test]
fn resume_guard_bounds_supervisor_revives_but_yields_to_the_caller() {
    let guarded = with_resume_guard(std::collections::BTreeMap::new());
    assert_eq!(guarded.get("CLAUDE_CODE_RESUME_INTERRUPTED_TURN").unwrap(), "0");
    assert_eq!(
        guarded.get("CLAUDE_CODE_RESUME_INTERRUPTED_TURN_MAX_AGE_MS").unwrap(),
        RESUME_INTERRUPTED_TURN_MAX_AGE_MS
    );
    // A bound of 0 would mean "no bound" — never emit that as the default.
    assert_ne!(RESUME_INTERRUPTED_TURN_MAX_AGE_MS, "0");

    let explicit = with_resume_guard(env_of(&[
        ("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", "1"),
        ("ANTHROPIC_BASE_URL", "http://gw"),
    ]));
    assert_eq!(explicit.get("CLAUDE_CODE_RESUME_INTERRUPTED_TURN").unwrap(), "1");
    assert_eq!(explicit.get("ANTHROPIC_BASE_URL").unwrap(), "http://gw");
    assert!(explicit.contains_key("CLAUDE_CODE_RESUME_INTERRUPTED_TURN_MAX_AGE_MS"));
}

#[tokio::test]
async fn injected_turn_stamps_every_encoding_with_one_id() {
    let (d, mut rx) = driver();
    let id = uuid::Uuid::new_v4();
    d.note_turn("sess-1", "look at this", Some(id));
    // The three shapes Claude stores one attachment-carrying turn in.
    for text in [
        "look at this\nAttached file:\n- /tmp/cctui-uploads/sess-1/shot.png",
        "[Image #1][shot.png]look at this",
        "[Image: source: /tmp/cctui-uploads/sess-1/shot.png]",
    ] {
        d.emit_fresh(AdapterEvent::Message {
            local_id: "sess-1".into(),
            payload: json!({"role": "user", "text": text, "meta": false}),
            turn_id: None,
        })
        .await;
    }
    for _ in 0..3 {
        let AdapterEvent::Message { turn_id, .. } = rx.recv().await.unwrap() else {
            panic!("want Message")
        };
        assert_eq!(turn_id, Some(id));
    }

    d.emit_fresh(AdapterEvent::Message {
        local_id: "sess-1".into(),
        payload: json!({"role": "assistant", "text": "on it"}),
        turn_id: None,
    })
    .await;
    let AdapterEvent::Message { turn_id, .. } = rx.recv().await.unwrap() else {
        panic!("want Message")
    };
    assert_eq!(turn_id, None, "assistant text must not inherit the turn id");

    d.emit_fresh(AdapterEvent::Message {
        local_id: "sess-2".into(),
        payload: json!({"role": "user", "text": "hi"}),
        turn_id: None,
    })
    .await;
    let AdapterEvent::Message { turn_id, .. } = rx.recv().await.unwrap() else {
        panic!("want Message")
    };
    assert_eq!(turn_id, None, "another session's turn must not inherit it");
}

#[tokio::test]
async fn a_reply_without_a_turn_id_clears_the_previous_one() {
    let (d, mut rx) = driver();
    d.note_turn("sess-1", "ship it", Some(uuid::Uuid::new_v4()));
    d.note_turn("sess-1", "", None);
    d.emit_fresh(AdapterEvent::Message {
        local_id: "sess-1".into(),
        payload: json!({"role": "user", "text": "typed in the TUI"}),
        turn_id: None,
    })
    .await;
    let AdapterEvent::Message { turn_id, .. } = rx.recv().await.unwrap() else {
        panic!("want Message")
    };
    assert_eq!(turn_id, None);
}

#[test]
fn a_turn_id_older_than_the_window_is_not_reused() {
    let (d, _rx) = driver();
    let id = uuid::Uuid::new_v4();
    let stale = Instant::now()
        .checked_sub(TURN_ID_WINDOW + Duration::from_secs(1))
        .expect("monotonic clock must already be older than the window");
    let turn = PendingTurn { id, at: stale, text: None, read: None };
    d.pending_turns.lock().unwrap().insert("sess-1".into(), vec![turn]);
    assert_eq!(d.turn_for("sess-1", "typed in the TUI"), None);
}

#[test]
fn a_line_takes_the_turn_of_the_message_it_repeats() {
    let (d, _rx) = driver();
    let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    // Longer than the head that a fingerprint also knows a message by.
    let spoken = |words: &str| format!("{}\n\n{words}", "The user spoke this aloud. ".repeat(20));
    d.note_turn("sess-1", &spoken("Is it done?"), Some(first));
    d.note_turn("sess-1", &spoken("And the tests?"), Some(second));
    assert_eq!(d.turn_for("sess-1", &spoken("Is it done?")), Some(first));
    assert_eq!(d.turn_for("sess-1", &spoken("And the tests?")), Some(second));
    assert_eq!(d.turn_for("sess-1", "[Image #1]something else"), Some(second));
}

#[test]
fn a_message_queued_behind_a_long_turn_keeps_its_id_and_lends_it_to_no_other() {
    let (d, _rx) = driver();
    let id = uuid::Uuid::new_v4();
    let Some(ago) = Instant::now().checked_sub(TURN_ID_WINDOW + Duration::from_secs(1)) else {
        return;
    };
    let text = delivered::fingerprint("yes");
    let hold = |read| {
        let turn = PendingTurn { id, at: ago, text, read };
        d.pending_turns.lock().unwrap().insert("sess-1".into(), vec![turn]);
    };
    hold(None);
    assert_eq!(d.turn_for("sess-1", "no"), None);
    assert_eq!(d.turn_for("sess-1", "yes"), Some(id));
    hold(Some(ago));
    assert_eq!(d.turn_for("sess-1", "yes"), None, "typed again in the TUI");
}

#[test]
fn is_dead_parses_defensive_shapes() {
    // no live known-dead sample, so several plausible shapes.
    let mut s = snap("abcd1234", "working", None);
    assert!(!s.is_dead(), "live working session is not dead");

    s.gone = true;
    assert!(s.is_dead(), "gone flag → dead");
    s.gone = false;

    s.dead = true;
    assert!(s.is_dead(), "dead flag → dead");
    s.dead = false;

    s.alive = Some(false);
    assert!(s.is_dead(), "alive:false → dead");
    s.alive = Some(true);
    assert!(!s.is_dead(), "alive:true → not dead");
    s.alive = None;

    s.status = Some("Exited".into());
    assert!(s.is_dead(), "status:exited (case-insensitive) → dead");
    s.status = Some("process gone".into());
    assert!(s.is_dead(), "status:'process gone' → dead");
    s.status = Some("running".into());
    assert!(!s.is_dead(), "status:running → not dead");
    s.status = None;

    s.state = Some("gone".into());
    assert!(s.is_dead(), "state:gone → dead");
    s.state = Some("working".into());
    assert!(!s.is_dead(), "state:working → not dead");
    s.state = None;

    s.tempo = Some("dead".into());
    assert!(s.is_dead(), "tempo:dead → dead");
    s.tempo = None;

    // the observed live shape — state:"failed", tempo:"idle",
    // detail:"process gone while supervisor was down". The phrase is
    // embedded in a sentence in `detail`, so it must match as a substring.
    s.state = Some("failed".into());
    s.tempo = Some("idle".into());
    s.detail = Some("process gone while supervisor was down".into());
    assert!(s.is_dead(), "detail containing 'process gone' → dead");
    s.detail = Some("Working on the fix".into());
    assert!(!s.is_dead(), "ordinary detail → not dead");
}

#[tokio::test]
async fn resolve_short_for_removal_uses_live_map_then_derives() {
    // removal targets completed sessions, which have already
    // dropped out of the live roster. Prefer the live reverse map, but
    // fall back to the session UUID's first group (== the short).
    let (mut d, _rx) = driver();
    let mut s = snap("deadbeef", "working", None);
    s.session_id = Some("deadbeef-1111-2222-3333-444455556666".into());
    d.apply_snapshot(vec![s]).await;
    // Live: resolved from the map.
    assert_eq!(
        d.resolve_short_for_removal("deadbeef-1111-2222-3333-444455556666").unwrap(),
        "deadbeef"
    );
    // Exited (not in the map): derived from the UUID's first group.
    assert_eq!(
        d.resolve_short_for_removal("c0ffee00-9999-8888-7777-666655554444").unwrap(),
        "c0ffee00"
    );
    // Non-hex / malformed first group: refuse rather than guess.
    assert!(d.resolve_short_for_removal("zzzzzzzz-0000").is_err());
}

#[tokio::test]
async fn slow_discovery_keeps_the_roster_and_does_not_kickstart() {
    let (mut d, mut events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let hash = tmp.path().join("hash");
    std::fs::create_dir(&hash).unwrap();
    let sock = hash.join("control.sock");
    let _listener = tokio::net::UnixListener::bind(&sock).unwrap();
    d.cfg.discovery = Discovery::with_base(tmp.path().to_path_buf());
    d.roster.insert("aabbccdd".into());
    d.short_by_session.insert("session".into(), "aabbccdd".into());
    d.poll_once().await.unwrap();
    assert!(d.roster.contains("aabbccdd"));
    assert_eq!(d.short_by_session.get("session").as_deref(), Some("aabbccdd"));
    assert!(!d.churned, "a slow probe must not trigger reattachment churn");
    assert!(events.try_recv().is_err(), "no false session end may be emitted");
    assert_eq!(
        d.ensure_socket().await.unwrap(),
        sock,
        "a listening daemon needs no duplicate supervisor"
    );
}

#[test]
fn a_peer_turn_waits_for_an_open_ask_form_and_a_human_reply_does_not() {
    let peer = "<cross-session-message from=\"remote:x\" origin=\"remote\">\nyes\n\
                </cross-session-message>";
    assert!(super::defers_for_ask(true, peer));
    assert!(super::defers_for_ask(true, "<cctui-room name=\"ops\" from=\"a\">\nhi\n</cctui-room>"));
    assert!(!super::defers_for_ask(false, peer), "no form up: delivered at once");
    assert!(!super::defers_for_ask(true, "go with option 2"), "the human still answers the form");
}

#[test]
fn an_ask_that_opens_mid_flush_is_recognised_so_the_turn_is_requeued() {
    let err: anyhow::Error = super::reply::AskOpened.into();
    assert!(err.is::<super::reply::AskOpened>());
    assert!(!anyhow::anyhow!("socket gone").is::<super::reply::AskOpened>());
}

#[tokio::test]
async fn a_dead_worker_drops_its_stale_ask_and_an_ended_one_its_deferred_peer_turns() {
    let peer = "<cctui-room name=\"ops\" from=\"a\">\nhi\n</cctui-room>";
    let (mut d, mut rx) = driver();
    for id in ["hib", "gone"] {
        d.pending_asks.lock().unwrap().insert(id.to_owned(), None);
        assert!(matches!(d.send_message(id.to_owned(), peer.to_owned()).await, Ok(Handled::Done)));
    }
    assert_eq!(d.deferred_peer.len(), 2);

    d.mark_dead("f00dc1a1", "hib", true).await;
    d.mark_dead("f00dc1a2", "gone", false).await;

    assert!(d.pending_asks.lock().unwrap().is_empty(), "no ask outlives its worker");
    assert!(d.deferred_peer.contains_key("hib"), "a hibernated worker still gets its turns");
    assert!(!d.deferred_peer.contains_key("gone"), "an ended session's turns are dropped");
    let mut resolved = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        if let AdapterEvent::AskResolved { local_id } = evt {
            resolved.push(local_id);
        }
    }
    assert_eq!(resolved, ["hib", "gone"]);
}

const PEER: &str = "<cctui-room name=\"ops\" from=\"a\">\nhi\n</cctui-room>";

#[tokio::test]
async fn a_peer_turn_behind_an_open_form_outlives_the_daemon() {
    let (mut d, _rx) = driver();
    d.pending_asks.lock().unwrap().insert("s1".to_owned(), None);
    d.send_message("s1".to_owned(), PEER.to_owned()).await.unwrap();
    let (events, _events_rx) = mpsc::channel(8);
    let (_commands_tx, commands) = mpsc::channel(8);
    let next = Driver::new(d.cfg.clone(), events, commands, CancellationToken::new());
    assert!(next.deferred_peer.contains_key("s1"), "a restart must not lose the message");
}

/// A hibernated worker that cannot be started: the job is on disk, and the
/// claude daemon does not answer.
#[tokio::test]
async fn a_peer_turn_is_kept_when_its_worker_does_not_start_and_reported_at_last() {
    let (d, mut rx) = driver();
    let local_id = "aabbccdd-0000-4000-8000-000000000000";
    std::fs::create_dir_all(d.cfg.jobs_root.join("aabbccdd")).unwrap();
    let sock = Path::new("/nonexistent/control.sock");
    let mut turn = PeerTurn::from(PEER.to_owned());
    let mut kept = 0;
    loop {
        let env = std::collections::BTreeMap::new();
        let job = d.reply_job(sock, local_id, &turn.text, None, env, None).unwrap();
        let done = super::lanes::deliver_in_order(vec![(job, turn)]).await;
        let Some(again) = done.undelivered.into_iter().next() else { break };
        assert!(rx.try_recv().is_err(), "nothing is said while there are tries left");
        turn = again;
        kept += 1;
    }
    assert!(kept > 1, "one failed start is not the end: {kept}");
    let AdapterEvent::Message { local_id: told, payload, .. } = rx.try_recv().unwrap() else {
        panic!("the session's timeline says what was lost");
    };
    assert_eq!(told, local_id);
    assert_eq!(payload["marker"], "cctui/peer-lost");
    assert!(payload["text"].as_str().unwrap().contains("\nhi\n"));
}

/// The final poll of a daemon that stops: what it takes off the disk is lost.
#[tokio::test]
async fn a_daemon_that_stops_leaves_the_waiting_turns_on_disk() {
    let (mut d, _rx) = driver();
    d.defer_peer("s1", PEER.to_owned().into()).await;
    d.shutdown.cancel();
    d.flush_deferred_peer(Path::new("/nonexistent/control.sock")).await;
    let store = d.cfg.peer_queue_path.clone();
    assert!(super::peer_queue::PeerQueue::open(store).contains_key("s1"));
}

#[tokio::test]
async fn the_interrupter_drops_a_stale_ask_only_when_one_is_up() {
    let (d, mut rx) = driver();
    d.pending_asks.lock().unwrap().insert("s".to_owned(), None);
    super::drop_stale_ask(&d.pending_asks, &d.events, "s").await;
    super::drop_stale_ask(&d.pending_asks, &d.events, "s").await;
    assert!(d.pending_asks.lock().unwrap().is_empty());
    assert!(matches!(rx.try_recv(), Ok(AdapterEvent::AskResolved { .. })));
    assert!(matches!(rx.try_recv(), Ok(AdapterEvent::PlanResolved { .. })));
    assert!(rx.try_recv().is_err(), "a second drop emits nothing");
}

#[tokio::test]
async fn the_launch_pull_carries_the_servers_hook_policy_record() {
    use std::io::{Read, Write};

    use cctui_proto::hook_policy::{HookPolicyStatus, SessionHookPolicy};

    let recorded =
        SessionHookPolicy { rules: stop_policy().rules, status: Some(HookPolicyStatus::Applied) };
    let body = serde_json::to_string(&cctui_proto::api::GatewayEnvResponse {
        account_bound: false,
        hook_policy: Some(recorded.clone()),
        ..Default::default()
    })
    .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let _ = sock.read(&mut [0u8; 4096]).unwrap();
        let _ = write!(
            sock,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });

    let server = crate::client::ServerClient::new(format!("http://{addr}"));
    let launch = resolve_launch_env_for(
        Some(&server),
        Some(&"machine-key".to_owned()),
        "s1",
        &std::collections::BTreeMap::new(),
    )
    .await
    .expect("an unbound session launches");
    assert!(launch.pulled);
    assert_eq!(launch.hook_policy, Some(recorded));

    let offline = resolve_launch_env_for(None, None, "s1", &std::collections::BTreeMap::new())
        .await
        .expect("no server degrades to the hint");
    assert_eq!(offline.hook_policy, None, "no pull, no record: the kept copy decides");
}

/// The launch of a session whose pull is answered with a server error.
async fn launch_without_a_pull() -> anyhow::Result<LaunchEnv> {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut sock, _)) = listener.accept() {
            let _ = sock.read(&mut [0u8; 4096]);
            let _ = write!(
                sock,
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    });
    let server = crate::client::ServerClient::new(format!("http://{addr}"));
    let hint = std::collections::BTreeMap::from([("HINT".to_owned(), "1".to_owned())]);
    resolve_launch_env_for(Some(&server), Some(&"machine-key".to_owned()), "s1", &hint).await
}

/// A pull that succeeds and says which rules the user has.
async fn pull_with(rules: &[&str]) {
    let body = serde_json::to_string(&cctui_proto::api::GatewayEnvResponse {
        deny_rules: Some(rules.iter().map(|r| (*r).to_owned()).collect()),
        ..Default::default()
    })
    .unwrap();
    let server = crate::client::ServerClient::new(serve_gateway_env(body));
    let hint = std::collections::BTreeMap::new();
    resolve_launch_env_for(Some(&server), Some(&"machine-key".to_owned()), "s1", &hint)
        .await
        .expect("the pull answers");
}

#[tokio::test]
async fn a_failed_pull_starts_as_pushed_when_no_deny_rules_are_known() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(&tmp.path().join("cfg"));
    for known in [None, Some(&[] as &[&str])] {
        if let Some(rules) = known {
            pull_with(&["Read(~/.aws/**)"]).await;
            pull_with(rules).await;
        }
        let launch = launch_without_a_pull().await.expect("almost nobody has deny rules");
        assert_eq!(launch.env["HINT"], "1");
        assert!(!launch.pulled && launch.settings.is_none(), "{:?}", launch.settings);
    }
}

#[tokio::test]
async fn a_failed_pull_starts_under_the_last_known_deny_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(&tmp.path().join("cfg"));
    pull_with(&["Read(~/.aws/**)"]).await;
    let launch = launch_without_a_pull().await.expect("the rules are known");
    let deny = json!({ "permissions": { "deny": ["Read(~/.aws/**)"] } });
    assert_eq!((launch.env["HINT"].as_str(), launch.settings), ("1", Some(deny)));
}

#[tokio::test]
async fn a_failed_pull_is_refused_when_deny_rules_exist_but_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cfg");
    let _root = ConfigRootOverride::set(&root);
    pull_with(&["Read(~/.aws/**)"]).await;
    std::fs::write(root.join("deny-rules.json"), b"{").unwrap();
    let Err(refused) = launch_without_a_pull().await else { panic!("it starts without them") };
    assert!(refused.is::<DenyRulesUnread>());
    assert!(refused.to_string().contains("deny rules could not be read"), "{refused}");
}

/// Answers `has` with a dead worker until a `dispatch` arrives, then alive,
/// and keeps the dispatch request.
fn resumable_worker_socket(
    sock: &Path,
) -> std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>> {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::UnixListener::bind(sock).unwrap();
    let dispatched = std::sync::Arc::new(std::sync::Mutex::new(None));
    let seen = dispatched.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read_half, mut write_half) = stream.into_split();
            let mut line = String::new();
            let mut reader = tokio::io::BufReader::new(read_half);
            if reader.read_line(&mut line).await.is_err() {
                continue;
            }
            let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap_or_default();
            let reply = if req["op"] == "dispatch" {
                *seen.lock().unwrap() = Some(req);
                serde_json::json!({"ok": true, "via": "spare"})
            } else {
                serde_json::json!({"ok": true, "alive": seen.lock().unwrap().is_some()})
            };
            let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
        }
    });
    dispatched
}

fn serve_gateway_env(body: String) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut sock, _)) = listener.accept() {
            let _ = sock.read(&mut [0u8; 4096]);
            let _ = write!(
                sock,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_resume_relaunches_with_the_agent_relay_keyed_by_the_cctui_session() {
    let (d, _events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(&tmp.path().join("cfg"));
    let body = serde_json::to_string(&cctui_proto::api::GatewayEnvResponse {
        account_bound: false,
        model: Some("claude-opus-5-6".to_owned()),
        effort: Some("low".to_owned()),
        spawn_capability: Some(cctui_proto::api::SpawnCapability {
            adapters: vec!["claude-code".to_owned()],
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let mut launcher = d.launcher();
    launcher.server = Some(crate::client::ServerClient::new(serve_gateway_env(body)));
    launcher.machine_key = Some("machine-key".to_owned());
    let sock = tmp.path().join("claude.sock");
    let dispatched = resumable_worker_socket(&sock);
    let (short, local_id) = ("c01dfe11", "6c0a1e55-0000-4000-8000-000000000000");
    let rotated = "c01dfe11-0000-4000-8000-000000000000";
    let cwd = workdir_spec(&d).working_dir.unwrap();

    launcher
        .resume_worker(
            &sock,
            short,
            local_id,
            Some(rotated),
            Some(&cwd),
            &std::collections::BTreeMap::new(),
        )
        .await
        .expect("the resume dispatches");

    let req = dispatched.lock().unwrap().clone().expect("a dispatch reached claude");
    let strings = |v: &serde_json::Value| -> Vec<String> {
        v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect()
    };
    let flag = |argv: &[String], name: &str| -> String {
        let at = argv.iter().position(|a| a == name).unwrap_or_else(|| panic!("{name}: {argv:?}"));
        argv[at + 1].clone()
    };
    let args = strings(&req["d"]["launch"]["args"]);
    assert_eq!(flag(&args, "--resume"), rotated);
    let mcp_path = flag(&args, "--mcp-config");
    assert_eq!(flag(&strings(&req["d"]["respawnFlags"]), "--mcp-config"), mcp_path);
    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
    let relay_args = strings(&mcp["mcpServers"]["cctui"]["args"]);
    assert_eq!(flag(&relay_args, "--session"), local_id, "not the rotated resume id");
    let settings = std::fs::read_to_string(flag(&args, "--settings")).unwrap();
    assert!(
        settings.contains("mcp-wait") && settings.contains(local_id),
        "SessionStart waits for the relay: {settings}"
    );
    let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(settings["effortLevel"], "low", "the effort comes back, there is no state.json");
    assert_eq!(settings["model"], json!(null), "the server's name of it may lack its variant");
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}

/// Accepts connections and reads the request, but never answers it.
fn silent_server() -> String {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut sock, _)) = listener.accept() {
            let _ = sock.read(&mut [0u8; 4096]);
            std::mem::forget(sock);
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_spawn_whose_gateway_env_pull_never_answers_is_refused_within_the_timeout() {
    let (mut d, mut events) = driver();
    let tmp = tempfile::tempdir().unwrap();
    let _root = ConfigRootOverride::set(&tmp.path().join("cfg"));
    d.server = Some(crate::client::ServerClient::with_timeouts(
        silent_server(),
        Duration::from_millis(300),
        Duration::from_millis(300),
    ));
    d.machine_key = Some("machine-key".to_owned());
    let spec = workdir_spec(&d);
    let session = uuid::Uuid::new_v4().to_string();
    let command_id = uuid::Uuid::new_v4();
    let plan = d.plan_spawn(&tmp.path().join("unused.sock"), &spec, Some(&session)).unwrap();
    plan.run_detached(d.events.clone(), Some(command_id));

    let (ok, error) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let AdapterEvent::CommandResult { command_id: got, ok, error } =
                events.recv().await.expect("event stream open")
                && got == command_id
            {
                return (ok, error.unwrap_or_default());
            }
        }
    })
    .await
    .expect("the spawn got a verdict instead of hanging");
    assert!(!ok, "a launch with no answer from the server was accepted");
    assert!(error.contains("did not answer the gateway-env pull"), "{error}");
    std::fs::remove_dir_all(d.cfg.jobs_root.parent().unwrap()).unwrap();
}
