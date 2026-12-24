use serde_json::json;

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A cursor is a generation from 1 and a place from -1, with a colon between; it is written the
/// way it is read, and cursors rank by generation, then by place. Bound: every pair of the
/// numbers and non-numbers below, and every pair of the cursors they make.
#[test]
fn a_cursor_is_read_as_written_and_ranks_by_generation_first() {
    let generations = [
        ("1", Some(1)),
        ("2", Some(2)),
        ("4294967295", Some(u32::MAX)),
        ("0", None),
        ("-1", None),
        ("4294967296", None),
        ("", None),
        ("x", None),
        ("1 ", None),
    ];
    let places = [
        ("-1", Some(-1)),
        ("0", Some(0)),
        ("1", Some(1)),
        ("9223372036854775807", Some(i64::MAX)),
        ("-2", None),
        ("9223372036854775808", None),
        ("", None),
        ("y", None),
        (" 1", None),
        ("1:1", None),
    ];
    let mut read = vec![];
    for (g, generation) in generations {
        for (s, seq) in places {
            let want =
                generation.zip(seq).map(|(generation, seq)| ThreadCursor { generation, seq });
            let raw = format!("{g}:{s}");
            assert_eq!(ThreadCursor::parse(&raw), want, "{raw}");
            assert_eq!(ThreadCursor::parse(&format!(" {raw}\n")), want, "{raw}");
            assert!(want.is_none_or(|c| c.to_string() == raw));
            read.extend(want);
        }
        assert_eq!(ThreadCursor::parse(g), None, "no colon");
    }
    for a in &read {
        for b in &read {
            assert_eq!(a.cmp(b), (a.generation, a.seq).cmp(&(b.generation, b.seq)));
        }
    }
    searched(generations.len() * (places.len() * 2 + 1) + read.len().pow(2));
}

/// An event sorts at its own number, 0 when it has none; a marker at -1 and a placeholder at 0,
/// so both come before the events of their generation, which count from 1. Bound: every kind of
/// entry, two generations, numbers and non-numbers.
#[test]
fn an_entry_sorts_in_its_generation() {
    let mut cases = 0;
    for generation in [1, 7] {
        let session_id = || "s".to_owned();
        let event = |event| ThreadEntry::Event {
            session_id: session_id(),
            generation,
            injected: None,
            event,
        };
        let marker = ThreadEntry::FollowupMarker {
            generation,
            from: "a".into(),
            to: "b".into(),
            at: chrono::DateTime::UNIX_EPOCH,
            reason: None,
            instruction: None,
            children: None,
        };
        let unreadable = ThreadEntry::Unreadable { session_id: session_id(), generation };
        for (entry, seq) in [
            (marker, -1),
            (unreadable, 0),
            (event(json!({ "seq": 1 })), 1),
            (event(json!({ "seq": 42 })), 42),
            (event(json!({ "seq": "42" })), 0),
            (event(json!({ "seq": 1.5 })), 0),
            (event(json!({})), 0),
            (event(json!(null)), 0),
        ] {
            cases += 1;
            assert_eq!(entry.generation(), generation);
            assert_eq!(entry.cursor(), ThreadCursor { generation, seq }, "{entry:?}");
        }
    }
    searched(cases);
}

/// A reason is read by its wire name and nothing else; children are shown when any were moved or
/// archived. Bound: the four reasons and names close to theirs, every pair of 0, 1 and 2.
#[test]
fn reasons_by_name_and_children_when_there_are_some() {
    use FollowupReason::{Auto, Cold, Inbox, Manual};
    for reason in [Cold, Manual, Auto, Inbox] {
        let name = serde_json::to_value(reason).unwrap().as_str().unwrap().to_owned();
        assert_eq!(FollowupReason::parse(&name), Some(reason));
        for near in [name.to_uppercase(), format!("{name} "), name[1..].to_owned(), String::new()] {
            assert_eq!(FollowupReason::parse(&near), None, "{near:?}");
        }
    }
    for (moved, archived) in (0..3).flat_map(|m| (0..3).map(move |a| (m, a))) {
        let handed = ChildrenHandedOver { moved, archived };
        assert_eq!(handed.shown(), (moved + archived > 0).then_some(handed));
    }
    searched(4 * 5 + 9);
}
