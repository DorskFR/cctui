use crossterm::event::KeyModifiers;

use super::*;
use crate::app::state::{ConversationLine, LineKind};
use crate::app::{Action, conversation};
use crate::testsupport::session;

/// Prints the count and shows the first mismatches.
fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every sequence of up to `longest` numbers below `of`.
fn sequences(of: usize, longest: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..longest {
        let to = all.len();
        for at in from..to {
            for next in 0..of {
                let mut longer: Vec<usize> = all[at].clone();
                longer.push(next);
                all.push(longer);
            }
        }
        from = to;
    }
    all
}

fn app() -> App {
    let mut app = App::new();
    app.sessions = ["s-a", "s-b"].map(|id| session(id, "alpha", "active", "working")).into();
    app.update_aggregates();
    conversation::open(&mut app, "s-a".to_owned());
    app
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    reduce(app, CmdAction::Key(KeyEvent::new(code, modifiers)));
}

/// The prompt holds what was typed and pasted, on one line, and the message being written holds
/// none of it. A key with Control or Alt is a shortcut and no letter. Bound: every sequence of up
/// to 3 of 10 keys and pastes, in both prompts.
#[test]
fn the_prompt_holds_what_was_typed() {
    let (none, control, alt) = (KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT);
    let keys = [
        (KeyCode::Char('a'), none, "a"),
        (KeyCode::Char('é'), none, "é"),
        (KeyCode::Char('日'), none, "日"),
        (KeyCode::Char(' '), none, " "),
        (KeyCode::Char('Q'), KeyModifiers::SHIFT, "Q"),
        (KeyCode::Char('@'), control | alt, "@"),
        (KeyCode::Char('w'), control, ""),
        (KeyCode::Char('x'), alt, ""),
    ];
    let mut app = app();
    let (mut cases, mut wrong) = (0, Vec::new());
    for mode in [Mode::Command, Mode::Search] {
        for sequence in sequences(keys.len() + 2, 3) {
            reduce(&mut app, CmdAction::Open(mode));
            app.set_input_text("");
            let mut want = String::new();
            for at in &sequence {
                if let Some((code, modifiers, text)) = keys.get(*at) {
                    press(&mut app, *code, *modifiers);
                    want.push_str(text);
                } else if *at == keys.len() {
                    press(&mut app, KeyCode::Backspace, none);
                    want.pop();
                } else {
                    crate::app::reduce(&mut app, Action::PasteText("p/é\nq r\r\n".to_owned()));
                    want.push_str("p/é q r");
                }
            }
            cases += 1;
            let found = mode == Mode::Search && app.find.query != want && !sequence.is_empty();
            let message = app.message_input.lines().join("\n");
            if app.cmdline.input != want || !message.is_empty() || found {
                wrong.push(format!("{sequence:?}: {:?}, not {want:?}", app.cmdline.input));
            }
        }
    }
    settle(cases, &wrong);
}

/// A line acts on exactly the path that was typed, or it does nothing and says the word that was
/// wrong. `~` is this user's home and `~bob` is not. Bound: 12 paths and 9 refused lines in 3
/// spacings.
#[test]
fn a_line_acts_on_what_was_typed() {
    let home = std::env::var("HOME").expect("HOME");
    let paths = [
        ("/x", "/x".to_owned()),
        ("x", "x".to_owned()),
        ("~", home.clone()),
        ("~/x", format!("{home}/x")),
        ("~bob/x", "~bob/x".to_owned()),
        ("~~", "~~".to_owned()),
        ("./~", "./~".to_owned()),
        ("/a~b", "/a~b".to_owned()),
        ("/a b.txt", "/a b.txt".to_owned()),
        ("/a  b.txt", "/a  b.txt".to_owned()),
        ("/日本 é.png", "/日本 é.png".to_owned()),
        ("attach", "attach".to_owned()),
    ];
    let refused = [
        ("atach /x", "atach"),
        ("ATTACH /x", "ATTACH"),
        (":attach /x", ":attach"),
        ("attachment", "attachment"),
        ("attach", ":attach <path>"),
        ("harness foo", "foo"),
        ("fork now", ":fork"),
        ("é", "é"),
        ("", "type a command"),
    ];
    let mut app = app();
    let (mut cases, mut wrong) = (0, Vec::new());
    let mut run = |line: &str| {
        reduce(&mut app, CmdAction::Open(Mode::Command));
        line.clone_into(&mut app.cmdline.input);
        let effects = reduce(&mut app, CmdAction::Commit);
        assert_eq!(app.cmdline, CmdLine::default(), "{line:?} leaves the prompt open");
        let said = app.toasts.latest().map(|t| t.text.clone()).unwrap_or_default();
        (effects, said)
    };
    for (before, after) in [("", ""), ("  ", " "), ("", "\t ")] {
        for (typed, want) in &paths {
            for verb in ["attach", "a"] {
                cases += 1;
                let line = format!("{before}{verb} {typed}{after}");
                match &run(&line).0[..] {
                    [Effect::ReadAttachment { session_id, path }]
                        if session_id == "s-a" && path == want => {}
                    [Effect::ReadAttachment { path, .. }] => {
                        wrong.push(format!("{line:?} reads {path:?}"));
                    }
                    _ => wrong.push(format!("{line:?} does something else")),
                }
            }
        }
        for (line, word) in refused {
            cases += 1;
            let (effects, said) = run(&format!("{before}{line}{after}"));
            if !effects.is_empty() || !said.contains(word) {
                wrong.push(format!("{line:?} says {said:?}"));
            }
        }
    }
    settle(cases, &wrong);
}

