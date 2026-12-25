use super::*;
use crate::diagnose::{TrafficError, TrafficFrame};

const NOW: i64 = 1_700_000_000_000;
const AGES: [i64; 4] = [60_001, 60_000, 1, 0];

fn frame(age: i64, transport: &str) -> TrafficFrame {
    TrafficFrame {
        ts_ms: NOW - age,
        direction: "out".into(),
        label: "l".into(),
        json: "{}".into(),
        transport: transport.into(),
    }
}

/// Every list of up to two items.
fn lists<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    let mut out = vec![vec![]];
    out.extend(items.iter().map(|a| vec![a.clone()]));
    out.extend(items.iter().flat_map(|a| items.iter().map(|b| vec![a.clone(), b.clone()])));
    out
}

/// Logs of up to two errors, the second a second younger than the first.
fn error_logs(kinds: &[(&'static str, &'static str)]) -> Vec<Vec<TrafficError>> {
    let error = |i: i64, (transport, message): &(&str, &str)| TrafficError {
        ts_ms: NOW - 2_000 + i * 1_000,
        message: (*message).into(),
        transport: (*transport).into(),
    };
    lists(kinds).iter().map(|l| (0..).zip(l).map(|(i, k)| error(i, k)).collect()).collect()
}

/// The number and the age of the youngest of the errors `of` picks.
fn seen(log: &[TrafficError], of: impl Fn(&TrafficError) -> bool) -> Option<(u32, i64)> {
    let ages: Vec<i64> = log.iter().filter(|e| of(e)).map(|e| NOW - e.ts_ms).collect();
    Some((u32::try_from(ages.len()).unwrap(), *ages.iter().min()?))
}

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Each reason is given exactly when its own facts hold, whatever the others are, in the order of
/// the enum. Bound: up to two frames and two errors, a frame age on each side of the minute.
/// Assumed: logs are oldest first, as their fields say.
#[test]
fn codex_gives_each_reason_exactly_when_its_facts_hold() {
    use SilenceReason as R;
    let kinds: Vec<_> = AGES.iter().flat_map(|a| [(*a, "stdio"), (*a, "shared")]).collect();
    let tails = lists(&kinds).into_iter().filter(|l| l.len() < 2 || l[0].0 > l[1].0);
    let logs = error_logs(&[
        ("shared", "connection dropped before request 7 was answered"),
        ("shared", "turn/start: boom"),
        ("stdio", "connection dropped"),
    ]);
    let auths = [None, Some("gateway env present"), Some("no gateway env present"), Some("")];
    let mut cases = 0;
    for tail in tails {
        for (pending, bits, auth) in
            (0..3).flat_map(|p| (0..8).flat_map(move |b| auths.map(|a| (p, b, a))))
        {
            let (turn, off_registry, live) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
            let mut cx = CodexDiagnose {
                codex_version: None,
                min_version: String::new(),
                version_supported: None,
                transport: "stdio".into(),
                app_server_pid: None,
                live,
                registered: true,
                thread_id: None,
                active_turn_id: turn.then(|| "t".into()),
                turn_status: String::new(),
                pending_rpc_count: pending,
                pending_rpc_methods: vec![],
                protocol_errors: vec![],
                stderr_tail: vec![],
                rpc_tail: tail.iter().map(|(age, on)| frame(*age, on)).collect(),
                rollout_path: None,
                rollout_size_bytes: None,
                auth_state: auth.map(Into::into),
                registry_live_mismatch: off_registry.then(|| "m".into()),
            };
            let quiet = tail.iter().map(|(age, _)| *age).min().unwrap_or(0);
            let stalled = pending > 0 && quiet == 60_001;
            let only_stdio = matches!(tail[..], [(_, "stdio")] | [(_, "stdio"), (_, "stdio")]);
            let bad_auth = auth.filter(|a| *a != "gateway env present");
            for log in &logs {
                cases += 1;
                cx.protocol_errors.clone_from(log);
                let drops = seen(log, |e| {
                    e.transport == "shared" && e.message.starts_with("connection dropped")
                });
                let want: Vec<R> = [
                    stalled.then_some(R::CodexStalledRpc { count: pending, age_ms: quiet }),
                    drops.map(|(count, age_ms)| R::CodexSharedDropped { count, age_ms }),
                    only_stdio.then_some(R::CodexSharedNoFrames),
                    (!turn).then_some(R::CodexNoTurn),
                    bad_auth.map(|a| R::CodexAuth { state: a.into() }),
                    off_registry.then(|| R::CodexRegistryMismatch { detail: "m".into() }),
                    (!live).then_some(R::CodexNotLive),
                ]
                .into_iter()
                .flatten()
                .collect();
                assert_eq!(codex_silence_reasons(&cx, NOW), want, "{cx:?}");
            }
        }
    }
    searched(cases);
}

/// The same for opencode. A quiet stream only counts as stalled while it is connected and a turn
/// runs. Bound: up to two frames, errors and permissions, an event age on each side of the minute.
#[test]
fn opencode_gives_each_reason_exactly_when_its_facts_hold() {
    use SilenceReason as R;
    let logs = error_logs(&[("http", "500"), ("http", "404"), ("sse", "closed")]);
    let mut cases = 0;
    for tail in lists(&["http", "sse"]) {
        for (waiting, bits) in (0..3_u32).flat_map(|w| (0..4).map(move |b| (w, b))) {
            for status in ["working", "idle", ""] {
                for event in [None, Some(0), Some(60_000), Some(60_001)] {
                    let (connected, live) = (bits & 1 != 0, bits & 2 != 0);
                    let mut oc = OpenCodeDiagnose {
                        server_url: None,
                        server_pid: None,
                        server_version: None,
                        api_generation: None,
                        live,
                        owned_sessions: vec![],
                        turn_status: status.into(),
                        sse_connected: connected,
                        last_sse_event_ms: event.map(|age| NOW - age),
                        pending_permissions: (0..waiting).map(|p| p.to_string()).collect(),
                        protocol_errors: vec![],
                        stderr_tail: vec![],
                        rpc_tail: tail.iter().map(|on| frame(0, on)).collect(),
                    };
                    let stalled = (connected, status, event) == (true, "working", Some(60_001));
                    let only_http = matches!(tail[..], ["http"] | ["http", "http"]);
                    for log in &logs {
                        cases += 1;
                        oc.protocol_errors.clone_from(log);
                        let failed = seen(log, |e| e.transport == "http");
                        let want: Vec<R> = [
                            (!connected).then_some(R::OpencodeSseDown),
                            stalled.then_some(R::OpencodeSseStalled { age_ms: 60_001 }),
                            only_http.then_some(R::OpencodeSseNoFrames),
                            failed.map(|(count, age_ms)| R::OpencodeHttpErrors {
                                count,
                                age_ms,
                                message: log
                                    .iter()
                                    .find(|e| NOW - e.ts_ms == age_ms)
                                    .map(|e| e.message.clone())
                                    .unwrap(),
                            }),
                            (waiting > 0)
                                .then_some(R::OpencodeAwaitingPermission { count: waiting }),
                            (status != "working").then_some(R::OpencodeIdle),
                            (!live).then_some(R::OpencodeNotLive),
                        ]
                        .into_iter()
                        .flatten()
                        .collect();
                        assert_eq!(opencode_silence_reasons(&oc, NOW), want, "{oc:?}");
                    }
                }
            }
        }
    }
    searched(cases);
}
