use serde_json::json;

use super::*;

const MS: Duration = Duration::from_millis(1);

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    /// A poll so long after the one before, and whether it found the session busy.
    Poll(Duration, bool),
    Reply,
}

/// The rule over a whole history: the work is done at the first idle poll a settle time or more
/// after the start of its idle stretch, which begins at the first idle poll after the last busy
/// one and after any work was seen. The marker is asked for then, and at the idle polls after it.
fn done_at(history: &[(Event, Duration)], settle: Duration) -> Vec<usize> {
    let busy = |e: &(Event, Duration)| matches!(e.0, Event::Poll(_, true));
    let idle = |e: &(Event, Duration)| matches!(e.0, Event::Poll(_, false));
    let worked = history.iter().position(|e| busy(e) || e.0 == Event::Reply);
    let done = |at: &usize| {
        let Some(worked) = worked.filter(|w| w <= at) else { return false };
        let after_busy = history[..*at].iter().rposition(busy).map_or(0, |b| b + 1);
        let stretch = history[worked.max(after_busy)..=*at].iter().find(|e| idle(e));
        idle(&history[*at]) && stretch.is_some_and(|start| history[*at].1 >= start.1 + settle)
    };
    let Some(first) = (0..history.len()).find(done) else { return vec![] };
    (first..history.len()).filter(|at| idle(&history[*at])).collect()
}

/// A dispatched session is done once, when it worked and was then idle for the whole settle time;
/// when its marker cannot be written, the next idle poll asks for it again. It is finished from
/// the first time on, or when its verdict is written after it worked. Bound: every history of
/// five events out of a reply and polls, busy or idle, 0, 1 ms, 59,999 ms and 60 s after the one
/// before, with the marker written at once or at the second try.
#[test]
fn a_session_is_done_when_it_settled_after_work() {
    let settle = Duration::from_mins(1);
    let gaps = [Duration::ZERO, MS, Duration::from_millis(59_999), settle];
    let mut events = vec![Event::Reply];
    events.extend(gaps.iter().flat_map(|g| [Event::Poll(*g, true), Event::Poll(*g, false)]));
    let start = Instant::now();
    let mut cases = 0;
    for code in 0..events.len().pow(5) {
        for failures in [0, 1] {
            let mut tracker = DispatchDoneTracker::new("12345678-9", Path::new("/j"), settle);
            let mut at = Duration::ZERO;
            let mut history = Vec::with_capacity(5);
            let mut told = vec![];
            for place in 0..5 {
                let event = events[code / events.len().pow(place) % events.len()];
                if let Event::Poll(gap, busy) = event {
                    at += gap;
                    if tracker.observe(busy, start + at) {
                        told.push(history.len());
                        if told.len() <= failures {
                            tracker.marker_failed();
                        }
                    }
                } else {
                    tracker.note_reply();
                }
                history.push((event, at));
            }
            cases += 1;
            let mut want = done_at(&history, settle);
            want.truncate(failures + 1);
            assert_eq!(told, want, "{history:?}");
            let worked = history.iter().any(|(e, _)| !matches!(e, Event::Poll(_, false)));
            let done = !told.is_empty();
            assert_eq!((tracker.is_done(), tracker.seen_busy()), (done, worked));
            assert_eq!((tracker.finished(true), tracker.finished(false)), (worked, done));
        }
    }
    searched(cases);
}

/// The transcript grew when it is longer than at the poll before; the first poll only sets the
/// mark. Bound: every four lengths out of three.
#[test]
fn a_transcript_grew_when_it_is_longer_than_last_time() {
    for code in 0..81 {
        let lengths = [code / 27, code / 9 % 3, code / 3 % 3, code % 3].map(|n| n * 64);
        let mut tracker = DispatchDoneTracker::new("s", Path::new("/j"), MS);
        let grew = lengths.map(|n| tracker.transcript_grew(n));
        let longer = |at: usize| at > 0 && lengths[at] > lengths[at - 1];
        assert_eq!(grew, [0, 1, 2, 3].map(longer), "{lengths:?}");
    }
    searched(81);
}

/// Busy is a live turn, running or blocked; the job's own label only counts when there is no
/// tempo. A reply is an assistant message or a tool call. The folder is the first eight characters
/// of the id. The settle time is a whole number of seconds, else a minute. Bound: every pair of
/// the words, each kind of event, ids and settings short, long and broken.
#[test]
fn the_words_a_poll_is_read_by() {
    let tempos =
        [None, Some("active"), Some("blocked"), Some("idle"), Some("hibernated"), Some("")];
    let states =
        [None, Some("working"), Some("running"), Some("done"), Some("blocked"), Some("failed")];
    for (tempo, state) in tempos.iter().flat_map(|t| states.map(|s| (*t, s))) {
        let busy = matches!(tempo, Some("active" | "blocked"))
            || tempo.is_none() && matches!(state, Some("working" | "running"));
        assert_eq!(DispatchDoneTracker::is_busy(tempo, state), busy, "{tempo:?} {state:?}");
    }
    let kinds = [
        (json!({ "kind": "message", "payload": { "role": "assistant" } }), true),
        (json!({ "kind": "message", "payload": { "role": "user" } }), false),
        (json!({ "kind": "message", "payload": {} }), false),
        (json!({ "kind": "tool_use", "payload": {} }), true),
        (json!({ "kind": "status", "state": "assistant" }), false),
    ];
    for (mut event, reply) in kinds {
        event["local_id"] = "s".into();
        assert_eq!(is_reply(&serde_json::from_value(event.clone()).unwrap()), reply, "{event}");
    }
    for (id, short) in [("12345678-9", "12345678"), ("ééééééééé", "éééééééé"), ("ab", "ab")]
    {
        let tracker = DispatchDoneTracker::new(id, Path::new("/j"), MS);
        assert_eq!((tracker.session_id(), tracker.short()), (id, short));
        assert_eq!(tracker.marker_path(), Path::new("/j").join(short).join("dispatch_done"));
    }
    for (raw, secs) in [
        (None, 60),
        (Some("0"), 0),
        (Some(" 90\n"), 90),
        (Some("-1"), 60),
        (Some("1.5"), 60),
        (Some(""), 60),
    ] {
        assert_eq!(settle_from_env(raw), Duration::from_secs(secs), "{raw:?}");
    }
    searched(36 + 5 + 3 + 6);
}
