use super::*;
use crate::testsupport::session;

const START: i64 = 1_000_000;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn step(step: i64, title: &str) -> GuardStepState {
    GuardStepState { step, title: title.to_owned(), ..GuardStepState::default() }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    Asked,
    Tick,
    Socket(bool),
}

/// Whether the event at `at` sends a request, judged on all before it. A request asked for goes
/// out unless one went out less than 2 s before. A tick asks when the last one is 15 s old, 5 s
/// while the socket is down, 2 s when one asked for was held back since.
fn sends(history: &[(i64, Event)], at: usize) -> bool {
    let (now, event) = history[at];
    let last = (0..at).rev().find(|before| sends(history, *before));
    let held = last.is_some_and(|i| history[i + 1..at].iter().any(|e| e.1 == Event::Asked));
    let up = history[..at].iter().rev().find_map(|(_, e)| match e {
        Event::Socket(up) => Some(*up),
        _ => None,
    });
    let wait = match event {
        Event::Asked => 2_000,
        Event::Tick if held => 2_000,
        Event::Tick if up == Some(true) => 15_000,
        Event::Tick => 5_000,
        Event::Socket(_) => return false,
    };
    last.is_none_or(|last| now - history[last].0 >= wait)
}

/// The list is asked for again as the rule above says, and every request is counted as sent or
/// held back. Bound: every history of four events, 1 ms, 1.999 s, 3 s or 11.999 s apart, which meets
/// 2, 5 and 15 s from both sides.
#[test]
fn the_list_is_asked_for_at_most_every_two_seconds() {
    let gaps = [1, 1_999, 3_000, 11_999];
    let events = [Event::Asked, Event::Tick, Event::Socket(true), Event::Socket(false)];
    let options = gaps.len() * events.len();
    let mut app = App::new();
    for code in 0..options.pow(4) {
        let mut now = START;
        let history = [0, 1, 2, 3].map(|place| {
            let pick = code / options.pow(place) % options;
            now += gaps[pick / events.len()];
            (now, events[pick % events.len()])
        });
        (app.refresh, app.last_refresh_ms) = (RefreshCounters::default(), 0);
        app.ws_healthy = false;
        let mut sent = 0;
        for (at, (now, event)) in history.iter().enumerate() {
            app.clock_ms = *now;
            let effects = match event {
                Event::Asked => refresh(&mut app),
                Event::Tick => poll_if_due(&mut app),
                Event::Socket(up) => {
                    reduce_session_live(&mut app, SessionLiveAction::WsHealth(*up))
                }
            };
            let want = sends(&history, at);
            assert_eq!(matches!(effects[..], [Effect::RefreshSessions]), want, "{history:?} {at}");
            assert_eq!(effects.len(), usize::from(want));
            sent += u64::from(want);
        }
        assert_eq!(app.refresh.sent, sent, "{history:?}");
        assert_eq!(app.refresh.requested, sent + app.refresh.suppressed, "{history:?}");
    }
    searched(options.pow(4));
}

/// The step shown is the newest known: the last pushed one, or the answer to a read that no push
/// overtook. An empty answer changes nothing, and another session's step is never shown. Bound:
/// every history of up to six events out of a push, a read sent, its answer and its empty answer.
/// Assumed: reads are answered in the order they were sent.
#[test]
fn a_push_wins_over_a_read_that_was_already_out() {
    let mut cases = 0;
    let mut app = App::new();
    for code in 0..4_usize.pow(6) {
        let history = [0, 1, 2, 3, 4, 5].map(|at| code / 4_usize.pow(at) % 4);
        // Push, read, answer, empty answer: no answer without a read.
        let unasked = |at: usize| {
            let count = |of: &[usize]| history[..=at].iter().filter(|e| of.contains(e)).count();
            count(&[2, 3]) > count(&[1])
        };
        if (0..6).any(unasked) {
            continue;
        }
        cases += 1;
        app.guard_steps.clear();
        app.guard_step_frames.clear();
        let mut reads = std::collections::VecDeque::new();
        let mut want = None;
        for (at, event) in history.iter().enumerate() {
            let number = i64::try_from(at).unwrap();
            let session_id = "s-a".to_owned();
            match event {
                0 => {
                    let state = step(number, "");
                    want = Some(format!("step {at}"));
                    let action = SessionLiveAction::GuardStep { session_id, state };
                    reduce_session_live(&mut app, action);
                }
                1 => {
                    let Effect::FetchGuardStep { frames, .. } = fetch_guard_step(&app, "s-a")
                    else {
                        panic!("opening reads the guard step");
                    };
                    reads.push_back((at, frames));
                }
                _ => {
                    let (sent, frames) = reads.pop_front().unwrap();
                    let state = (*event == 2).then(|| step(number, ""));
                    if state.is_some() && !history[sent..at].contains(&0) {
                        want = Some(format!("step {at}"));
                    }
                    let action = SessionLiveAction::GuardStepRead { session_id, frames, state };
                    reduce_session_live(&mut app, action);
                }
            }
            assert_eq!(guard_step_badge(&app, "s-a"), want, "{history:?} at {at}");
            assert_eq!(guard_step_badge(&app, "s-b"), None);
        }
    }
    searched(cases);
}

/// A step shows its number and its title if it has a real one; below 0 the guard is gone. A
/// machine shows the last tier reported for it. An ended session's row is done and dead. Bound:
/// numbers around 0, titles empty, blank, unknown and real; every tier after every other.
#[test]
fn what_a_row_and_the_header_say() {
    let mut app = App::new();
    app.sessions = vec![session("s-a", "a", "active", "blocked")];
    for number in [-2, -1, 0, 1, 12] {
        for (title, shown) in [("", ""), ("  ", ""), ("unknown", ""), (" Plan ", ": Plan")] {
            for (tools, note) in [
                (None, ""),
                (Some(ToolRules::Binds), ""),
                (Some(ToolRules::Watches), " (only watched)"),
                (Some(ToolRules::Unchecked), " (tools unchecked)"),
                (Some(ToolRules::Unknown), " (tools not known)"),
            ] {
                let state = GuardStepState { tools, ..step(number, title) };
                app.guard_steps.insert("s-a".to_owned(), state);
                let want = if number < 0 {
                    "guard exited".to_owned()
                } else {
                    format!("step {number}{shown}{note}")
                };
                assert_eq!(guard_step_badge(&app, "s-a"), Some(want));
            }
        }
    }
    let tiers = [
        (MachineLiveness::Online, "▪"),
        (MachineLiveness::Stale, "▫"),
        (MachineLiveness::Offline, "✗"),
    ];
    for (first, second) in tiers.iter().flat_map(|a| tiers.iter().map(move |b| (a, b))) {
        for (liveness, _) in [first, second] {
            let machine_id = "m".to_owned();
            let action = SessionLiveAction::MachineLiveness { machine_id, liveness: *liveness };
            assert!(reduce_session_live(&mut app, action).is_empty());
        }
        assert_eq!(machine_dot(&app, "m").map(machine_glyph), Some(second.1));
        assert_eq!(machine_dot(&app, "other"), None);
    }
    let row = &mut app.sessions[0];
    row.activity_detail = Some("d".to_owned());
    row.attention = Some(cctui_proto::models::Attention::NeedsInput);
    mark_row_ended(row);
    assert_eq!((row.bucket, row.liveness), (cctui_proto::classifier::Bucket::Done, Liveness::Dead));
    assert!(row.attention.is_none() && row.activity_detail.is_none());
    searched(20 + 9 + 1);
}
