//! Every short order in which one turn's messages, parts and snapshots can arrive.

use super::*;

const SESSION: &str = "ses_v1_every";

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn message_event(info: &Value) -> OcEvent {
    let properties = json!({ "sessionID": SESSION, "info": info });
    serde_json::from_value(json!({ "type": "message.updated", "properties": properties }))
        .expect("a message event")
}

fn part_event(part: &Value) -> OcEvent {
    let properties = json!({ "sessionID": SESSION, "part": part });
    serde_json::from_value(json!({ "type": "message.part.updated", "properties": properties }))
        .expect("a part event")
}

/// A piece of the answer, finished or still growing.
fn answer(text: &str, end: Option<i64>) -> Value {
    json!({ "type": "text", "id": "answer", "messageID": "a", "text": text,
            "time": { "start": 1, "end": end } })
}

/// The user's text, and one opencode added to it.
fn prompt() -> [Value; 2] {
    [
        json!({ "type": "text", "id": "prompt", "messageID": "u", "text": "go é" }),
        json!({ "type": "text", "id": "note", "messageID": "u", "text": "x", "synthetic": true }),
    ]
}

fn done(completed: Option<i64>) -> Value {
    json!({ "id": "a", "role": "assistant", "time": { "created": 1, "completed": completed },
            "tokens": { "input": 3, "output": 4 } })
}

/// The rows as who is speaking and the words, and how often usage was reported.
fn told(signals: &[Signal]) -> (Vec<(String, String)>, usize) {
    let words = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let (mut rows, mut usage) = (Vec::new(), 0);
    for signal in signals {
        match signal {
            Signal::Rows(new) => rows.extend(new.iter().map(|(kind, p)| match kind {
                Kind::Message => (words(&p["role"]), words(&p["text"])),
                Kind::ToolUse => (words(&p["type"]), words(&p["tool_use_id"])),
            })),
            Signal::Usage(_) => usage += 1,
            _ => {}
        }
    }
    (rows, usage)
}

/// What the listener of the 11 events of `TURN` knows so far.
#[derive(Default)]
struct Heard {
    user: bool,
    over: bool,
    prompt: bool,
    answer: Option<&'static str>,
    rows: Vec<(&'static str, &'static str)>,
    changed: usize,
}

impl Heard {
    fn tell(&mut self, side: &'static str, text: &'static str) {
        match self.rows.iter().find(|row| row.0 == side) {
            Some(row) => self.changed += usize::from(row.1 != text),
            None => self.rows.push((side, text)),
        }
    }

    fn hear(&mut self, event: &str) {
        match event {
            "user" => self.user = true,
            "over" => self.over = true,
            "prompt" => self.prompt = true,
            "Hel" => self.answer = Some("Hel"),
            "Hello" => self.tell("assistant", "Hello"),
            "thought" => self.tell("assistant_thinking", "hm"),
            "tool" => {
                self.tell("tool_call", "call");
                self.tell("tool_result", "call");
            }
            "snapshot" => {
                (self.user, self.over, self.prompt) = (true, true, true);
                self.answer = None;
                self.tell("user", "go é");
                for part in ["thought", "Hello", "tool"] {
                    self.hear(part);
                }
            }
            _ => {}
        }
        if self.user && self.prompt {
            self.tell("user", "go é");
        }
        if let Some(text) = self.answer.filter(|_| self.over)
            && !self.rows.contains(&("assistant", "Hello"))
        {
            self.tell("assistant", text);
        }
    }
}

const TURN: [&str; 11] = [
    "user", "started", "over", "prompt", "note", "Hel", "Hello", "thought", "running", "tool",
    "snapshot",
];

/// The events of `TURN`, the snapshot as `None`, and what the snapshot holds.
fn turn() -> (Vec<Option<OcEvent>>, Vec<MessageWithParts>) {
    let [prompt, note] = prompt();
    let user = json!({ "id": "u", "role": "user" });
    let thought = json!({ "type": "reasoning", "id": "thought", "messageID": "a", "text": "hm",
                          "time": { "start": 1, "end": 2 } });
    let tool = |state: Value| {
        json!({ "type": "tool", "id": "part", "callID": "call", "messageID": "a", "tool": "read",
                "state": state })
    };
    let ran = tool(json!({ "status": "completed", "input": {}, "output": "é" }));
    let events = vec![
        Some(message_event(&user)),
        Some(message_event(&done(None))),
        Some(message_event(&done(Some(9)))),
        Some(part_event(&prompt)),
        Some(part_event(&note)),
        Some(part_event(&answer("Hel", None))),
        Some(part_event(&answer("Hello", Some(2)))),
        Some(part_event(&thought)),
        Some(part_event(&tool(json!({ "status": "running", "input": {} })))),
        Some(part_event(&ran)),
        None,
    ];
    let snapshot = json!([
        { "info": user, "parts": [prompt, note] },
        { "info": done(Some(9)), "parts": [thought, answer("Hello", Some(2)), ran] },
    ]);
    (events, serde_json::from_value(snapshot).expect("a snapshot"))
}

