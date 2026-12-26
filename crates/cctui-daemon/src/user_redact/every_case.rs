use super::*;
use base64::Engine as _;
use cctui_crypto::redact::HELD_ITEMS;
use cctui_proto::adapter::{EndReason, SessionMeta};
use serde_json::{Value, json};

const MASK: &str = redact::USER_PLACEHOLDER;
/// Too short to be looked for elsewhere, hidden where it is tagged.
const TAGGED: &str = "<redacted>pw</redacted>";
const VALUES: [&str; 3] = ["Zq7-kv", "9é☂kw", "p\"\\\nx8"];
const PIECES: [&str; 10] =
    ["Zq7-", "kv", "9é☂", "kw", VALUES[2], " a ", "日本", TAGGED, "<red", "</redacted>"];

/// Every sequence of up to `max` pieces.
fn texts(pieces: &[&str], max: u32) -> Vec<String> {
    let n = pieces.len();
    (0..=max)
        .flat_map(|len| (0..n.pow(len)).map(move |text| (len, text)))
        .map(|(len, text)| (0..len).map(|i| pieces[text / n.pow(i) % n]).collect())
        .collect()
}

/// `text` with one mark for every stretch that belongs to a value; two values that overlap are one
/// stretch.
fn wanted(text: &str, values: &[&str]) -> String {
    let mut out = String::new();
    let mut until = 0;
    for (at, c) in text.char_indices() {
        let ends = values.iter().chain([&TAGGED]).filter(|v| text[at..].starts_with(**v));
        if let Some(end) = ends.map(|v| at + v.len()).max() {
            if at >= until {
                out.push_str(MASK);
            }
            until = until.max(end);
        }
        if at >= until {
            out.push(c);
        }
    }
    out
}

fn tell(sid: &str, values: &[&str]) {
    let tags: Vec<String> = values.iter().map(|v| format!("<redacted>{v}</redacted> ")).collect();
    let text = tags.concat();
    note_command(&AdapterCommand::SendMessage { local_id: sid.to_owned(), text, message_id: None });
}

fn end(sid: &str, detail: &str) -> AdapterEvent {
    let reason = EndReason::Crashed { detail: detail.to_owned() };
    mask_event(AdapterEvent::SessionEnded { local_id: sid.to_owned(), reason })
}

fn message(sid: &str, payload: Value) -> Value {
    let event = AdapterEvent::Message { local_id: sid.to_owned(), payload, turn_id: None };
    match mask_event(event) {
        AdapterEvent::Message { payload, .. } => payload,
        other => panic!("{other:?}"),
    }
}

fn delta(sid: &str, item: &str, delta: &str) -> String {
    let event = AdapterEvent::TextDelta {
        local_id: sid.to_owned(),
        item_id: item.to_owned(),
        delta: delta.to_owned(),
    };
    match mask_event(event) {
        AdapterEvent::TextDelta { delta, .. } => delta,
        other => panic!("{other:?}"),
    }
}

fn terminal(sid: &str, bytes: &[u8]) -> Vec<u8> {
    let engine = base64::engine::general_purpose::STANDARD;
    let event = AdapterEvent::PtyChunk { local_id: sid.to_owned(), data: engine.encode(bytes) };
    match mask_event(event) {
        AdapterEvent::PtyChunk { data, .. } => engine.decode(data).unwrap(),
        other => panic!("{other:?}"),
    }
}

/// Counts the cases and keeps what differs.
#[derive(Default)]
struct Tally {
    cases: usize,
    wrong: Vec<String>,
}

impl Tally {
    fn same<T: PartialEq + std::fmt::Debug>(&mut self, input: &str, got: &T, want: &T) {
        self.cases += 1;
        if got != want {
            self.wrong.push(format!("{input:?}: {got:?}, not {want:?}"));
        }
    }

    fn settle(self) {
        let Self { cases, wrong } = self;
        assert!(
            wrong.is_empty(),
            "{} of {cases}: {:#?}",
            wrong.len(),
            &wrong[..wrong.len().min(10)]
        );
        println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
    }
}

/// A message, a terminal frame and a log line show the text without its values and lose nothing
/// else. Every text of up to four pieces.
#[test]
fn a_whole_text_shows_no_value() {
    let sid = "every-whole";
    tell(sid, &VALUES);
    let mut tally = Tally::default();
    for text in texts(&PIECES, 4) {
        let want = wanted(&text, &VALUES);
        let got = message(sid, json!({"role": "assistant", "text": text, "list": [[text], 7]}));
        tally.same(&text, &got, &json!({"role": "assistant", "text": want, "list": [[want], 7]}));
        tally.same(&text, &terminal(sid, text.as_bytes()), &want.clone().into_bytes());
        tally.same(&text, &mask_any(&text).into_owned(), &want);
    }
    end(sid, "");
    tally.settle();
}

