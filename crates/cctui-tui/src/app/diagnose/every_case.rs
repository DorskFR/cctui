//! Every short history of the panel, every reason beside its web twin, and what a row warns of.

use super::*;
use crate::app::{Action, reduce};
use crate::testsupport::{CLOCK_MS, diagnose_response, session};
use SilenceReason as R;
use serde_json::Value;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A reason, the web message that says the same, and what fills it.
type Twin = (SilenceReason, &'static str, Vec<(&'static str, String)>);

fn reasons() -> Vec<Twin> {
    let age = |ms| ("age", age_bare(ms));
    let count = |n: u32| ("count", n.to_string());
    let text = |s: &str| s.to_owned();
    vec![
        (
            R::CodexStalledRpc { count: 2, age_ms: 120_000 },
            "codex_silence_stalled_rpc",
            vec![count(2), age(120_000)],
        ),
        (
            R::CodexSharedDropped { count: 1, age_ms: 999 },
            "codex_silence_shared_dropped",
            vec![count(1), age(999)],
        ),
        (R::CodexSharedNoFrames, "codex_silence_shared_no_frames", vec![]),
        (R::CodexNoTurn, "codex_silence_no_turn", vec![]),
        (R::CodexAuth { state: text("x") }, "codex_silence_auth", vec![("state", text("x"))]),
        (
            R::CodexRegistryMismatch { detail: text("y") },
            "codex_silence_mismatch",
            vec![("detail", text("y"))],
        ),
        (R::CodexNotLive, "codex_silence_not_live", vec![]),
        (R::OpencodeSseDown, "opencode_silence_sse_down", vec![]),
        (
            R::OpencodeSseStalled { age_ms: 7_200_000 },
            "opencode_silence_sse_stalled",
            vec![age(7_200_000)],
        ),
        (R::OpencodeSseNoFrames, "opencode_silence_sse_no_frames", vec![]),
        (
            R::OpencodeHttpErrors { count: 3, age_ms: 2_000, message: text("z") },
            "opencode_silence_http_errors",
            vec![count(3), age(2_000), ("message", text("z"))],
        ),
        (
            R::OpencodeAwaitingPermission { count: 2 },
            "opencode_silence_awaiting_permission",
            vec![count(2)],
        ),
        (R::OpencodeIdle, "opencode_silence_idle", vec![]),
        (R::OpencodeNotLive, "opencode_silence_not_live", vec![]),
    ]
}

/// The panel words a reason as the web does, and files it under its own harness only.
#[test]
fn a_reason_reads_as_on_the_web() {
    let web: Value =
        serde_json::from_str(include_str!("../../../../../webui/messages/en.json")).unwrap();
    for (reason, key, fields) in reasons() {
        let mut want = web[format!("diagnose_{key}")].as_str().expect(key).to_owned();
        for (field, value) in fields {
            want = want.replace(&format!("{{{field}}}"), &value);
        }
        assert_eq!(silence_text(&reason), want, "{key}");
        let one = [reason];
        for (harness, name) in [(Harness::Codex, "codex"), (Harness::Opencode, "opencode")] {
            assert_eq!(silence_messages(&one, harness).len(), usize::from(key.starts_with(name)));
        }
    }
    searched(28);
}

