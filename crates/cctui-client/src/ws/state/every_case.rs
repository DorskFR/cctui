use tokio::sync::oneshot::error::TryRecvError;

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// What is asked for a session: its stream, its terminal, its live text, or a message to it.
fn command(kind: usize, session: &str) -> TuiCommand {
    let session_id = session.to_owned();
    match kind {
        0 => TuiCommand::Subscribe { session_id },
        1 => TuiCommand::Unsubscribe { session_id },
        2 | 3 => TuiCommand::WatchTerminal { session_id, watch: kind == 2 },
        4 | 5 => TuiCommand::WatchText { session_id, watch: kind == 4 },
        _ => TuiCommand::Message {
            session_id,
            content: String::new(),
            client_msg_id: None,
            ask_picks: None,
            turn_id: None,
            dictated: false,
            typed: false,
            followup: cctui_proto::api::auto_followup::SendFollowup::Auto,
            prompt_id: None,
        },
    }
}

/// A new socket is asked for exactly what still holds: each stream, terminal and text whose last
/// command asked for it, an unsubscribe ending all three. Streams come first, then terminals, then
/// texts, each by name. Bound: every history of four commands on two sessions.
#[test]
fn a_new_socket_is_asked_for_what_still_holds() {
    let (kinds, sessions) = (7, ["a", "b"]);
    let options = kinds * sessions.len();
    for code in 0..options.pow(4) {
        let history = [0, 1, 2, 3].map(|at| code / options.pow(at) % options);
        let mut state = SubscriptionState::new();
        for pick in history {
            state.record(&command(pick % kinds, sessions[pick / kinds]));
        }
        let holds = |asked: usize, stopped: usize, session: usize| {
            history.iter().rev().find_map(|pick| {
                let kind = (pick / kinds == session).then_some(pick % kinds)?;
                if kind == asked {
                    Some(true)
                } else {
                    (kind == stopped || kind == 1).then_some(false)
                }
            }) == Some(true)
        };
        let want: Vec<(usize, &str)> = [(0, 1), (2, 3), (4, 5)]
            .iter()
            .flat_map(|(on, off)| [0, 1].map(|s| (*on, *off, s)))
            .filter(|(on, off, s)| holds(*on, *off, *s))
            .map(|(on, _, s)| (on, sessions[s]))
            .collect();
        let replay = state.replay();
        let got: Vec<(usize, &str)> = replay
            .iter()
            .map(|c| match c {
                TuiCommand::Subscribe { session_id } => (0, session_id.as_str()),
                TuiCommand::WatchTerminal { session_id, watch: true } => (2, session_id.as_str()),
                TuiCommand::WatchText { session_id, watch: true } => (4, session_id.as_str()),
                other => panic!("{other:?} is no request to go on"),
            })
            .collect();
        assert_eq!(got, want, "{history:?}");
        assert_eq!(state.is_empty(), want.is_empty());
        for (at, session) in sessions.iter().enumerate() {
            assert_eq!(state.is_subscribed(session), holds(0, 1, at));
            assert_eq!(state.watches_terminal(session), holds(2, 3, at));
        }
    }
    searched(options.pow(4));
}

/// An ack reaches the one waiter for its message, once; a forgotten waiter and every waiter of a
/// lost socket hear that no ack will come. Bound: every history of five events on two messages.
/// Assumed: a message is sent once, as each gets an id of its own.
#[test]
fn an_ack_reaches_its_waiter_once() {
    let names = ["a", "b"];
    let mut cases = 0;
    for code in 0..7_usize.pow(5) {
        // 0 to 5: register, resolve or forget one of the two; 6: the socket is lost.
        let history = [0, 1, 2, 3, 4].map(|at| code / 7_usize.pow(at) % 7);
        if [0, 1].iter().any(|r| history.iter().filter(|e| *e == r).count() > 1) {
            continue;
        }
        cases += 1;
        let registry = AckRegistry::new();
        let mut waiters = [None, None];
        for (at, event) in history.iter().enumerate() {
            let id = names[event % 2];
            // The first event after the message was sent decides about it.
            let waiting = |m: usize| {
                let sent = history[..at].iter().position(|e| *e == m);
                sent.is_some_and(|s| !history[s..at].iter().any(|e| [m + 2, m + 4, 6].contains(e)))
            };
            match event {
                0 | 1 => waiters[*event] = Some(registry.register(id.to_owned())),
                2 | 3 => {
                    let ack = Ack {
                        session_id: at.to_string(),
                        client_msg_id: id.to_owned(),
                        ok: false,
                        error: None,
                        command_id: None,
                    };
                    assert_eq!(registry.resolve(ack), waiting(event % 2), "{history:?}");
                }
                4 | 5 => registry.forget(id),
                _ => registry.fail_all(),
            }
            let left = |m: usize| usize::from(waiting(m) && ![m + 2, m + 4, 6].contains(event));
            let new = usize::from(*event < 2);
            assert_eq!(registry.pending_count(), left(0) + left(1) + new, "{history:?}");
        }
        for (m, waiter) in waiters.iter_mut().enumerate() {
            let Some(waiter) = waiter else { continue };
            let sent = history.iter().position(|e| *e == m).unwrap();
            let end = (sent..5).find(|at| [m + 2, m + 4, 6].contains(&history[*at]));
            match (waiter.try_recv(), end) {
                (Ok(ack), Some(at)) => {
                    assert_eq!((history[at], ack.session_id), (m + 2, at.to_string()));
                    assert_eq!(ack.client_msg_id, names[m]);
                }
                (Err(TryRecvError::Closed), Some(at)) => assert_ne!(history[at], m + 2),
                (Err(TryRecvError::Empty), None) => {}
                other => panic!("{other:?} for {} in {history:?}", names[m]),
            }
        }
    }
    searched(cases);
}

/// Each retry waits twice as long, from a second up to half a minute. A quiet socket is probed
/// from the first limit on and dead from the second; the loop looks at least twice before the
/// first. Bound: retries 0 to 40 and the last, both sides of each limit, two sets of limits.
#[test]
fn a_quiet_socket_is_probed_then_dropped_then_retried() {
    for attempt in (0..=40).chain([u32::MAX]) {
        let doubled = 1_u64.checked_shl(attempt).filter(|s| *s < 30 && attempt < 64).unwrap_or(30);
        assert_eq!(backoff(attempt), Duration::from_secs(doubled), "{attempt}");
    }
    let ms = Duration::from_millis;
    let usual = Watchdog::default();
    assert_eq!((usual.probe_after, usual.dead_after), (ms(30_000), ms(75_000)));
    for (probe, dead) in [(30_000, 75_000), (10, 20)] {
        let dog = Watchdog { probe_after: ms(probe), dead_after: ms(dead) };
        for (quiet, health) in [
            (ms(0), Health::Live),
            (ms(probe - 1), Health::Live),
            (ms(probe), Health::Probe),
            (ms(dead - 1), Health::Probe),
            (ms(dead), Health::Dead),
            (Duration::MAX, Health::Dead),
        ] {
            assert_eq!(dog.check(quiet), health, "{quiet:?}");
        }
        assert_eq!(dog.tick(), ms(u64::max(probe / 2, 20)));
    }
    searched(42 + 12);
}
