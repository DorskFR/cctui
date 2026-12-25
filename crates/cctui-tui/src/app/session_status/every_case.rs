use cctui_proto::api::{Label, SessionOrigin, UserActionCounts};

use super::*;
use crate::testsupport::{session, todo};

const NOW: i64 = 1_700_000_000_000;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn ago(ms: i64) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::from_timestamp_millis(NOW - ms)
}

/// A row counts as working only in the Working group. There it is stale when its heartbeat is
/// more than 30 minutes old and asleep when its last tool call is more than 2 minutes old. The dot
/// shows hibernated before stale before the server's tier. Bound: every kind of group, ages on
/// both sides of each limit, in the future and unknown, every tier.
#[test]
fn only_a_working_row_goes_stale_or_falls_asleep() {
    let mut cases = 0;
    let beats = [None, Some(-1), Some(0), Some(1_800_000), Some(1_800_001)];
    let calls = [None, Some(-1), Some(120_000), Some(120_001)];
    for (group, bucket) in [
        ("working", "working"),
        ("pinned", "working"),
        ("dispatched", "working"),
        ("archived", "working"),
        ("blocked", "blocked"),
        ("done", "done"),
    ] {
        for (beat, call) in beats.iter().flat_map(|b| calls.map(|c| (*b, c))) {
            let mut s = session("s", "p", "active", bucket);
            s.pinned = group == "pinned";
            s.machine_kind = (group == "dispatched").then(|| "dispatch".to_owned());
            if group == "archived" {
                s.status = SessionStatus::Archived;
            }
            s.last_heartbeat = beat.and_then(ago);
            s.last_tool_at = call.and_then(ago);
            let stale = is_stale_working(&s, NOW);
            let working = matches!(group, "working" | "archived");
            assert_eq!(stale, working && beat == Some(1_800_001), "{group} {beat:?}");
            let act = tool_activity(&s, NOW);
            assert_eq!(act.asleep, group == "working" && call == Some(120_001), "{group} {call:?}");
            assert_eq!(act.age_ms, call.map(|c| c.max(0)));
            assert_eq!(act.show, group == "working" && call.is_some());
            for (tier, hibernated) in [Liveness::Active, Liveness::Stale, Liveness::Dead]
                .into_iter()
                .flat_map(|t| [false, true].map(|h| (t, h)))
            {
                cases += 1;
                s.liveness = tier;
                s.hibernated = hibernated;
                let glyph = match (hibernated, stale, tier) {
                    (true, ..) => "☾",
                    (_, true, _) | (.., Liveness::Stale) => "◐",
                    (.., Liveness::Active) => "●",
                    (.., Liveness::Dead) => "○",
                };
                assert_eq!(row_liveness(&s, stale).glyph(), glyph);
            }
        }
    }
    searched(cases);
}

/// The last column says the first of these that holds: hibernated, stale and for how long, asleep,
/// how far the task list is, what the agent does. The entry being worked on is named on a
/// working row only, by its active form if it has one. Bound: every combination of these facts,
/// with no tasks, one waiting and one of each state.
#[test]
fn the_last_column_gives_the_loudest_reason() {
    let lists: [(Vec<_>, &str, &str); 4] = [
        (vec![], "", ""),
        (vec![todo("pending", "p", None)], "0/1", ""),
        (vec![todo("completed", "c", None), todo("in_progress", " i ", Some(" "))], "1/2", " i"),
        (
            vec![todo("in_progress", "i", Some(" doing ")), todo("in_progress", "later", None)],
            "0/2",
            " doing",
        ),
    ];
    let mut cases = 0;
    for (todos, count, active) in &lists {
        for bits in 0..16_u8 {
            let on = |b: u8| bits >> b & 1 == 1;
            for detail in [None, Some(" "), Some("reads")] {
                cases += 1;
                let mut s = session("s", "p", "active", if on(3) { "working" } else { "done" });
                s.todos.clone_from(todos);
                s.hibernated = on(0);
                s.last_heartbeat = on(1).then(|| ago(3_600_000)).flatten();
                s.last_tool_at = on(2).then(|| ago(121_000)).flatten();
                s.tool_use_count = 7;
                s.activity_detail = detail.map(Into::into);
                let act = tool_activity(&s, NOW);
                let tasks = if on(3) { format!("{count}{active}") } else { (*count).to_owned() };
                let claims = [
                    (on(0), "hibernated"),
                    (on(1), "stale 1h"),
                    (on(2) && on(3), "asleep"),
                    (!todos.is_empty(), tasks.as_str()),
                    (detail == Some("reads"), "reads"),
                ];
                let want = claims.iter().find(|c| c.0).map(|c| c.1.to_owned());
                assert_eq!(activity_text(&s, &act, on(1), NOW), want, "{bits:b} {detail:?}");
                assert_eq!(cadence_text(&act), on(2).then(|| "⚙7 2m".to_owned()));
                let live = on(3) && (on(2) || detail == Some("reads"));
                assert_eq!(act.show, live || !todos.is_empty());
            }
        }
    }
    let s = session("s", "p", "active", "working");
    let act = tool_activity(&s, NOW);
    assert_eq!(activity_text(&s, &act, true, NOW).as_deref(), Some("stale ?"));
    searched(cases + 1);
}

