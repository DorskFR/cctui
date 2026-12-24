use super::*;
use crate::testsupport::session;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// What happens to the pane, in the order of the numbers below.
const EVENTS: usize = 8;
const TOGGLE: usize = 0;
const CLOSE: usize = 1;
const OWN: usize = 2;
const OTHERS: usize = 3;
const BROKEN: usize = 4;
const UP: usize = 5;
const DOWN: usize = 6;
const SOCKET: usize = 7;

/// Whether the pane is open after `history`, and the place of the event that opened it.
fn opened(history: &[usize]) -> Option<usize> {
    let (last, before) = history.split_last()?;
    match (*last, opened(before)) {
        (TOGGLE, None) => Some(before.len()),
        (TOGGLE | CLOSE, _) => None,
        (_, open) => open,
    }
}

/// The rows scrolled back and the rows of history there are after `history`, which starts where
/// the screen was last empty. Each own chunk is twenty lines on a screen of forty. Scrolling
/// stops at both ends; what comes in while scrolled back leaves the same lines in view.
fn scrolled(history: &[usize]) -> (usize, usize) {
    let mut chunks = 0_usize;
    history.iter().fold((0, 0), |(back, rows), event| match *event {
        UP => (rows.min(back + 2), rows),
        DOWN => (back.saturating_sub(1), rows),
        OWN => {
            chunks += 1;
            let now = (chunks * 20).saturating_sub(39);
            (if back > 0 { back + now - rows } else { 0 }, now)
        }
        _ => (back, rows),
    })
}

/// The relay is started once when the pane opens and stopped once when it closes. An open pane
/// counts and shows its own chunks since it opened, and says how far it is scrolled back; a new
/// socket clears the screen and the scroll, not the counts; other sessions' chunks change nothing.
/// Bound: every history of five events that starts with an open pane.
#[test]
fn a_pane_shows_its_own_stream_and_stops_its_relay_once() {
    use base64::Engine as _;
    let mut app = App::new();
    app.sessions = vec![session("s-a", "a", "active", "working")];
    for code in 0..EVENTS.pow(4) {
        let events = [0, 1, 2, 3].map(|at| code / EVENTS.pow(at) % EVENTS);
        let history = [TOGGLE, events[0], events[1], events[2], events[3]];
        app.terminal = None;
        app.router.reset(View::Conversation);
        for (at, event) in history.iter().enumerate() {
            let letter = ["a", "b", "c", "d", "e"][at];
            let chunk =
                |id: &str, data: String| TerminalAction::Chunk { session_id: id.to_owned(), data };
            let text = base64::engine::general_purpose::STANDARD
                .encode(letter.to_owned() + &"\r\n".repeat(20));
            let effects = match *event {
                TOGGLE => reduce_terminal(&mut app, TerminalAction::Toggle),
                CLOSE => reduce_terminal(&mut app, TerminalAction::Close),
                OWN => reduce_terminal(&mut app, chunk("s-a", text)),
                OTHERS => reduce_terminal(&mut app, chunk("s-b", text)),
                BROKEN => reduce_terminal(&mut app, chunk("s-a", "no base64!".to_owned())),
                UP => reduce_terminal(&mut app, TerminalAction::Scroll(2)),
                DOWN => reduce_terminal(&mut app, TerminalAction::Scroll(-1)),
                _ => {
                    reconnect(&mut app);
                    vec![]
                }
            };
            let (before, now) = (opened(&history[..at]), opened(&history[..=at]));
            let told: Vec<bool> = effects
                .iter()
                .map(|e| match e {
                    Effect::WatchTerminal { session_id, watch } if session_id == "s-a" => *watch,
                    _ => panic!("only the relay is told"),
                })
                .collect();
            let changed = before.is_some() != now.is_some();
            assert_eq!(told, if changed { vec![now.is_some()] } else { vec![] }, "{history:?}");
            let view = if now.is_some() { View::Terminal } else { View::Conversation };
            assert_eq!(app.view(), view, "{history:?}");
            assert_eq!(app.terminal.is_some(), now.is_some(), "{history:?}");
        }
        let (Some(pane), Some(open)) = (&app.terminal, opened(&history)) else { continue };
        let count = |event| history[open..].iter().filter(|e| **e == event).count() as u64;
        assert_eq!((pane.chunks, pane.undecodable), (count(OWN), count(BROKEN)), "{history:?}");
        let socket = history.iter().rposition(|e| *e == SOCKET).unwrap_or(0).max(open);
        let (back, rows) = scrolled(&history[socket..]);
        assert_eq!(pane.scrollback, back, "{history:?}");
        // The top row shows a letter when a chunk starts there.
        let chunks: Vec<_> = (socket..5).filter(|at| history[*at] == OWN).collect();
        let top = rows - back;
        let letter = chunks.get(top / 20).filter(|_| top % 20 == 0);
        let want = letter.map_or("", |at| ["a", "b", "c", "d", "e"][*at]);
        assert_eq!(pane.screen().rows(0, REMOTE_COLS).next().as_deref(), Some(want), "{history:?}");
        assert_eq!(pane.header().contains("undecodable"), count(BROKEN) > 0);
    }
    searched(EVENTS.pow(4));
}

/// Scrolling stays between the live screen and the oldest row there is, 1000 at most. The header
/// names what is clipped, scrolled back and unreadable, and nothing that is not. Bound: jumps
/// around both ends, one after the other, with no history, one row, 999 and more than is kept;
/// panes one column around the remote width; counts of 0 and 1.
#[test]
fn the_header_says_what_you_do_not_see() {
    use base64::Engine as _;
    let jumps = [i32::MIN, -1_000, -1, 0, 1, 999, 1_000, i32::MAX];
    let mut cases = 0;
    for rows in [0, 1, 999, 1_200] {
        let lines = "\r\n".repeat(39 + rows);
        let lines = base64::engine::general_purpose::STANDARD.encode(lines);
        let mut pane = TerminalPane::new("s".to_owned());
        assert!(pane.feed(&lines));
        let kept = i64::try_from(rows.min(1_000)).unwrap();
        for (a, b) in jumps.iter().flat_map(|a| jumps.map(|b| (*a, b))) {
            cases += 1;
            pane.scroll_by(i32::MIN);
            pane.scroll_by(a);
            pane.scroll_by(b);
            let to = |at: i64, by: i32| (at + i64::from(by)).clamp(0, kept);
            let back = i64::try_from(pane.scrollback).unwrap();
            assert_eq!(back, to(to(0, a), b), "{a} {b} in {rows}");
        }
    }
    for (cols, clipped) in [(119, " · 1 cols clipped"), (120, ""), (121, "")] {
        for (back, scrolled) in [(0, ""), (1, " · 1 rows back")] {
            for (broken, unread) in [(0, ""), (1, " · 1 undecodable")] {
                cases += 1;
                let mut pane = TerminalPane::new("s".to_owned());
                (pane.view, pane.scrollback, pane.undecodable) = ((cols, 9), back, broken);
                let head = format!("remote 120x40 · view {cols}x9 · 0 chunks");
                assert_eq!(pane.header(), format!("{head}{clipped}{scrolled}{unread}"));
            }
        }
    }
    searched(cases);
}
