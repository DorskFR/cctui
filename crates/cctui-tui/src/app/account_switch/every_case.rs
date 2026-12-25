//! Every quota window against every model a session can run, and every short run of keys.

use super::*;
use crate::app::{Action, reduce};
use crate::testsupport::app_with_sessions;
use cctui_client::usage::UsageWindowView as View_;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_788_177_600, 0).unwrap()
}

fn entry(windows: Vec<View_>) -> AccountUsageEntry {
    AccountUsageEntry {
        provider: "anthropic".to_owned(),
        account_name: "a".to_owned(),
        windows,
        ..AccountUsageEntry::default()
    }
}

fn window(key: &str, utilization: Option<f64>, reset_in: Option<i64>) -> View_ {
    let resets_at = reset_in.map(|s| now() + chrono::Duration::seconds(s));
    View_ { key: key.to_owned(), utilization, resets_at, ..View_::default() }
}

/// An account is judged by the windows that count for the session's model: a weekly window of
/// another model does not, while the model is unknown every one does, as where the server refuses
/// and elects. Every set of these windows for every model.
#[test]
fn a_window_of_another_model_does_not_count() {
    let keys =
        ["session", "weekly_all", "usd_5h", "weekly_model:fable", "weekly_model:claude-opus-4-8"];
    let models = [
        (None, [true, true]),
        (Some(""), [true, true]),
        (Some("claude-fable-5"), [true, false]),
        (Some("fable"), [true, false]),
        (Some("claude-opus-4-8-1m"), [false, true]),
        (Some("claude-sonnet-5"), [false, false]),
        (Some("gpt-5.4-codex"), [false, false]),
    ];
    let mut cases = 0;
    for (model, scoped) in models {
        for set in 0..32_usize {
            cases += 1;
            let there = (0..5).filter(|i| set >> i & 1 == 1);
            let (all, counted): (Vec<_>, Vec<_>) = there
                .map(|i| {
                    let reset = 60 * i64::try_from(i).unwrap();
                    let counts = i < 3 || scoped[i - 3];
                    (window(keys[i], Some(reset as f64), Some(reset)), counts.then_some(reset))
                })
                .unzip();
            let got = credential(entry(all), model, now());
            let got: Vec<_> = got.windows.iter().map(|w| (w.pct, w.resets_in_secs)).collect();
            let want: Vec<_> = counted.into_iter().flatten().map(|r| (r as f64, Some(r))).collect();
            assert_eq!(got, want, "{model:?} {set:b}");
        }
    }
    let unread = credential(entry(vec![window("session", None, None)]), None, now());
    assert_eq!(unread.windows, [Window { pct: 0.0, resets_in_secs: None }]);
    searched(cases + 1);
}

/// An account whose only spent window is another model's is still the one to switch to.
#[test]
fn a_spent_week_of_another_model_does_not_hide_an_account() {
    let spent = entry(vec![
        window("session", Some(5.0), Some(60)),
        window("weekly_model:fable", Some(100.0), Some(9_000)),
    ]);
    let binding = Binding {
        family: "anthropic".to_owned(),
        account_id: "me".to_owned(),
        account_name: "me".to_owned(),
    };
    for (model, limited) in [("claude-opus-4-8", false), ("claude-fable-5", true)] {
        let credentials = [credential(spent.clone(), Some(model), now())];
        let rows = switch_options(&binding, &credentials, LIMITED_PCT);
        assert_eq!(rows[0].limited, limited, "{model}");
    }
}

/// The focus stays on a listed account; a switch is asked for once, only for another account than
/// the current one, in the shown family; an answer closes the picker, a refusal keeps it with its
/// reason. Every run of 5 of these steps after the lists have loaded.
#[test]
fn a_switch_is_asked_for_once_and_only_to_another_account() {
    let named = |family: &str, id: &str| Binding {
        family: family.to_owned(),
        account_id: id.to_owned(),
        account_name: id.to_owned(),
    };
    let held = |id: &str, provider: &str| Credential {
        account_id: id.to_owned(),
        account_name: id.to_owned(),
        provider: provider.to_owned(),
        windows: vec![],
    };
    let steps: [fn() -> AccountSwitchAction; 6] = [
        || AccountSwitchAction::SelectNext,
        || AccountSwitchAction::SelectPrev,
        || AccountSwitchAction::NextBinding,
        || AccountSwitchAction::Commit,
        || AccountSwitchAction::SwitchFailed("no".to_owned()),
        || AccountSwitchAction::Close,
    ];
    // Each family's rows, the current account first.
    let rows = [vec!["a1", "a2", "a3"], vec!["o1"]];
    let n = steps.len();
    let mut app = app_with_sessions();
    for code in 0..n.pow(5) {
        close(&mut app);
        let _ = reduce(&mut app, Action::AccountSwitch(AccountSwitchAction::Open));
        let loaded = AccountSwitchAction::Loaded {
            bindings: vec![named("anthropic", "a1"), named("openai", "o1")],
            credentials: vec![
                held("a3", "anthropic"),
                held("o1", "openai"),
                held("a1", "anthropic"),
                held("a2", "anthropic"),
            ],
        };
        let _ = reduce(&mut app, Action::AccountSwitch(loaded));
        let (mut family, mut focus, mut asked, mut open) = (0, 1, false, true);
        for i in 0..5 {
            let step = code / n.pow(i) % n;
            let effects = reduce(&mut app, Action::AccountSwitch(steps[step]()));
            let shown = rows[family].len();
            let asks = open && step == 3 && !asked && focus != 0;
            match step {
                0 => focus = (focus + 1) % shown,
                1 => focus = (focus + shown - 1) % shown,
                2 => (family, focus) = (1 - family, family),
                4 => asked = false,
                5 => open = false,
                _ => asked |= asks,
            }
            match &effects[..] {
                [] => assert!(!asks, "{code}, step {i}"),
                [Effect::SwitchSessionAccount { account, family: of, .. }] => {
                    let of_shown = ["anthropic", "openai"][family];
                    assert!(asks && account == rows[family][focus] && of == of_shown, "{code} {i}");
                }
                _ => panic!("{code}, step {i}: {} effects", effects.len()),
            }
            assert_eq!(app.account_switch.is_some(), open, "{code}, step {i}");
            assert_eq!(app.view() == View::AccountSwitch, open, "{code}, step {i}");
            let Some(p) = app.account_switch.as_ref() else { break };
            assert_eq!(
                (p.binding_ix, p.focused, p.switching),
                (family, focus, asked),
                "{code} {i}"
            );
            assert_eq!(p.options[focus].account_id, rows[family][focus], "{code}, step {i}");
        }
    }
    searched(n.pow(5));
}
