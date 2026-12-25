use super::*;
use crate::testsupport::session;

/// Prints the count and shows the first mismatches.
fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The sessions of the list: this one, two with a name, one without, one put away.
fn app() -> App {
    let named = |id: &str, name: &str, status: &str| {
        let mut item = session(id, "alpha", status, "working");
        item.name = Some(name.to_owned());
        item
    };
    let mut app = App::new();
    app.sessions = vec![
        named("s-a", "beta here", "active"),
        named("s-b", "Beta", "active"),
        named("s-é", " beta (日本) ", "inactive"),
        session("s-d", "beta", "queued", "working"),
        named("s-e", "beta old", "archived"),
    ];
    for item in &mut app.sessions {
        item.machine_name = Some("orion".to_owned());
    }
    app.update_aggregates();
    crate::app::conversation::open(&mut app, "s-a".to_owned());
    app.drafts.composer_session = Some("s-a".to_owned());
    app
}

/// A list opens for a `#` that no digit, `_`, `#` or letter precedes (one of a script without
/// blanks between words may), with no blank up to the caret, and holds the other open sessions that match, in list order. Taking one replaces the `#`
/// and what was typed after it by the session's token and a blank, leaves the rest alone and puts
/// the caret behind it. Bound: 18 texts before, 11 after the `#`, 5 behind the caret, every row.
#[test]
fn a_mention_replaces_what_was_typed() {
    let tokens = [("s-b", "#s-b (Beta) "), ("s-é", "#s-é (beta (日本)) "), ("s-d", "#s-d ")];
    let befores = [
        ("", true),
        ("look at ", true),
        ("line\n", true),
        ("日本 ", true),
        ("(", true),
        ("🦀", true),
        ("a-", true),
        ("#x ", true),
        ("a #s-b (Beta) ", true),
        ("C", false),
        ("7", false),
        ("_", false),
        ("#", false),
        ("é", false),
        ("日", true),
        ("見て", true),
        ("ｶﾅ", true),
        ("a.com/x", false),
    ];
    let queries: [(&str, &[usize]); 11] = [
        ("", &[0, 1, 2]),
        ("b", &[0, 1, 2]),
        ("BETA", &[0, 1, 2]),
        ("s-b", &[0]),
        ("S-É", &[1]),
        ("日", &[1]),
        ("dev/beta", &[2]),
        ("orion", &[0, 1, 2]),
        ("here", &[]),
        ("be ta", &[]),
        ("b\n", &[]),
    ];
    let mut app = app();
    let (mut cases, mut wrong) = (0, Vec::new());
    for (before, opens) in befores {
        for (query, rows) in queries {
            for after in ["", " tail", "日本", "\n#x", "#"] {
                let typed = format!("{before}#{query}");
                let text = format!("{typed}{after}");
                let want: &[usize] = if opens { rows } else { &[] };
                for steps in 0..=want.len() {
                    cases += 1;
                    app.mentions.popup = None;
                    app.set_input_text_at(&text, typed.chars().count());
                    refresh(&mut app);
                    let ids: Vec<&str> = app.mentions.popup.as_ref().map_or_else(Vec::new, |p| {
                        p.matches.iter().map(|m| m.id.as_str()).collect()
                    });
                    if ids != want.iter().map(|at| tokens[*at].0).collect::<Vec<_>>() {
                        wrong.push(format!("{text:?} offers {ids:?}"));
                        continue;
                    }
                    if want.is_empty() {
                        continue;
                    }
                    for _ in 0..steps {
                        walk(&mut app, 1);
                    }
                    accept(&mut app);
                    let head = format!("{before}{}", tokens[want[steps % want.len()]].1);
                    let got = app.message_input.lines().join("\n");
                    let caret = crate::app::drafts::caret_offset(&app);
                    if got != format!("{head}{after}") || caret != head.chars().count() {
                        wrong.push(format!("{text:?} row {steps}: {got:?} at {caret}"));
                    }
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// The row under the caret stays inside the list however often the arrows go and the list shrinks.
/// A row reads as the name, or the id, and the machine with the last part of the directory. Bound:
/// up to 7 steps either way before the list shrinks, 6 directories, 3 machines.
#[test]
fn a_row_is_always_marked_and_says_where() {
    let mut app = app();
    let (mut cases, mut wrong) = (0, Vec::new());
    for delta in [-1, 1] {
        for steps in 0..8 {
            for query in ["", "s-", "s-d"] {
                cases += 1;
                app.mentions.popup = None;
                app.set_input_text("#");
                refresh(&mut app);
                let held: i32 = (0..steps).map(|_| i32::from(walk(&mut app, delta)) * delta).sum();
                app.set_input_text(&format!("#{query}"));
                refresh(&mut app);
                let marked = app.mentions.popup.as_ref().map(|p| p.selected);
                let last = if query == "s-d" { 0 } else { 2 };
                let want = usize::try_from(held.rem_euclid(3)).unwrap_or_default().min(last);
                if marked != Some(want) {
                    wrong.push(format!("{delta}x{steps} {query:?}: {marked:?}, not {want}"));
                }
            }
        }
    }
    let directories =
        [("", ""), ("/", "/"), ("/a/b", "b"), ("/a/é日", "é日"), ("b", "b"), ("/a/b/", "b")];
    for (directory, last) in directories {
        for machine in [None, Some(""), Some("orion")] {
            cases += 1;
            let row = MentionSession {
                id: "s-x".to_owned(),
                name: Some("  ".to_owned()),
                working_dir: Some(directory.to_owned()),
                machine_name: machine.map(str::to_owned),
                ..MentionSession::default()
            };
            let parts = [machine.unwrap_or_default(), last];
            let want: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
            let got = MentionPopup::row_detail(&row);
            if got != want.join(" · ") || MentionPopup::row_label(&row) != "s-x" {
                wrong.push(format!("{directory:?} {machine:?}: {got:?}"));
            }
        }
    }
    settle(cases, &wrong);
}
