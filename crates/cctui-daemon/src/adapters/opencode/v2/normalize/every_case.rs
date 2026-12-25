//! Every gap in a recorded stream, closed by every later snapshot, against the whole transcript.

use super::*;

const SESSION: &str = "ses_v2_every";

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Who a row is by and its words.
type Row = (String, String);

/// What a server sends turn by turn, what it would answer after each event, and the transcript.
#[derive(Default)]
struct Log {
    events: Vec<Event>,
    /// `snapshots[k]` is the history after `k` events.
    snapshots: Vec<Vec<Message>>,
    history: Vec<Value>,
    rows: Vec<Row>,
    /// Where each prompt is queued, and which row it is.
    prompts: Vec<(usize, usize)>,
}

impl Log {
    fn read(&mut self) {
        let history = Value::Array(self.history.clone());
        self.snapshots.push(serde_json::from_value(history).expect("a history"));
    }

    fn send(&mut self, kind: &str, mut data: Value) {
        data["sessionID"] = json!(SESSION);
        let raw = json!({ "type": format!("session.{kind}"), "data": data }).to_string();
        self.events.push(Event::decode(&raw).expect("an event"));
        self.read();
    }

    fn say(&mut self, side: &str, text: &str) {
        self.rows.push((side.to_owned(), text.to_owned()));
    }

    fn content(&mut self) -> &mut Vec<Value> {
        let item = self.history.last_mut().expect("an item");
        item["content"].as_array_mut().expect("its content")
    }

    fn turn(&mut self, n: usize, items: &[&str]) {
        let (prompt, item) = (format!("p{n}"), format!("a{n}"));
        self.prompts.push((self.events.len(), self.rows.len()));
        let queued = json!({ "type": "user", "payload": { "text": "go é" } });
        self.send("inbox.enqueued", json!({ "inboxID": prompt, "item": queued }));
        self.say("user", "go é");
        self.history.push(json!({ "id": prompt, "type": "user", "text": "go é" }));
        self.send("inbox.delivered", json!({ "inboxID": prompt }));
        self.send("execution.started", json!({}));
        self.history.push(json!({ "id": item, "type": "assistant", "content": [] }));
        self.send("step.started", json!({ "assistantMessageID": item }));
        for (at, kind) in items.iter().enumerate() {
            match *kind {
                "tool" | "broken" => self.tool(&item, at, *kind == "broken"),
                _ => self.words(&item, at, kind),
            }
        }
        let tokens = json!({ "input": 3, "output": 4 });
        self.history.last_mut().expect("an item")["tokens"] = tokens.clone();
        self.send("step.ended", json!({ "assistantMessageID": item, "tokens": tokens }));
        self.history.push(json!({ "id": format!("i{n}"), "type": "idle" }));
        self.send("execution.succeeded", json!({}));
    }

    fn words(&mut self, item: &str, at: usize, kind: &str) {
        let text = if kind == "blank" { " \n".to_owned() } else { format!("é {item} {at}") };
        let part = if kind == "reasoning" { kind } else { "text" };
        let ordinal = self.content().iter().filter(|p| p["type"] == part).count();
        let data = json!({ "assistantMessageID": item, "ordinal": ordinal });
        self.content().push(json!({ "type": part, "text": "" }));
        let mut delta = data.clone();
        delta["delta"] = json!(text);
        self.send(&format!("{part}.delta"), delta);
        self.content().last_mut().expect("a part")["text"] = json!(text);
        match kind {
            "blank" => {}
            "reasoning" => self.say("assistant_thinking", &text),
            _ => self.say("assistant", &text),
        }
        let mut ended = data;
        ended["text"] = json!(text);
        self.send(&format!("{part}.ended"), ended);
    }

    fn tool(&mut self, item: &str, at: usize, broken: bool) {
        let id = format!("c{item}{at}");
        let input = json!({ "path": "日" });
        let state = json!({ "status": "streaming", "input": "{" });
        self.content().push(json!({ "type": "tool", "id": id, "name": "read", "state": state }));
        self.send("tool.input.started", json!({ "id": id, "name": "read" }));
        self.content()[at]["state"] = json!({ "status": "running", "input": input });
        self.send("tool.called", json!({ "id": id, "input": input }));
        self.say("tool_call", "read 日");
        if broken {
            let error = json!({ "type": "x", "message": "é" });
            self.content()[at]["state"] =
                json!({ "status": "error", "input": input, "error": error });
            self.say("tool_error", "x: é");
            self.send("tool.failed", json!({ "id": id, "error": error }));
        } else {
            let output = json!([{ "type": "text", "text": "é" }, { "type": "text", "text": "b" }]);
            self.content()[at]["state"] =
                json!({ "status": "completed", "input": input, "content": output });
            self.say("tool_result", "é\nb");
            self.send("tool.success", json!({ "id": id, "content": output }));
        }
    }
}

/// What reached the transcript, the usage and the listener.
#[derive(Debug, Default)]
struct Told {
    rows: Vec<Row>,
    usage: usize,
    /// Pieces of a text that already was a row.
    late: usize,
}

