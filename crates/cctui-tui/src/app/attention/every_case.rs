use super::*;
use crate::testsupport::session;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn card(request: usize) -> PendingPermission {
    PendingPermission {
        session_id: "s-a".to_owned(),
        request_id: request.to_string(),
        tool_name: "Bash".to_owned(),
        description: String::new(),
        input_preview: String::new(),
    }
}

/// What happens to the cards 0 and 1 of a session. The server knows of all of it; a missed event
/// fell into a gap of the socket.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    Asked {
        card: usize,
        missed: bool,
    },
    Answered {
        card: usize,
        missed: bool,
    },
    /// The client asks for the server's list.
    Fetch,
    /// The oldest list still out arrives, as it was when it was asked for.
    Listed,
    /// A fetch still out fails: the oldest, or the newest.
    Failed {
        newest: bool,
    },
    /// The client hears that the session ended; the server settles its cards later.
    Ended,
}

fn asked(history: &[Event], card: usize) -> bool {
    history.iter().any(|e| matches!(e, Event::Asked { card: c, .. } if *c == card))
}

fn answered(history: &[Event], card: usize) -> bool {
    history.iter().any(|e| matches!(e, Event::Answered { card: c, .. } if *c == card))
}

fn closes(event: &Event) -> bool {
    matches!(event, Event::Listed | Event::Failed { .. })
}

/// Whether `event` can follow `history`: a card is asked once, then answered once, a fetch is
/// answered or fails once, and a session ends once.
fn follows(history: &[Event], event: Event) -> bool {
    let fetches = history.iter().filter(|e| **e == Event::Fetch).count();
    match event {
        Event::Asked { card, .. } => !asked(history, card),
        Event::Answered { card, .. } => asked(history, card) && !answered(history, card),
        Event::Fetch => true,
        Event::Listed | Event::Failed { .. } => {
            history.iter().filter(|e| closes(e)).count() < fetches
        }
        Event::Ended => !history.contains(&Event::Ended),
    }
}

/// When the last list that arrived was asked for, and whether a fetch ever failed while another
/// was out: the client cannot know which one it was.
fn last_list(history: &[Event]) -> (Option<usize>, bool) {
    let (mut out, mut last, mut unsure) = (vec![], None, false);
    for (at, event) in history.iter().enumerate() {
        match event {
            Event::Fetch => out.push(at),
            Event::Listed => last = Some(out.remove(0)),
            Event::Failed { newest } => {
                unsure |= out.len() > 1;
                out.remove(if *newest { out.len() - 1 } else { 0 });
            }
            _ => {}
        }
    }
    (last, unsure)
}

/// The rule over a whole history: a card whose answer was heard is gone for good. The end of the
/// session takes all cards away, and a list asked for before it says nothing any more. Else the
/// last list decides, for all it could know: a card on it is shown, a card not on it only when it
/// was heard of after that list was asked for.
fn shown(history: &[Event], card: usize) -> bool {
    let end = history.iter().position(|e| *e == Event::Ended).unwrap_or(0);
    let list = last_list(history).0.filter(|list| *list >= end);
    let on_it =
        list.is_some_and(|list| asked(&history[..list], card) && !answered(&history[..list], card));
    let since = &history[list.unwrap_or(end)..];
    !history.contains(&Event::Answered { card, missed: false })
        && (on_it || since.contains(&Event::Asked { card, missed: false }))
}

fn replay(history: &[Event]) -> PermissionInbox {
    let mut inbox = PermissionInbox::default();
    for (at, event) in history.iter().enumerate() {
        match event {
            Event::Asked { card: c, missed: false } => inbox.push(card(*c)),
            Event::Answered { card: c, missed: false } => inbox.resolve("s-a", &c.to_string()),
            Event::Fetch => inbox.fetch_started(),
            Event::Listed => {
                let then = &history[..last_list(&history[..=at]).0.unwrap()];
                let pending = |c: &usize| asked(then, *c) && !answered(then, *c);
                inbox.merge_fetched([0, 1].into_iter().filter(pending).map(card).collect());
            }
            Event::Failed { .. } => inbox.fetch_failed(),
            Event::Ended => inbox.drop_session("s-a"),
            _ => {}
        }
    }
    inbox
}

