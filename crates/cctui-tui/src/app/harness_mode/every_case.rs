use serde_json::{Value, json};

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The picker is open from the last opening on, until it is closed or a row is taken. It starts on
/// what the server is known to have and wraps at both ends. Taking or naming a mode writes that
/// one key, except when the server is known to have it already. Bound: every history of four
/// events, with settings unread, empty, broken and set to each mode.
#[test]
fn a_mode_is_written_once_and_only_when_it_is_new() {
    use HarnessModeAction::{Close, Commit, Open, SelectNext, SelectPrev, Set};
    let actions = [
        Open,
        Close,
        SelectNext,
        SelectPrev,
        Commit,
        Set(HarnessMode::Bg),
        Set(HarnessMode::Oneshot),
        Set(HarnessMode::Sdk),
    ];
    let known: [(Option<Value>, Option<usize>); 6] = [
        (None, None),
        (Some(json!({})), Some(0)),
        (Some(json!({ "harnessMode": 7 })), Some(0)),
        (Some(json!({ "harnessMode": "bg", "theme": "dark" })), Some(0)),
        (Some(json!({ "harnessMode": "oneshot" })), Some(1)),
        (Some(json!({ "harnessMode": "sdk" })), Some(2)),
    ];
    let names = ["bg", "oneshot", "sdk"];
    let mut app = App::new();
    for (blob, has) in &known {
        app.settings_blob.clone_from(blob);
        for code in 0..actions.len().pow(4) {
            let history =
                [0, 1, 2, 3].map(|at| actions[code / actions.len().pow(at) % actions.len()]);
            app.harness_picker = None;
            app.router.reset(View::SessionList);
            for (at, action) in history.iter().enumerate() {
                // The row the picker is on, if the events before leave it open.
                let row = |past: &[HarnessModeAction]| {
                    let turned = past.iter().rposition(|a| matches!(a, Open | Close | Commit))?;
                    (past[turned] == Open).then(|| {
                        let moves = past[turned..].iter().map(|a| match a {
                            SelectNext => 1,
                            SelectPrev => 2,
                            _ => 0,
                        });
                        (has.unwrap_or(0) + moves.sum::<usize>()) % 3
                    })
                };
                let taken = match action {
                    Commit => row(&history[..at]),
                    Set(mode) => MODES.iter().position(|m| m == mode),
                    _ => None,
                };
                let effects = reduce_harness_mode(&mut app, *action);
                let written = taken.filter(|t| Some(*t) != *has);
                match (&effects[..], written) {
                    ([], None) => {}
                    ([Effect::SaveSettings { patch }], Some(t)) => {
                        assert_eq!(*patch, json!({ "harnessMode": names[t] }));
                    }
                    _ => panic!("{} effects, expected {written:?}: {history:?}", effects.len()),
                }
                let now = row(&history[..=at]);
                assert_eq!(app.harness_picker.map(|p| p.focused), now, "{history:?}");
                let current = app.harness_picker.map(|p| p.current);
                assert_eq!(current, now.map(|_| MODES[has.unwrap_or(0)]));
                assert_eq!(app.view() == View::HarnessMode, now.is_some(), "{history:?}");
            }
            assert_eq!(app.settings_blob, *blob, "only the server's answer changes what is known");
        }
    }
    for (mode, name) in MODES.into_iter().zip(names) {
        assert_eq!((mode.as_str(), HarnessMode::parse(name)), (name, mode));
        assert_eq!(HarnessMode::parse(&name.to_uppercase()), HarnessMode::Bg);
        assert!(!mode.blurb().is_empty());
    }
    searched(known.len() * actions.len().pow(4) + 6);
}
