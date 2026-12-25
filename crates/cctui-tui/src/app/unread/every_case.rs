use super::*;
use crate::app::{Action, conversation, reduce};
use crate::testsupport::{session, subagent};

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    /// A message arrives in the first or the second session.
    Message(usize),
    Open,
    Leave,
    /// The server's list says one is unread in the first session.
    Listed,
    /// The clock ticks after so many milliseconds.
    Tick(i64),
}

/// What a history comes to: the first session's badge, whether something arrived in it while it
/// was open that the server was not told of, and when and how often the server was told.
#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    badge: u32,
    behind: bool,
    told: Option<i64>,
    times: usize,
}

/// The rule, last event first. Opening clears the badge and tells the server that all is read.
/// So does a tick over an open session with a badge or a new message, unless the server was told
/// less than 1.5 s before, and so does leaving it with either. A list sets the badge, a
/// message raises it while the session is not open.
fn judge(history: &[Event], start: i64) -> Seen {
    let Some((last, before)) = history.split_last() else { return Seen::default() };
    let was = judge(before, start);
    let switched = before.iter().rev().find(|e| matches!(e, Event::Open | Event::Leave));
    let open = switched == Some(&Event::Open);
    let ticks = history.iter().map(|e| if let Event::Tick(ms) = e { *ms } else { 0 });
    let now = start + ticks.sum::<i64>();
    let told = Seen { badge: 0, behind: false, told: Some(now), times: was.times + 1 };
    match last {
        Event::Message(0) if open => Seen { behind: true, ..was },
        Event::Message(0) => Seen { badge: was.badge + 1, ..was },
        Event::Open => told,
        Event::Leave if open && (was.badge > 0 || was.behind) => told,
        Event::Listed => Seen { badge: 1, ..was },
        Event::Tick(_)
            if open
                && (was.badge > 0 || was.behind)
                && was.told.is_none_or(|t| now - t >= 1_500) =>
        {
            told
        }
        _ => was,
    }
}

/// The badge counts what came while the session was not open, and the server is told exactly when
/// the rule above says so. Bound: every history of four events, ticks 1, 1499 and 1500 ms apart.
#[test]
fn a_badge_counts_what_came_while_you_were_away() {
    let events = [
        Event::Message(0),
        Event::Message(1),
        Event::Open,
        Event::Leave,
        Event::Listed,
        Event::Tick(1),
        Event::Tick(1_499),
        Event::Tick(1_500),
    ];
    let start = 1_000_000;
    let mut app = App::new();
    app.sessions =
        vec![session("s-a", "a", "active", "working"), session("s-b", "b", "active", "working")];
    app.update_aggregates();
    let cases = events.len().pow(4);
    for code in 0..cases {
        let history = [0, 1, 2, 3].map(|at| events[code / events.len().pow(at) % events.len()]);
        app.router.reset(View::SessionList);
        (app.subscribed, app.unread, app.clock_ms) = (None, Unread::default(), start);
        app.sessions.iter_mut().for_each(|s| s.unread_count = 0);
        for (at, event) in history.iter().enumerate() {
            let effects = match event {
                Event::Message(which) => {
                    stream(&mut app, ["s-a", "s-b"][*which], LineKind::Assistant);
                    vec![]
                }
                Event::Open => conversation::open(&mut app, "s-a".to_owned()),
                Event::Leave => {
                    app.router.reset(View::SessionList);
                    conversation::leave(&mut app)
                }
                Event::Listed => {
                    app.sessions[0].unread_count = 1;
                    vec![]
                }
                Event::Tick(ms) => {
                    app.clock_ms += ms;
                    tick(&mut app)
                }
            };
            let past = &history[..=at];
            let Seen { badge, times, .. } = judge(past, start);
            assert_eq!(app.sessions[0].unread_count, badge, "{past:?}");
            let others = past.iter().filter(|e| **e == Event::Message(1)).count();
            assert_eq!(total(&app), badge + u32::try_from(others).unwrap(), "{past:?}");
            let tells = effects
                .iter()
                .any(|e| matches!(e, Effect::MarkSeen { session_id } if session_id == "s-a"));
            assert_eq!(tells, times > judge(&past[..at], start).times, "{past:?}");
        }
    }
    searched(cases);
}

/// Only what an agent or another session says counts, up to 99. Bound: every kind of line in an
/// open session and in another, below, at and above the cap; a session nobody lists.
#[test]
fn only_messages_count_and_only_up_to_the_cap() {
    let category = crate::app::ToolCategory::Read;
    let kinds = [
        (LineKind::Assistant, true),
        (LineKind::Peer, true),
        (LineKind::User, false),
        (LineKind::Thinking { redacted: false }, false),
        (LineKind::Tool { category }, false),
        (LineKind::Result { error: true }, false),
        (LineKind::Context, false),
        (LineKind::Marker, false),
        (LineKind::Reset, false),
        (LineKind::Compact, false),
        (LineKind::Summary, false),
        (LineKind::System, false),
        (LineKind::Reply, false),
        (LineKind::Image, false),
    ];
    let mut app = App::new();
    app.sessions = vec![session("s-a", "a", "active", "working")];
    for (kind, counts) in kinds {
        for before in [0, 98, 99] {
            for open in [false, true] {
                app.sessions[0].unread_count = before;
                app.router.reset(if open { View::Conversation } else { View::SessionList });
                app.subscribed = open.then(|| "s-a".to_owned());
                stream(&mut app, "s-a", kind);
                stream(&mut app, "s-gone", kind);
                let want = if counts && !open { u32::min(before + 1, 99) } else { before };
                assert_eq!(app.sessions[0].unread_count, want, "{kind:?} {open}");
            }
        }
    }
    searched(kinds.len() * 6);
}

/// The unread filter keeps a row that is unread or that holds an unread child. Bound: a row and
/// one other, each unread or not, the other being no child, a child, a fork or someone else's.
/// The switch is saved each time and says so when it hides everything.
#[test]
fn the_filter_keeps_what_is_unread_and_what_holds_it() {
    let mut cases = 0;
    for (own, others) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        for link in ["none", "child", "fork", "elsewhere"] {
            cases += 1;
            let mut other = match link {
                "none" => session("s-b", "b", "active", "working"),
                "elsewhere" => subagent("s-b", "s-c", "b"),
                _ => subagent("s-b", "s-a", "b"),
            };
            if link == "fork" {
                other.metadata["relation"] = "fork".into();
            }
            let mut app = App::new();
            app.sessions = vec![session("s-a", "a", "active", "working"), other];
            app.sessions[0].unread_count = own;
            app.sessions[1].unread_count = others;
            let kept = keeps_row(&app.sessions, &app.sessions[0]);
            assert_eq!(kept, own > 0 || others > 0 && link == "child", "{own} {others} {link}");
            for on in [true, false] {
                app.toasts = crate::app::toast::Toasts::default();
                let effects = reduce(&mut app, Action::Unread(UnreadAction::ToggleOnly));
                assert_eq!(app.ui.unread_only, on);
                assert!(effects.iter().any(|e| matches!(e, Effect::SaveUiState(_))));
                assert_eq!(app.toasts.latest().is_some(), on && own + others == 0);
            }
        }
    }
    searched(cases);
}