/// The marks of a row stand in one order and each only when its fact holds. Only a card or a
/// prompt asks for you. Bound: every combination of eleven facts, each prompt mark.
#[test]
fn a_row_shows_its_marks_in_one_order() {
    let mut cases = 0;
    for bits in 0..2_048_u32 {
        let on = |b: u32| bits >> b & 1 == 1;
        let mut s = session("s", "p", "active", "working");
        s.unread_count = if on(1) { 4 } else { 0 };
        s.auto_approve = on(2);
        s.user_actions = on(10).then_some(UserActionCounts {
            open: 2,
            blocking: 1,
            child_open: 1,
            child_blocking: 0,
        });
        if on(3) {
            s.metadata["auto_blocks"] = 2.into();
        }
        // An account whose traffic was seen has no mark.
        s.account_name = (on(5) || on(9)).then(|| "main".to_owned());
        s.account_traffic_observed = !on(5);
        s.cache_cold = on(6);
        if on(7) {
            s.origin = SessionOrigin::Foreign;
        }
        s.end_reason = match (on(8), on(9)) {
            (true, _) => Some(SessionEndReason::Killed),
            (_, true) => Some(SessionEndReason::Completed),
            _ => None,
        };
        for prompt in [None, Some("?"), Some("P")] {
            cases += 1;
            let badges = RowBadges::of(&s, on(0), prompt, on(4));
            let marks = [
                (on(0), "!"),
                (prompt.is_some(), prompt.unwrap_or_default()),
                (on(10), "☐3"),
                (on(1), "●4"),
                (on(2), "⚡"),
                (on(3), "⊘auto"),
                (on(4), "⏸"),
                (on(5), "⚠"),
                (on(6), "❄"),
                (on(7), "⌂"),
                (on(8), "✕killed"),
            ];
            let want: Vec<_> = marks.iter().filter(|m| m.0).map(|m| m.1).collect();
            assert_eq!(badges.text(), want.join(" "));
            assert_eq!(badges.is_empty(), want.is_empty(), "{bits:b}");
            assert_eq!(badges.wants_you(), on(0) || prompt.is_some());
        }
    }
    searched(cases);
}

/// Two labels are shown, first by name, the rest as a number. An age is rounded to seconds and
/// shown in whole seconds, minutes or hours. A text too long is cut to the width, its last place
/// being the mark of the cut. Bound: every order of up to three labels and four; both sides of
/// each unit; texts and widths of 0 to 4 characters. Assumed: each character is one column wide.
#[test]
fn chips_ages_and_cuts() {
    let label = |name: &&str| -> Label {
        let value = serde_json::json!({ "id": name, "name": name, "color": "#ff0000" });
        serde_json::from_value(value).unwrap()
    };
    let rows: [(&[&str], &[&str]); 12] = [
        (&[], &[]),
        (&["a"], &["[a]"]),
        (&["a", "b"], &["[a]", "[b]"]),
        (&["b", "a"], &["[a]", "[b]"]),
        (&["a", "b", "c"], &["[a]", "[b]", "+1"]),
        (&["a", "c", "b"], &["[a]", "[b]", "+1"]),
        (&["b", "a", "c"], &["[a]", "[b]", "+1"]),
        (&["b", "c", "a"], &["[a]", "[b]", "+1"]),
        (&["c", "a", "b"], &["[a]", "[b]", "+1"]),
        (&["c", "b", "a"], &["[a]", "[b]", "+1"]),
        (&["d", "c", "b", "a"], &["[a]", "[b]", "+2"]),
        (&["a", "a"], &["[a]", "[a]"]),
    ];
    for (names, want) in rows {
        let chips = label_chips(&names.iter().map(label).collect::<Vec<_>>());
        assert_eq!(chips.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), want);
        assert!(chips.iter().all(|c| c.hue.is_some() != c.text.starts_with('+')));
    }
    let ages = [
        (-5_000, "0s"),
        (499, "0s"),
        (500, "1s"),
        (59_499, "59s"),
        (59_500, "1m"),
        (119_499, "1m"),
        (119_500, "2m"),
        (3_599_499, "59m"),
        (3_599_500, "1h"),
        (7_199_499, "1h"),
        (7_199_500, "2h"),
        (360_000_000, "100h"),
    ];
    for (ms, want) in ages {
        assert_eq!(format_ago(ms), want, "{ms}");
    }
    let text = ["é", "b", "ü", "d"];
    for (length, max) in (0..=4).flat_map(|l| (0..=4).map(move |m| (l, m))) {
        let cut = if length <= max || max == 0 {
            text[..length.min(max)].concat()
        } else {
            text[..max - 1].concat() + "…"
        };
        assert_eq!(truncate(&text[..length].concat(), max), cut, "{length} {max}");
    }
    searched(rows.len() + ages.len() + 25);
}
