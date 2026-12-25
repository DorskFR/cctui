use super::*;
use crate::app::harness_mode::HarnessMode;
use crate::testsupport::session;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The first word is the verb, spelled exactly; blanks around and between words do not count.
/// `attach` needs a path and takes the rest as one; `harness` takes none or one of three modes; the
/// others take nothing. Everything else is refused with a word on why. Bound: every verb, short
/// form and near miss with every tail below, in three spacings. Not covered: a path with two
/// blanks in a row, which come out as one.
#[test]
fn a_line_is_a_verb_and_what_it_takes() {
    let tails = ["", "x", "x y", "bg", "oneshot", "sdk", "SDK", "sdk x", "~/a b.txt"];
    let mode = |tail: &str| match tail {
        "bg" => Some(HarnessMode::Bg),
        "oneshot" => Some(HarnessMode::Oneshot),
        "sdk" => Some(HarnessMode::Sdk),
        _ => None,
    };
    let verbs =
        ["attach", "a", "fork", "resume", "detach", "harness", "h", "Fork", "forks", "f", ":fork"];
    for verb in verbs {
        for tail in tails {
            let bare = tail.is_empty();
            let want = match verb {
                "attach" | "a" if !bare => Ok(Command::Attach { path: tail.into() }),
                "fork" if bare => Ok(Command::Fork),
                "resume" if bare => Ok(Command::Resume),
                "detach" if bare => Ok(Command::Detach),
                "harness" | "h" if bare => Ok(Command::Harness(None)),
                "harness" | "h" if mode(tail).is_some() => Ok(Command::Harness(mode(tail))),
                "harness" | "h" if !tail.contains(' ') => {
                    Err(format!("`{tail}` is not bg, oneshot or sdk"))
                }
                "harness" | "h" => Err("usage: :harness [bg|oneshot|sdk]".to_owned()),
                "attach" | "a" => Err("usage: :attach <path>".to_owned()),
                "fork" | "resume" | "detach" => Err(format!("usage: :{verb}")),
                _ => Err(format!("`{verb}` is not a command")),
            };
            for line in
                [format!("{verb} {tail}"), format!("  {verb}\t{tail} "), format!("{verb}   {tail}")]
            {
                assert_eq!(parse(&line), want, "{line:?}");
            }
        }
    }
    for blank in ["", "  ", "\t\n"] {
        assert_eq!(parse(blank), Err("type a command".to_owned()));
    }
    searched(verbs.len() * tails.len() * 3 + 3);
}

/// A command does one thing to the selected session, or says why not. Without a session only the
/// harness mode can be set. Bound: every command with no session, a running one, an ended one, a
/// child and a detached child.
#[test]
fn a_command_acts_on_the_selected_session() {
    let kinds = ["none", "running", "ended", "child", "detached"];
    let lines = ["fork", "resume", "detach", "attach /x", "harness sdk", "harness", "nope"];
    for kind in kinds {
        for line in lines {
            let mut app = App::new();
            if kind != "none" {
                let mut s = session("s-a", "a", "active", "working");
                s.end_reason =
                    (kind == "ended").then_some(cctui_proto::models::SessionEndReason::Killed);
                s.parent_id = matches!(kind, "child" | "detached").then(|| "s-p".to_owned());
                if kind == "detached" {
                    s.metadata["relation"] = "detached".into();
                }
                app.sessions = vec![s];
            }
            let effects = run(&mut app, line);
            let did = match &effects[..] {
                [] => "nothing",
                [Effect::Fork { session_id, .. }] if session_id == "s-a" => "fork",
                [Effect::Resume { session_id }] if session_id == "s-a" => "resume",
                [Effect::DetachSession { session_id }] if session_id == "s-a" => "detach",
                [Effect::ReadAttachment { session_id, path }]
                    if session_id == "s-a" && path == "/x" =>
                {
                    "attach"
                }
                [Effect::SaveSettings { .. }] => "save",
                _ => "something else",
            };
            let want = match (line, kind) {
                ("harness sdk", _) => "save",
                (_, "none") | ("harness" | "nope", _) => "nothing",
                ("fork", _) => "fork",
                ("resume", "ended") => "resume",
                ("detach", "child") => "detach",
                ("attach /x", _) => "attach",
                _ => "nothing",
            };
            assert_eq!(did, want, "{line} with {kind}");
            assert_eq!(app.harness_picker.is_some(), line == "harness");
            let silent = line == "harness" || line == "nope" || kind == "none";
            assert!(silent || did != "nothing" || app.toasts.latest().is_some(), "{line} {kind}");
            assert!(line != "nope" || app.toasts.latest().is_some());
        }
    }
    searched(kinds.len() * lines.len());
}