impl Told {
    fn take(&mut self, signals: &[Signal]) {
        let words = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        for signal in signals {
            match signal {
                Signal::Rows(rows) => {
                    self.rows.extend(rows.iter().map(|(_, p)| match p["type"].as_str() {
                        Some("tool_call") => {
                            let shown =
                                format!("{} {}", words(&p["tool"]), words(&p["input"]["path"]));
                            ("tool_call".to_owned(), shown)
                        }
                        Some("tool_result") => {
                            let side =
                                if p["is_error"] == true { "tool_error" } else { "tool_result" };
                            (side.to_owned(), words(&p["content"]))
                        }
                        _ => (words(&p["role"]), words(&p["text"])),
                    }));
                }
                Signal::Usage(_) => self.usage += 1,
                Signal::TextDelta { delta, .. } => {
                    self.late += usize::from(self.rows.iter().any(|row| row.1 == *delta));
                }
                _ => {}
            }
        }
    }
}

/// A gap from `lost` to `back`, closed by the history after `read` events.
type Gap = (usize, usize, usize);

/// The cases of one log, and the gaps that lost, doubled or moved something.
fn gaps(log: &Log, first: usize) -> (usize, Vec<(Gap, Told)>) {
    let turns = log.prompts.len();
    let end = log.events.len();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for lost in first..=end {
        for back in lost..=end {
            for read in back..=end {
                cases += 1;
                let mut tracker = Tracker::default();
                let mut told = Told::default();
                for event in &log.events[..lost] {
                    told.take(&tracker.signals(SESSION, event.clone()));
                }
                told.take(&tracker.catch_up(SESSION, &log.snapshots[read]));
                for event in &log.events[back..] {
                    told.take(&tracker.signals(SESSION, event.clone()));
                }
                let missed = |row: usize| {
                    let textless =
                        |queued: usize| lost <= queued && queued < back && read < queued + 2;
                    log.prompts.iter().any(|(queued, at)| *at == row && textless(*queued))
                };
                let want = log.rows.iter().enumerate().filter(|(i, _)| !missed(*i));
                let same = told.rows.iter().eq(want.map(|(_, row)| row));
                if !same || told.usage != turns || told.late > 0 {
                    wrong.push(((lost, back, read), told));
                }
            }
        }
    }
    (cases, wrong)
}

/// Whatever the stream lost, the next snapshot gives back: every row once and in order, usage once
/// a message, no piece of a text for a listener after its row. Every gap of logs with one turn and
/// with three, of every kind of part, and every snapshot from its end on. Assumed: the prompt or
/// the item before the gap was seen, a snapshot has no words of a text that has not ended, and a
/// prompt queued inside the gap but delivered after the snapshot was read is not shown: nothing the
/// server sends then has its words.
#[test]
fn a_gap_in_the_stream_loses_and_doubles_nothing() {
    crate::text_deltas::set(SESSION, true);
    let kinds = ["text", "reasoning", "tool", "broken", "blank"];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (i, &kind) in kinds.iter().enumerate() {
        let mut short = Log::default();
        short.read();
        short.turn(0, &[kind, "text"]);
        let mut long = Log::default();
        long.read();
        long.turn(0, &["text"]);
        long.turn(1, &[kind]);
        long.turn(2, &[kinds[(i + 1) % kinds.len()]]);
        for (log, first) in [(short, 1), (long, 4)] {
            let (count, bad) = gaps(&log, first);
            cases += count;
            wrong.extend(bad.into_iter().map(|gap| (kind, gap)));
        }
    }
    crate::text_deltas::set(SESSION, false);
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    searched(cases);
}

/// A turn ends once: the stream's own end of a turn that a snapshot closed is dropped, unless a new
/// one began; a failure is told either way. Every order of up to 5 of 5 steps.
#[test]
fn a_turn_ends_once() {
    let event = |kind: &str| {
        let raw = json!({ "type": format!("session.execution.{kind}"),
                          "data": { "sessionID": SESSION, "error": { "type": "é" } } });
        Event::decode(&raw.to_string()).expect("an event")
    };
    let events = ["started", "succeeded", "interrupted", "failed"].map(event);
    let n = events.len() + 1;
    let mut cases = 0;
    for length in 1..=5 {
        for code in 0..n.pow(length) {
            cases += 1;
            let mut tracker = Tracker::default();
            let mut closed = false;
            for at in 0..length {
                let step = code / n.pow(at) % n;
                let Some(event) = events.get(step) else {
                    tracker.settled_by_catch_up(SESSION);
                    closed = true;
                    continue;
                };
                let signals = tracker.signals(SESSION, event.clone());
                let count = |fits: fn(&Signal) -> bool| signals.iter().filter(|s| fits(s)).count();
                let ends = count(|s| matches!(s, Signal::TurnEnded));
                let failures = count(|s| matches!(s, Signal::Failed(text) if text == "é"));
                assert_eq!(ends, usize::from(step > 0 && !closed), "step {at} of {code}");
                assert_eq!(failures, usize::from(step == 3), "step {at} of {code}");
                closed = false;
            }
        }
    }
    searched(cases);
}
