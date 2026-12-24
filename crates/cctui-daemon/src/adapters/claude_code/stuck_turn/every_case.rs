//! The watchdog over every short history of polls, the ledger over every short transcript.

use super::*;

const MIN: u64 = 60;
const REPROMPT: u64 = 10 * MIN;
const END: u64 = 6 * MIN;
const CEILING: u64 = 8 * MIN;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// What one poll sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sees {
    Life,
    /// Quiet, nothing in the background.
    Idle,
    /// Quiet, a task whose end may have been lost.
    Lost,
    /// Quiet, a task known to be running.
    Running,
}

/// The rule, read off the whole history. The clock counts from the first quiet poll after the
/// last sign of life; before the re-prompt a poll without a task is one. A running task stops the
/// clock until it alone has been quiet for the ceiling. The first full `REPROMPT` re-prompts, the
/// next full `END` after that ends the session, and then nothing more comes.
fn expected(history: &[(u64, Sees)]) -> Vec<Option<StuckAction>> {
    let mut out: Vec<Option<StuckAction>> = Vec::new();
    for n in 0..history.len() {
        let asked = out.iter().position(Option::is_some);
        if out.contains(&Some(StuckAction::End)) {
            out.push(None);
            continue;
        }
        let breaks = |i: usize| match history[i].1 {
            Sees::Life => true,
            Sees::Idle => asked.is_none_or(|a| i <= a),
            Sees::Lost | Sees::Running => false,
        };
        let first = (0..=n).rev().take_while(|&i| !breaks(i)).last();
        let held = |i: usize| {
            let run = (first.unwrap_or(0)..=i).rev().take_while(|&j| history[j].1 == Sees::Running);
            run.last().is_some_and(|j| history[i].0 - history[j].0 < CEILING)
        };
        let counting = first.and_then(|first| {
            let from = (first..=n).rev().take_while(|&i| !held(i)).last()?;
            Some(history[asked.map_or(from, |a| from.max(a))].0)
        });
        let quiet = counting.map(|from| history[n].0 - from);
        out.push(match (asked, quiet) {
            (None, Some(q)) if q >= REPROMPT => Some(StuckAction::Reprompt),
            (Some(_), Some(q)) if q >= END => Some(StuckAction::End),
            _ => None,
        });
    }
    out
}

/// Every history of five polls, two, six or ten minutes apart.
#[test]
fn a_quiet_turn_is_asked_once_then_ended() {
    let sees = [Sees::Life, Sees::Idle, Sees::Lost, Sees::Running];
    let gaps = [2 * MIN, 6 * MIN, 10 * MIN];
    let options = sees.len() * gaps.len();
    let (start, wall) = (Instant::now(), SystemTime::now());
    let mut cases = 0;
    for n in 0..options.pow(5) {
        let mut at = 0;
        let history: Vec<_> = (0..5)
            .map(|i| {
                let pick = n / options.pow(i) % options;
                at += gaps[pick / sees.len()];
                (at, sees[pick % sees.len()])
            })
            .collect();
        if history[0].0 != gaps[0] {
            continue; // only the distances count
        }
        cases += 1;
        let seconds = Duration::from_secs;
        let mut dog = StuckTurnWatchdog::new("0", seconds(REPROMPT), seconds(END))
            .with_ceiling(seconds(CEILING));
        let got: Vec<_> = history
            .iter()
            .map(|&(at, sees)| {
                dog.ledger.outstanding.clear();
                let expiry = if sees == Sees::Running { Expiry::Never } else { Expiry::Unknown };
                if sees != Sees::Idle {
                    dog.ledger.outstanding.insert(String::new(), BgTask { output: None, expiry });
                }
                dog.observe_at(sees == Sees::Life, start + seconds(at), wall)
            })
            .collect();
        assert_eq!(got, expected(&history), "{history:?}");
    }
    searched(cases);
}

/// One running task is enough to hold the turn, up to the second its time is over.
#[test]
fn a_turn_is_held_while_any_task_is_known_to_run() {
    let now = SystemTime::now();
    let sec = Duration::from_secs(1);
    let tasks = [
        (None, false),
        (Some(Expiry::Unknown), false),
        (Some(Expiry::Never), true),
        (Some(Expiry::At(now - sec)), false),
        (Some(Expiry::At(now)), false),
        (Some(Expiry::At(now + sec)), true),
    ];
    for (a, a_runs) in tasks {
        for (b, b_runs) in tasks {
            let mut ledger = BgTaskLedger::default();
            for (id, expiry) in [("a", a), ("b", b)] {
                if let Some(expiry) = expiry {
                    ledger.outstanding.insert(id.to_owned(), BgTask { output: None, expiry });
                }
            }
            assert_eq!(ledger.holds_turn(now), a_runs || b_runs, "{a:?} {b:?}");
            assert_eq!(ledger.has_outstanding(), a.is_some() || b.is_some());
        }
    }
    searched(36);
}