/// The inbox shows what the rule above says, each card once. So a list never brings back an
/// answered card nor drops one that came while it was on its way, and once a list asked for after
/// everything has arrived, the inbox shows what is pending. After a fetch failed while another was
/// out, only this holds: no live card is missing and no answered one is back. Bound: every history of up to five
/// events about two cards, and of up to six about one where a fetch may fail and the session may
/// end. Assumed: lists arrive in the order they were asked for.
#[test]
fn a_list_neither_revives_nor_drops_a_card() {
    let mut cases = 0;
    for (cards, longest) in [(vec![0, 1], 5), (vec![0], 6)] {
        let mut events = vec![Event::Fetch, Event::Listed];
        for (card, missed) in cards.iter().flat_map(|c| [false, true].map(|m| (*c, m))) {
            events.push(Event::Asked { card, missed });
            events.push(Event::Answered { card, missed });
        }
        if cards.len() == 1 {
            events.extend([true, false].map(|newest| Event::Failed { newest }));
            events.push(Event::Ended);
        }
        let mut open: Vec<Vec<Event>> = vec![vec![]];
        while let Some(history) = open.pop() {
            for event in events.iter().filter(|e| follows(&history, **e)) {
                cases += 1;
                let mut history = history.clone();
                history.push(*event);
                // Every shorter history was judged on its own, so only the end is looked at.
                let inbox = replay(&history);
                let mut got: Vec<_> =
                    inbox.for_session("s-a").map(|p| p.request_id.clone()).collect();
                got.sort_unstable();
                let want: Vec<_> = cards.iter().filter(|c| shown(&history, **c)).collect();
                if last_list(&history).1 {
                    let heard =
                        |c: &usize| history.contains(&Event::Answered { card: *c, missed: false });
                    assert!(!cards.iter().any(|c| heard(c) && got.contains(&c.to_string())));
                    let ended = history.contains(&Event::Ended);
                    let live = want.iter().filter(|c| !ended && !answered(&history, ***c));
                    assert!(live.clone().all(|c| got.contains(&c.to_string())), "{history:?}");
                } else {
                    let want: Vec<_> = want.iter().map(ToString::to_string).collect();
                    assert_eq!(got, want, "{history:?}");
                }
                assert_eq!(inbox.has("s-a"), !got.is_empty());
                if history.len() < longest {
                    open.push(history);
                }
            }
        }
    }
    searched(cases);
}

/// Cards stay in the order they came, a repeated one keeps its place, and a session that ends
/// takes only its own. Bound: every four cards out of two for each of two sessions, then the end
/// of either session.
#[test]
fn cards_keep_their_order_and_their_session() {
    let sessions = ["s-a", "s-b"];
    for code in 0..256_usize {
        let history = [0, 1, 2, 3].map(|at| code / 4_usize.pow(at) % 4);
        for ends in [0, 1] {
            let mut inbox = PermissionInbox::default();
            for pick in history {
                let session_id = sessions[pick / 2].to_owned();
                inbox.push(PendingPermission { session_id, ..card(pick % 2) });
            }
            inbox.drop_session(sessions[ends]);
            assert_eq!(inbox.items.len(), inbox.arrived.len());
            for (at, name) in sessions.iter().enumerate() {
                let first = history.iter().find(|p| **p / 2 == at && at != ends);
                let head = inbox.head(name).map(|p| p.request_id.clone());
                assert_eq!(head, first.map(|p| (p % 2).to_string()), "{history:?}");
                let other = first.filter(|f| history.contains(&(at * 2 + 1 - **f % 2)));
                let count = usize::from(first.is_some()) + usize::from(other.is_some());
                assert_eq!(inbox.for_session(name).count(), count, "{history:?}");
            }
        }
    }
    searched(512);
}

/// The bell rings when a session starts to wait, not for those that waited at the start, and the
/// title changes with the number waiting; with notices off nothing is written. Bound: every
/// history of four changes to two sessions, each waiting or not at the start, in all three modes.
#[test]
fn a_session_is_announced_when_it_starts_to_wait() {
    let mut cases = 0;
    let mut app = App::new();
    app.sessions = vec![
        session("s-a", "one", "active", "working"),
        session("s-b", "two", "active", "working"),
    ];
    for mode in [Mode::Off, Mode::Bell, Mode::Osc] {
        for code in 0..4_usize.pow(5) {
            cases += 1;
            // Each digit: which of the two wait, one bit each.
            let waits = [0, 1, 2, 3, 4].map(|at| code / 4_usize.pow(at) % 4);
            app.config.prefs.notify = mode;
            app.watch = Watch::default();
            for (at, now) in waits.iter().enumerate() {
                for (bit, row) in app.sessions.iter_mut().enumerate() {
                    row.bucket =
                        if now >> bit & 1 == 1 { Bucket::Blocked } else { Bucket::Working };
                }
                reconcile(&mut app);
                assert_eq!(waiting_count(&app), now.count_ones() as usize);
                let before = at.checked_sub(1).map(|b| waits[b]);
                let new = before.map_or(0, |b| now & !b);
                let mut want = String::new();
                if new > 0 {
                    let name = if new & 1 == 1 { "one" } else { "two" };
                    want += &termnotify::alert_sequences(mode, &format!("{name} needs input"));
                }
                if before.is_none_or(|b| b.count_ones() != now.count_ones()) {
                    want += &termnotify::osc2(&termnotify::title_for(now.count_ones() as usize));
                }
                let want = if mode == Mode::Off { String::new() } else { want };
                assert_eq!(app.watch.take_pending(), want, "{waits:?} at {at}");
                assert_eq!(app.watch.take_pending(), "", "said once");
            }
        }
    }
    searched(cases);
}