/// Text that streams in shows what the whole would: one character at a time up to three pieces, cut
/// once at every place up to two.
#[test]
fn a_streamed_text_shows_no_value() {
    let sid = "every-stream";
    tell(sid, &VALUES);
    let mut tally = Tally::default();
    for (n, text) in texts(&PIECES, 3).into_iter().enumerate() {
        // Nothing hidden starts with the last characters, so nothing waits after them.
        let whole = format!("{text} .");
        let want = wanted(&whole, &VALUES);
        let got: String = whole.chars().map(|c| delta(sid, "i", &c.to_string())).collect();
        tally.same(&text, &got, &want);
        if n > PIECES.len() * (PIECES.len() + 1) {
            continue;
        }
        for (cut, _) in whole.char_indices() {
            let (first, rest) = whole.split_at(cut);
            let got = delta(sid, "i", first) + &delta(sid, "i", rest);
            tally.same(&format!("{first}|{rest}"), &got, &want);
        }
    }
    end(sid, "");
    tally.settle();
}

/// A terminal frame that begins or ends inside a letter still hides its values, and its own bytes
/// stay.
#[test]
fn a_frame_cut_inside_a_letter_shows_no_value() {
    let sid = "every-frame";
    tell(sid, &VALUES);
    let mut tally = Tally::default();
    for text in texts(&PIECES, 2) {
        for front in [&b""[..], b"\xa9", b"\x97\xa5"] {
            for back in [&b""[..], b"\xc3", b"\xf0\x9f"] {
                let want = [front, wanted(&text, &VALUES).as_bytes(), back].concat();
                let got = terminal(sid, &[front, text.as_bytes(), back].concat());
                tally.same(&format!("{front:?} {text} {back:?}"), &got, &want);
            }
        }
    }
    end(sid, "");
    tally.settle();
}

/// The reason a session ended with is masked like every other text, and only then its values are
/// forgotten.
#[test]
fn the_last_words_show_no_value() {
    let sid = "every-end";
    let mut tally = Tally::default();
    for text in texts(&PIECES, 2) {
        tell(sid, &VALUES);
        let AdapterEvent::SessionEnded { reason, .. } = end(sid, &text) else { panic!() };
        tally.same(&text, &reason.detail().unwrap().to_owned(), &wanted(&text, &VALUES));
        let after = message(sid, json!(VALUES[0]));
        tally.same("afterwards", &after, &json!(VALUES[0]));
    }
    tally.settle();
}

/// Text inside a JSON string shows no value either, however JSON writes it: in a message that
/// carries JSON as text and in a logged frame.
#[test]
fn a_text_in_json_shows_no_value() {
    let sid = "every-json";
    tell(sid, &VALUES);
    let mut tally = Tally::default();
    for text in texts(&PIECES, 3) {
        let want = json!({"cmd": wanted(&text, &VALUES)});
        let raw = json!({"cmd": text}).to_string();
        let sent = message(sid, json!({"arguments": raw}));
        for got in [sent["arguments"].as_str().unwrap(), &mask_any(&raw)] {
            let got: Value = serde_json::from_str(got).unwrap_or_default();
            tally.same(&text, &got, &want);
        }
    }
    end(sid, "");
    tally.settle();
}

/// Two parts of an answer that stream in turns do not free each other's held text: a value cut at
/// every place, with the other part's text in between.
#[test]
fn parts_that_take_turns_show_no_value() {
    let sid = "every-turns";
    tell(sid, &VALUES);
    let mut tally = Tally::default();
    for value in VALUES.iter().chain([&TAGGED]) {
        for (cut, _) in value.char_indices().skip(1) {
            for other in ["x", "Zq", "<red"] {
                let first = delta(sid, "a", &format!("é{}", &value[..cut]));
                let aside = delta(sid, "b", other);
                let last = delta(sid, "a", &format!("{} .", &value[cut..]));
                let rest = delta(sid, "b", " .");
                let input = format!("{value} {cut} {other}");
                tally.same(&input, &(first + &last), &format!("é{MASK} ."));
                tally.same(&input, &(aside + &rest), &format!("{other} ."));
            }
        }
    }
    end(sid, "");
    tally.settle();
}

/// A turn of many parts, or a server that never hears of its end, does not pile up held text: only
/// that of the newest parts waits.
#[test]
fn held_text_does_not_pile_up() {
    let sid = "every-pile";
    tell(sid, &VALUES);
    for i in 0..=HELD_ITEMS {
        assert_eq!(delta(sid, &format!("m:{i}"), "a Zq7-"), "a ");
    }
    assert_eq!(delta(sid, &format!("m:{HELD_ITEMS}"), "kv ."), format!("{MASK} ."));
    assert_eq!(delta(sid, "m:1", "kv ."), format!("{MASK} ."));
    assert_eq!(delta(sid, "m:0", "x ."), "x .");
    end(sid, "");
}