fn result(text: &str, tool_use_result: &str) -> String {
    let text = Value::from(text);
    format!(
        r#"{{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{{"content":[{{"type":"tool_result","content":{text}}}]}},"toolUseResult":{tool_use_result}}}"#
    )
}

fn notice(blocks: &str) -> String {
    format!(r#"{{"type":"queue-operation","content":{}}}"#, Value::from(blocks))
}

/// Every transcript of up to three lines about two tasks: a task is outstanding exactly when it
/// was started and neither a notice with a status nor a stop came after its last start.
#[test]
fn a_task_is_outstanding_from_its_start_to_its_end() {
    const STARTED: [bool; 2] = [true, false];
    let block = |id: &str, body: &str| {
        format!("<task-notification>\n<task-id>{id}</task-id>\n{body}\n</task-notification>")
    };
    // The line, and what it says about tasks `a1` and `b2`.
    let mut lines: Vec<(String, [Option<bool>; 2])> = vec![
        (result("Command running in background with ID: a1. You will", "{}"), [Some(true), None]),
        (result("in the background", r#"{"backgroundTaskId":"b2"}"#), [None, Some(true)]),
        (result("was moved to the background (ID: b2). Output", "{}"), [None, Some(true)]),
        (result("It was moved to the background as task a1 and", "[]"), [Some(true), None]),
        (result("Monitor started (task b2, expires in 30m)", "{}"), [None, Some(true)]),
        (
            result("Async agent launched successfully.\nagentId: a1 (internal) background", "{}"),
            [Some(true), None],
        ),
        (result("ran in the background.\nagentId: a1 (use SendMessage)", "{}"), [None, None]),
        (result("Successfully stopped task: b2 (watch)", "{}"), [None, Some(false)]),
        (result("Successfully killed shell: a1 (sleep)", "{}"), [Some(false), None]),
        (r#"{"type":"assistant","message":{"content":[{"type":"text","text":"running in background with ID: a1"}]}}"#.to_owned(), [None, None]),
        ("running in background with ID: a1".to_owned(), [None, None]),
    ];
    for (a, b) in [(Some(false), None), (None, Some(false)), (Some(false), Some(false))] {
        let of = |id: &str, ends: Option<bool>| {
            block(id, if ends.is_some() { "<status>failed</status>" } else { "<event>x</event>" })
        };
        lines.push((notice(&(of("a1", a) + &of("b2", b))), [a, b]));
    }
    let mut cases = 0;
    for n in 0..lines.len().pow(3) {
        let picked = [0, 1, 2].map(|i| &lines[n / lines.len().pow(i) % lines.len()]);
        let mut ledger = BgTaskLedger::default();
        let mut want = STARTED.map(|_| false);
        for (line, says) in picked {
            cases += 1;
            ledger.feed_line(line);
            for (task, said) in want.iter_mut().zip(says) {
                *task = said.unwrap_or(*task);
            }
            let got = ["a1", "b2"].map(|id| ledger.outstanding.contains_key(id));
            assert_eq!(got, want, "{picked:?}");
        }
        assert_eq!(ledger.outstanding.len(), want.iter().filter(|w| **w).count());
    }
    searched(cases);
}

/// A Monitor runs for ever, to its start plus its time, or for an unknown time.
#[test]
fn a_monitor_ends_when_its_start_line_says() {
    let start = SystemTime::UNIX_EPOCH + Duration::from_hours(490_896);
    for (says, want) in [
        (r#"{"persistent":true,"timeoutMs":1000}"#, Expiry::Never),
        (r#"{"persistent":false,"timeoutMs":1000}"#, Expiry::At(start + Duration::from_secs(1))),
        (r#"{"timeoutMs":0}"#, Expiry::At(start)),
        (r#"{"timeoutMs":"9"}"#, Expiry::Unknown),
        ("{}", Expiry::Unknown),
        ("null", Expiry::Unknown),
    ] {
        let mut ledger = BgTaskLedger::default();
        ledger.feed_line(&result("Monitor started (task m1). Output", says));
        assert_eq!(ledger.outstanding["m1"].expiry, want, "{says}");
        ledger.feed_line(&result("running in background with ID: c1", says));
        assert_eq!(ledger.outstanding["c1"].expiry, Expiry::Unknown, "only a Monitor has a time");
    }
}
