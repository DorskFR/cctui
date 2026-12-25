use super::*;
use crate::app::state::{ConversationLine, LineKind};
use crate::testsupport::session;

/// Prints the count and shows the first mismatches.
fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

struct Told(Vec<(&'static str, &'static str)>);

impl Env for Told {
    fn var(&self, key: &str) -> Option<String> {
        self.0.iter().find(|(name, _)| *name == key).map(|(_, value)| (*value).to_owned())
    }
}

/// A terminal gets the protocol it announces and one that announces nothing gets none; kitty's own
/// variable counts before the name of the program, and that before the kind. Only a real protocol
/// draws unasked. Bound: every value below of the four variables.
#[test]
fn a_terminal_gets_the_protocol_it_announces() {
    use ProtocolType::{Iterm2, Kitty, Sixel};
    let kinds = [
        ("", None),
        ("xterm-256color", None),
        ("screen-256color", None),
        ("xterm-kitty", Some(Kitty)),
        ("mlterm-sixel", Some(Sixel)),
    ];
    let programs = [
        ("", None),
        ("tmux", None),
        ("Apple_Terminal", None),
        ("ghostty", Some(Kitty)),
        ("iTerm.app", Some(Iterm2)),
        ("WezTerm", Some(Iterm2)),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    for (kind, of_kind) in kinds {
        for (program, of_program) in programs {
            for (window, wezterm) in [(false, false), (false, true), (true, false), (true, true)] {
                cases += 1;
                let mut told = vec![("TERM", kind), ("TERM_PROGRAM", program)];
                told.extend(window.then_some(("KITTY_WINDOW_ID", "1")));
                told.extend(wezterm.then_some(("WEZTERM_EXECUTABLE", "/x")));
                let kitty = window || of_kind == Some(Kitty) || of_program == Some(Kitty);
                let want = if kitty {
                    Some(Kitty)
                } else if wezterm {
                    Some(Iterm2)
                } else {
                    of_program.or(of_kind)
                };
                let got = graphics_from_env(&Told(told));
                if got != want {
                    wrong.push(format!("{kind:?} {program:?} {window} {wezterm}: {got:?}"));
                }
            }
        }
    }
    let supports = [
        (Support::Text, false),
        (Support::Halfblocks, false),
        (Support::Sixel, true),
        (Support::Kitty, true),
        (Support::Iterm2, true),
    ];
    for (support, unasked) in supports {
        cases += 1;
        if support.is_graphics() != unasked {
            wrong.push(format!("{} draws unasked", support.label()));
        }
    }
    settle(cases, &wrong);
}

/// A pasted picture gets the first free number of its own kind. Bound: every choice of the first
/// six numbers taken, under two kinds, beside names that only look alike.
#[test]
fn a_pasted_picture_takes_the_first_free_name() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for (kind, ending, other) in [("image/png", "png", "jpg"), ("image/jpeg", "jpg", "png")] {
        for taken in 0..64_u32 {
            cases += 1;
            let mut names: Vec<String> = (1..=6)
                .filter(|n| (taken >> (n - 1)) & 1 == 1)
                .map(|n| format!("clipboard-{n}.{ending}"))
                .collect();
            names.reverse();
            names.extend([
                format!("clipboard-{}.{other}", taken.trailing_ones() + 1),
                format!("clipboard-0{}.{ending}", taken.trailing_ones() + 1),
                format!("x-clipboard-1.{ending}"),
            ]);
            let got = clipboard_name(&names, kind);
            if got != format!("clipboard-{}.{ending}", taken.trailing_ones() + 1) {
                wrong.push(format!("{names:?}: {got}"));
            }
        }
    }
    settle(cases, &wrong);
}

/// The key opens the first picture of the line under the cursor, from the session that holds it,
/// and says so when there is none. Bound: 5 lines, with the cursor on each, behind them and nowhere.
#[test]
fn the_key_opens_the_picture_under_the_cursor() {
    type Opened = Option<(&'static str, &'static str)>;
    let lines: [(&[&str], Opened); 5] = [
        (&[], None),
        (&["img-1"], Some(("s-a", "img-1"))),
        (&["img-2", "img-3"], Some(("s-a", "img-2"))),
        (&["s_b-1/img-4"], Some(("s_b-1", "img-4"))),
        (&["s-c/5", "img-6"], Some(("s-c", "5"))),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    for cursor in (0..=lines.len()).map(Some).chain([None]) {
        cases += 1;
        let mut app = App::new();
        app.sessions = vec![session("s-a", "alpha", "active", "working")];
        app.update_aggregates();
        crate::app::conversation::open(&mut app, "s-a".to_owned());
        for (seq, (ids, _)) in (1..).zip(lines) {
            let mut line = ConversationLine::new(LineKind::Image, "", 0);
            line.image_ids = ids.iter().map(|id| (*id).to_owned()).collect();
            app.conversation_mut("s-a").push_live(Some(seq), line);
        }
        app.line_cursor = cursor;
        let effects = reduce_images(&mut app, ImagesAction::OpenUnderCursor);
        let got = match &effects[..] {
            [Effect::FetchSessionImage { session_id, image_id }] => {
                Some((session_id.as_str(), image_id.as_str()))
            }
            _ => None,
        };
        let want = cursor.and_then(|at| lines.get(at)).and_then(|line| line.1);
        if got != want || app.toasts.latest().is_some() != want.is_none() {
            wrong.push(format!("{cursor:?}: {got:?}, not {want:?}"));
        }
    }
    for (text, want) in [("", "[image]"), (" \n", "[image]"), ("[image: é]", "[image: é]")] {
        cases += 1;
        let got = line_placeholder(&ConversationLine::new(LineKind::Image, text, 0));
        if got != want {
            wrong.push(format!("{text:?}: {got:?}"));
        }
    }
    settle(cases, &wrong);
}