/// The banner says the first of these that holds: how the session ended, that it needs you, that
/// it is not active, that it was quiet for four minutes, that it works, that it is idle. A session
/// is waiting for you when it has not ended and has a card or a prompt, or the server says so.
/// Bound: every combination of the facts, ages on both sides of four minutes and in the future.
#[test]
fn the_banner_says_the_loudest_thing() {
    let mut app = App::new();
    app.sessions = vec![session("s-a", "a", "active", "working")];
    app.clock_ms = 1_000_000_000;
    let ages = [None, Some(-5_000), Some(1_999), Some(239_999), Some(240_000)];
    let mut cases = 0;
    for bits in 0..16_u8 {
        let on = |b: u8| bits >> b & 1 == 1;
        for (bucket, status) in [Bucket::Working, Bucket::Blocked, Bucket::Done]
            .iter()
            .flat_map(|b| [SessionStatus::Active, SessionStatus::Inactive].map(|s| (*b, s)))
        {
            for (age, detail) in
                ages.iter().flat_map(|a| [None, Some("  "), Some(" d ")].map(|d| (*a, d)))
            {
                cases += 1;
                app.permissions = PermissionInbox::default();
                if on(0) {
                    app.permissions.push(card(0));
                }
                app.asks.clear();
                if on(1) {
                    let ask = crate::app::prompt::AskCard::new("q".to_owned(), None, None);
                    app.asks.insert("s-a".to_owned(), ask);
                }
                let row = &mut app.sessions[0];
                row.attention = on(2).then_some(Attention::NeedsInput);
                row.end_reason = on(3).then_some(SessionEndReason::Killed);
                (row.bucket, row.status) = (bucket, status);
                row.activity_detail = detail.map(Into::into);
                row.last_tool_at = age
                    .and_then(|age| chrono::DateTime::from_timestamp_millis(1_000_000_000 - age));
                let row = &app.sessions[0];
                let secs = age.map(|a: i64| a.max(0) / 1_000);
                let blocked = bucket == Bucket::Blocked;
                let detail = (detail == Some(" d ")).then(|| "d".to_owned());
                let says = [
                    (on(3), Activity::Ended(EndBadge::new(SessionEndReason::Killed, None))),
                    (on(0) || blocked, Activity::NeedsInput),
                    (status == SessionStatus::Inactive, Activity::Idle),
                    (secs == Some(240), Activity::Silent { secs: 240 }),
                    (bucket == Bucket::Working, Activity::Working { detail, age_secs: secs }),
                    (true, Activity::Idle),
                ];
                let want = says.into_iter().find(|s| s.0).map(|s| s.1);
                assert_eq!(Some(activity(&app, row)), want, "{bits:b} {bucket:?} {age:?}");
                let waits = !on(3) && (on(0) || on(1) || on(2) || blocked);
                assert_eq!(needs_input(&app, row), waits, "{bits:b} {bucket:?}");
            }
        }
    }
    searched(cases);
}

/// Each way to end has its words, its colour and, for a start that failed, the first line of its
/// detail; only a reaped session ends without a toast. Bound: all ten ways, with no detail, a
/// blank one and one of two lines.
#[test]
fn every_end_has_its_words() {
    use SessionEndReason as R;
    let ends = [
        (R::Completed, "completed", EndTone::Ok),
        (R::Killed, "killed", EndTone::Neutral),
        (R::Crashed, "crashed", EndTone::Danger),
        (R::OomKilled, "out of memory", EndTone::Danger),
        (R::DaemonLost, "daemon lost", EndTone::Warn),
        (R::MachineOffline, "machine offline", EndTone::Warn),
        (R::ReapedInactive, "reaped", EndTone::Neutral),
        (R::ResumeFailed, "resume failed", EndTone::Danger),
        (R::SpawnFailed, "failed", EndTone::Danger),
        (R::Other, "ended", EndTone::Neutral),
    ];
    for (reason, label, tone) in ends {
        for detail in [None, Some(" \nb"), Some(" a \nb")] {
            let failed = matches!(reason, R::ResumeFailed | R::SpawnFailed);
            let first = (failed && detail == Some(" a \nb")).then(|| "a".to_owned());
            let muted = reason == R::ReapedInactive;
            let badge = EndBadge::new(reason, detail);
            assert_eq!(badge, EndBadge { label, tone, muted, detail: first.clone() });

            let mut app = App::new();
            app.clock_ms = 5_000;
            app.sessions = vec![session("s-a", "a", "active", "blocked")];
            app.permissions.push(card(0));
            assert_eq!(EndBadge::of(&app.sessions[0]), None);
            end_session(&mut app, "s-a", reason, detail.map(Into::into));
            assert_eq!(EndBadge::of(&app.sessions[0]), Some(badge));
            assert_eq!(app.sessions[0].ended_at.map(|t| t.timestamp_millis()), Some(5_000));
            assert!(!app.permissions.has("s-a") && !needs_input(&app, &app.sessions[0]));
            let tail = first.map_or_else(String::new, |d| format!(" — {d}"));
            let toast = app.toasts.latest().map(|t| t.text.clone());
            assert_eq!(toast, (!muted).then(|| format!("s-a ended: {label}{tail}")));
        }
    }
    searched(30);
}