/// `Tab` grows a path to what all names that begin so have in common, and a directory, also one
/// behind a link, gets its slash. The verb and all else stay. Bound: 18 beginnings in a directory
/// of 7 names, after both verbs, and lines without a path.
#[cfg(unix)]
#[test]
fn tab_completes_the_path() {
    let root = tempfile::tempdir().expect("a directory");
    for name in ["one.txt", "onetwo.txt", "my file.txt", "é日.md", "é日x.md"] {
        std::fs::write(root.path().join(name), b"x").expect("a file");
    }
    std::fs::create_dir(root.path().join("sub")).expect("a directory");
    std::fs::write(root.path().join("sub/in.txt"), b"x").expect("a file");
    std::os::unix::fs::symlink(root.path().join("sub"), root.path().join("link")).expect("a link");
    let dir = root.path().display();
    let grown = [
        ("o", "one"),
        ("one", "one"),
        ("one.", "one.txt"),
        ("onet", "onetwo.txt"),
        ("onetwo.txt", "onetwo.txt"),
        ("m", "my file.txt"),
        ("my", "my file.txt"),
        ("my ", "my file.txt"),
        ("my f", "my file.txt"),
        ("my file.", "my file.txt"),
        ("é", "é日"),
        ("é日.", "é日.md"),
        ("s", "sub/"),
        ("sub/", "sub/in.txt"),
        ("l", "link/"),
        ("link/i", "link/in.txt"),
        ("", ""),
        ("zz", "zz"),
    ];
    let mut app = app();
    let (mut cases, mut wrong) = (0, Vec::new());
    let mut tab = |line: &str| {
        reduce(&mut app, CmdAction::Open(Mode::Command));
        line.clone_into(&mut app.cmdline.input);
        reduce(&mut app, CmdAction::CompletePath);
        app.cmdline.input.clone()
    };
    for verb in ["attach ", "a ", "  attach  "] {
        for (typed, want) in grown {
            cases += 1;
            let line = format!("{verb}{dir}/{typed}");
            let got = tab(&line);
            if got != format!("{verb}{dir}/{want}") {
                wrong.push(format!("{line:?}: {got:?}"));
            }
        }
    }
    for line in ["", " ", "s", "C", "attach", "fork s", "harness s", "zz"] {
        cases += 1;
        let got = tab(line);
        if got != line {
            wrong.push(format!("{line:?}: {got:?}"));
        }
    }
    settle(cases, &wrong);
}

/// `n` and `N` go through all lines that match now, each once, in order, also after rows came in
/// above or below or another conversation was opened. Bound: every choice of matching lines among
/// 5, and those 4 changes between the search and the keys.
#[test]
fn the_hit_keys_visit_the_lines_that_match_now() {
    let row = |hit: bool| {
        let text = if hit { "a Needle here" } else { "hay" };
        ConversationLine::new(LineKind::Assistant, text, 0)
    };
    let (mut cases, mut wrong) = (0, Vec::new());
    for hits in 0..32_u8 {
        for change in ["none", "above", "below", "another"] {
            let mut app = app();
            for at in 0..5_u8 {
                let hit = (hits >> at) & 1 == 1;
                let seq = Some(i64::from(at) + 10);
                app.conversation_mut("s-a").push_live(seq, row(hit));
                app.conversation_mut("s-b").push_live(seq, row(!hit));
            }
            reduce(&mut app, CmdAction::Open(Mode::Search));
            "needle".clone_into(&mut app.cmdline.input);
            reduce(&mut app, CmdAction::Commit);
            let mut open = "s-a";
            match change {
                "above" => conversation::stream(&mut app, open, Some(1), row(true)),
                "below" => conversation::stream(&mut app, open, Some(99), row(true)),
                "another" => {
                    open = "s-b";
                    conversation::open(&mut app, open.to_owned());
                }
                _ => {}
            }
            let entries = app.conversations[open].entries();
            let want: Vec<usize> =
                (0..entries.len()).filter(|at| entries[*at].line.text != "hay").collect();
            for (key, forward) in [(CmdAction::NextHit, true), (CmdAction::PrevHit, false)] {
                cases += 1;
                let mut seen: Vec<Option<usize>> = Vec::new();
                for _ in 0..want.len().max(1) {
                    reduce(&mut app, key);
                    seen.push(app.line_cursor);
                }
                let mut order: Vec<usize> = seen.iter().copied().flatten().collect();
                if !forward {
                    order.reverse();
                }
                let turn = order.iter().position(|at| want.first() == Some(at)).unwrap_or(0);
                order.rotate_left(turn);
                if order != want {
                    wrong.push(format!("{hits:05b} {change} {key:?}: {seen:?}, not {want:?}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}