/// Everything said is one row by the one who said it, as soon as it is known to be whole: a part
/// that has ended, any part of a completed message, a user's text once its message is known. Usage
/// is told once. Every order of up to 4 of 11 events, repeats and a snapshot of the whole turn
/// among them. Assumed: a completed message does not change any more.
#[test]
fn a_turn_is_told_once_in_whatever_order_it_arrives() {
    let (events, snapshot) = turn();
    let n = TURN.len();
    assert_eq!(events.len(), n);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for length in 1..=4 {
        for code in 0..n.pow(length) {
            let order: Vec<usize> = (0..length).map(|at| code / n.pow(at) % n).collect();
            let mut heard = Heard::default();
            for &event in &order {
                heard.hear(TURN[event]);
            }
            if heard.changed > 0 {
                continue;
            }
            cases += 1;
            let mut tracker = Tracker::default();
            let mut signals = Vec::new();
            for &event in &order {
                signals.extend(match events[event].clone() {
                    Some(event) => tracker.signals(SESSION, event),
                    None => tracker.catch_up(SESSION, &snapshot),
                });
            }
            let (rows, usage) = told(&signals);
            let same = rows.iter().map(|(side, text)| (side.as_str(), text.as_str()));
            if !same.eq(heard.rows.iter().copied()) || usage != usize::from(heard.over) {
                let order: Vec<&str> = order.iter().map(|&event| TURN[event]).collect();
                wrong.push((order, rows, heard.rows));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    searched(cases);
}

/// A stopped answer keeps the words it had, heard live, read back after a gap, or both; should its
/// end still come, only the rest is told.
#[test]
fn a_stopped_answer_is_not_lost() {
    let cut = answer("Hel", None);
    let snapshot: Vec<MessageWithParts> =
        serde_json::from_value(json!([{ "info": done(Some(9)), "parts": [cut] }])).expect("one");
    let mut wrong = Vec::new();
    for code in 1..8 {
        let mut tracker = Tracker::default();
        let mut signals = Vec::new();
        if code & 1 > 0 {
            signals.extend(tracker.signals(SESSION, part_event(&cut)));
        }
        if code & 2 > 0 {
            signals.extend(tracker.catch_up(SESSION, &snapshot));
        }
        if code & 4 > 0 {
            signals.extend(tracker.signals(SESSION, message_event(&done(Some(9)))));
        }
        let want = usize::from(code != 1 && code != 4);
        let (rows, _) = told(&signals);
        if rows != vec![("assistant".to_owned(), "Hel".to_owned()); want] {
            wrong.push((code, rows));
        }
        signals.extend(tracker.signals(SESSION, part_event(&answer("Hello", Some(2)))));
        let (rows, _) = told(&signals);
        if rows.iter().map(|row| row.1.as_str()).collect::<String>() != "Hello" {
            wrong.push((code, rows));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
    searched(7);
}

/// Its end can trim the blanks it was told with; and a part that was blank when its message was
/// completed is told by the snapshot that has its words.
#[test]
fn a_stopped_answer_is_told_once_whatever_its_end_changes() {
    for (heard, read, end) in [("Hel \n", "Hel \n", "Hel"), ("", "Hel", "Hel"), ("", "", "Hel")] {
        let mut tracker = Tracker::default();
        let mut signals = tracker.signals(SESSION, part_event(&answer(heard, None)));
        signals.extend(tracker.signals(SESSION, message_event(&done(Some(9)))));
        let snapshot = json!([{ "info": done(Some(9)), "parts": [answer(read, None)] }]);
        let snapshot: Vec<MessageWithParts> = serde_json::from_value(snapshot).expect("one");
        signals.extend(tracker.catch_up(SESSION, &snapshot));
        assert_eq!(told(&signals).0.is_empty(), read.is_empty(), "{heard:?} {read:?}");
        signals.extend(tracker.signals(SESSION, part_event(&answer(end, Some(2)))));
        let said: String = told(&signals).0.into_iter().map(|row| row.1).collect();
        assert_eq!(said.trim_end(), "Hel", "{heard:?} {read:?}");
    }
}

/// A snapshot holds the whole session. An answer stopped in an earlier process is not told now,
/// below everything said since; one stopped in the turn at hand is.
#[test]
fn a_snapshot_does_not_dig_up_old_stopped_answers() {
    let turn = |n: usize| {
        let (user, item) = (format!("u{n}"), format!("a{n}"));
        let cut = json!({ "type": "text", "id": format!("p{n}"), "messageID": item,
                          "text": format!("cut {n}"), "time": { "start": 1 } });
        [
            json!({ "info": { "id": user, "role": "user" } }),
            json!({ "info": { "id": item, "role": "assistant", "time": { "completed": 9 } },
                    "parts": [cut] }),
        ]
    };
    let read = |turns: &[usize]| -> Vec<MessageWithParts> {
        let items = turns.iter().flat_map(|n| turn(*n)).collect();
        serde_json::from_value(Value::Array(items)).expect("a snapshot")
    };
    let said = |signals: &[Signal]| -> Vec<String> {
        told(signals).0.into_iter().map(|row| row.1).collect()
    };
    let mut tracker = Tracker::default();
    assert_eq!(said(&tracker.catch_up(SESSION, &read(&[0, 1, 2]))), ["cut 2"]);
    assert_eq!(said(&tracker.catch_up(SESSION, &read(&[0, 1, 2, 3, 4]))), ["cut 3", "cut 4"]);
}

/// A listener hears what the answer grew by, each piece once: nothing when the text was rewritten,
/// nothing after its row, nothing while not listening. Every order of up to 5 of 7 snapshots and
/// switches.
#[test]
fn a_listener_hears_each_piece_once() {
    let session = "ses_v1_every_voice";
    let texts = ["é", "é日", "é日本", "ü日本x"];
    let growing = texts.map(|text| part_event(&answer(text, None)));
    let whole = part_event(&answer("é日本", Some(2)));
    let n = texts.len() + 3;
    let mut cases = 0;
    let mut wrong = Vec::new();
    for length in 1..=5 {
        for code in 0..n.pow(length) {
            cases += 1;
            crate::text_deltas::set(session, true);
            let mut tracker = Tracker::default();
            let (mut listens, mut ended, mut last) = (true, false, "");
            let mut steps = Vec::new();
            for at in 0..length {
                let step = code / n.pow(at) % n;
                let (event, want) = if let Some(&text) = texts.get(step) {
                    let grown = text.strip_prefix(last).filter(|_| listens && !ended);
                    last = if listens { text } else { "" };
                    (&growing[step], grown.filter(|grown| !grown.is_empty()))
                } else if step == texts.len() {
                    (ended, last) = (true, "");
                    (&whole, None)
                } else {
                    listens = step > texts.len() + 1;
                    crate::text_deltas::set(session, listens);
                    continue;
                };
                let got: String = tracker
                    .signals(session, event.clone())
                    .into_iter()
                    .filter_map(|signal| match signal {
                        Signal::TextDelta { delta, .. } => Some(delta),
                        _ => None,
                    })
                    .collect();
                steps.push((got, want.unwrap_or_default()));
            }
            if steps.iter().any(|(got, want)| got != want) {
                wrong.push((code, steps));
            }
        }
    }
    crate::text_deltas::set(session, false);
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    searched(cases);
}

/// A turn is over when its last message is the agent's and failed, or is completed for a reason
/// that asks for no more work. Every message of these, last and before a user's.
#[test]
fn a_turn_is_over_only_when_nothing_more_comes() {
    let mut cases = 0;
    for role in ["assistant", "user", ""] {
        for failed in [false, true] {
            for completed in [None, Some(2)] {
                for (finish, more) in [
                    (None, true),
                    (Some("stop"), false),
                    (Some("length"), false),
                    (Some("tool-calls"), true),
                    (Some("unknown"), true),
                ] {
                    cases += 1;
                    let error = failed.then(|| json!({ "name": "é" }));
                    let info = json!({ "id": "a", "role": role, "finish": finish, "error": error,
                                       "time": { "created": 1, "completed": completed } });
                    let user = json!({ "info": { "id": "u", "role": "user" } });
                    let read = |messages: Value| -> Vec<MessageWithParts> {
                        serde_json::from_value(messages).expect("messages")
                    };
                    let want = role == "assistant" && (failed || (completed.is_some() && !more));
                    assert_eq!(
                        turn_settled(&read(json!([user, { "info": info }]))),
                        want,
                        "{info}"
                    );
                    assert!(!turn_settled(&read(json!([{ "info": info }, user]))));
                }
            }
        }
    }
    searched(cases);
}