/// The panel is open exactly while its view is; it asks the server once when it opens and at each
/// refresh, takes answers for its own session only, and shows the last failure until an answer or
/// a refresh. Its own key closes it, the other one turns it over. Every history of 4 steps.
#[test]
fn the_panel_shows_what_was_last_answered() {
    let own = || "s-a".to_owned();
    let steps: [fn() -> DiagnoseAction; 9] = [
        || DiagnoseAction::Open(DiagnoseMode::Facts),
        || DiagnoseAction::Open(DiagnoseMode::Info),
        || DiagnoseAction::Close,
        || DiagnoseAction::Refresh,
        || DiagnoseAction::Scroll(3),
        || DiagnoseAction::Scroll(-2),
        || DiagnoseAction::Loaded {
            session_id: "s-a".to_owned(),
            report: Box::new(diagnose_response()),
        },
        || DiagnoseAction::Failed { session_id: "s-a".to_owned(), error: "e".to_owned() },
        || DiagnoseAction::Failed { session_id: "s-b".to_owned(), error: "other".to_owned() },
    ];
    let n = steps.len();
    let mut app = App::new();
    app.sessions = vec![session("s-a", "alpha", "active", "working")];
    app.update_aggregates();
    let list = app.view();
    for code in 0..n.pow(4) {
        let _ = reduce(&mut app, Action::Diagnose(DiagnoseAction::Close));
        // Which face, an answer, a failure, waiting, how far down.
        let mut open: Option<(bool, bool, bool, bool, usize)> = None;
        for i in 0..4 {
            let step = code / n.pow(i) % n;
            let effects = reduce(&mut app, Action::Diagnose(steps[step]()));
            let asks = (step < 2 && open.is_none()) || (step == 3 && open.is_some());
            open = match (step, open) {
                (0 | 1, None) => Some((step == 1, false, false, true, 0)),
                (0 | 1, Some(p)) if p.0 == (step == 1) => None,
                (0 | 1, Some(p)) => Some((step == 1, p.1, p.2, p.3, 0)),
                (2, _) | (_, None) => None,
                (3, Some(p)) => Some((p.0, p.1, false, true, p.4)),
                (4, Some(p)) => Some((p.0, p.1, p.2, p.3, p.4 + 3)),
                (5, Some(p)) => Some((p.0, p.1, p.2, p.3, p.4.saturating_sub(2))),
                (6, Some(p)) => Some((p.0, true, false, false, p.4)),
                (7, Some(p)) => Some((p.0, p.1, true, false, p.4)),
                (_, held) => held,
            };
            let asked = matches!(&effects[..], [Effect::FetchDiagnose { session_id }] if *session_id == own());
            assert_eq!((asked, effects.len()), (asks, usize::from(asks)), "{code}, step {i}");
            let got = app.diagnose.as_ref().map(|p| {
                let failed = p.error.as_deref() == Some("e");
                assert!(failed || p.error.is_none());
                (p.mode == DiagnoseMode::Info, p.report.is_some(), failed, p.loading, p.scroll)
            });
            assert_eq!(got, open, "{code}, step {i}");
            assert_eq!(app.view(), if open.is_some() { View::Diagnose } else { list });
        }
    }
    searched(n.pow(4));
}

/// The account row warns when an account is named but nothing went through it; a time that is
/// missing is a dash, one ahead of the clock is now; an effort is only named with its model.
#[test]
fn a_row_says_what_is_known_and_warns_of_what_is_odd() {
    let mut cases = 0;
    for account in [None, Some("main")] {
        for traffic in [false, true] {
            for (at, shown) in [(None, "—"), (Some(-5_000), "0ms ago"), (Some(59_999), "59s ago")]
            {
                for (model, effort, named) in [
                    (None, Some("high"), "—"),
                    (Some("m"), None, "m"),
                    (Some("m"), Some("high"), "m (high)"),
                ] {
                    cases += 1;
                    let mut s = session("s-a", "alpha", "active", "working");
                    s.account_name = account.map(str::to_owned);
                    s.account_traffic_observed = traffic;
                    s.last_tool_at =
                        at.and_then(|ms| chrono::DateTime::from_timestamp_millis(CLOCK_MS - ms));
                    (s.model, s.effort) = (model.map(str::to_owned), effort.map(str::to_owned));
                    let rows = info_rows(&s, CLOCK_MS);
                    let row = |label: &str| rows.iter().find(|r| r.label == label).unwrap();
                    assert_eq!(row("last tool").value, shown);
                    assert_eq!(row("model").value, named);
                    assert_eq!(row("account").value, account.unwrap_or("ambient"));
                    let odd = account.is_some() && !traffic;
                    assert_eq!(row("account").tone == Tone::Warn, odd, "{account:?} {traffic}");
                    assert_eq!(row("origin").tone, Tone::Dim);
                    assert!(rows.iter().all(|r| r.tone != Tone::Error));
                }
            }
        }
    }
    searched(cases);
}