/// Two values that share letters leave none of them: a value that starts inside another one, and
/// one that repeats inside itself. Whole and one character at a time, up to four pieces.
#[test]
fn values_that_overlap_leave_nothing() {
    let sid = "every-overlap";
    let values = ["Zq7-kv", "kv9☂", "é§é§é"];
    tell(sid, &values);
    let mut tally = Tally::default();
    for text in texts(&["Zq7-", "kv", "9☂", "é§", " a "], 4) {
        let whole = format!("{text} .");
        let want = wanted(&whole, &values);
        tally.same(&whole, &message(sid, json!(whole)), &json!(want));
        let got: String = whole.chars().map(|c| delta(sid, "i", &c.to_string())).collect();
        tally.same(&whole, &got, &want);
    }
    end(sid, "");
    tally.settle();
}

fn start(sid: &str, dir: Option<&str>, key: Option<&str>) {
    let extra = key.map_or(Value::Null, |key| json!({"spawn_key": key}));
    let meta = SessionMeta { working_dir: dir.map(str::to_owned), extra, ..SessionMeta::default() };
    let _ = mask_event(AdapterEvent::SessionStarted { local_id: sid.to_owned(), meta });
}

fn command(kind: &str, dir: Option<&str>, key: Option<&str>, value: &str) {
    let mut command = json!({
        "kind": kind,
        "parent_local_id": "every-parent",
        "spec": {
            "adapter_id": "codex",
            "working_dir": dir,
            "prompt": format!("<redacted>{value}</redacted>"),
        },
    });
    if let Some(key) = key {
        command["session_id"] = json!(key);
    }
    note_command(&serde_json::from_value(command).unwrap());
}

/// A session hides the values that were sent to it, launched it or were seen in it, until it ends;
/// what a launch carried moves to the session it became. No other session hides them, while a log
/// line hides them all. Every sequence of up to three of nine steps.
#[test]
fn a_session_hides_its_own_values() {
    const KEY: &str = "7d0f4c52-1b7e-4a52-9c1d-3f1f5f0e9a01";
    const SIDS: [&str; 3] = ["every-own-a", "every-own-b", KEY];
    let [one, two, three] = ["Own1-é", "Own2-☂", "Own3-x"];
    let mut tally = Tally::default();
    for steps in texts(&["s", "r", "p", "f", "k", "S", "E", "m", "t"], 3) {
        let mut known: [Vec<&str>; 3] = Default::default();
        for step in steps.chars() {
            match step {
                's' => {
                    tell(SIDS[0], &[one]);
                    known[0].push(one);
                }
                'r' => {
                    note_command(
                        &serde_json::from_value(json!({
                            "kind": "reply",
                            "local_id": SIDS[1],
                            "text": format!("<redacted>{two}</redacted>"),
                        }))
                        .unwrap(),
                    );
                    known[1].push(two);
                }
                'p' => {
                    command("spawn", None, Some(KEY), three);
                    known[2].push(three);
                }
                'f' => {
                    command("fork", None, Some(KEY), two);
                    known[2].push(two);
                }
                'k' => {
                    start(SIDS[0], None, Some(KEY));
                    let moved = std::mem::take(&mut known[2]);
                    known[0].extend(moved);
                }
                'S' => start(KEY, None, Some(KEY)),
                'E' => {
                    end(SIDS[0], "");
                    known[0].clear();
                }
                'm' => {
                    message(SIDS[1], json!({"text": [format!("<redacted>{one}</redacted>")]}));
                    known[1].push(one);
                }
                _ => {
                    let _ = mask_event(AdapterEvent::TurnEnd {
                        local_id: SIDS[0].to_owned(),
                        ts: None,
                    });
                }
            }
        }
        let text = format!("{one} {two} {three}");
        for (sid, known) in SIDS.iter().zip(&known) {
            tally.same(&steps, &message(sid, json!(text)), &json!(wanted(&text, known)));
        }
        tally.same(&steps, &mask_any(&text).into_owned(), &wanted(&text, &known.concat()));
        for sid in SIDS {
            end(sid, "");
        }
    }
    tally.settle();
}

/// A launch without a key gives its values to every session that starts within five minutes and
/// could be it: one in the same folder, or any if the launch named none.
#[test]
fn a_launch_without_a_key_finds_its_session() {
    let value = "Loose-é1";
    let dirs = [None, Some("/every/a"), Some("/every/b")];
    let mut tally = Tally::default();
    for kind in ["spawn", "fork"] {
        for launched in dirs {
            for started in dirs {
                for late in [false, true] {
                    command(kind, launched, None, value);
                    if late {
                        let past = Instant::now().checked_sub(UNKEYED_TTL).unwrap();
                        let mine = |u: &&mut Unkeyed| u.literals.contains(value);
                        unkeyed().iter_mut().filter(mine).for_each(|u| u.at = past);
                    }
                    start("every-loose", started, None);
                    let hides = !late && (launched.is_none() || launched == started);
                    let want = json!(if hides { MASK } else { value });
                    let input = format!("{kind} {launched:?} {started:?} {late}");
                    tally.same(&input, &message("every-loose", json!(value)), &want);
                    end("every-loose", "");
                    unkeyed().retain(|u| !u.literals.contains(value));
                }
            }
        }
    }
    tally.settle();
}
