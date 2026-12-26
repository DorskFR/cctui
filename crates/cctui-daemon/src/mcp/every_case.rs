//! What an agent's tool call becomes on its way to the daemon, and what the agent reads back.

use super::*;
use std::os::unix::net::UnixListener;

const AGENT: &str = "spawn_agent";

fn finish(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every sequence of `0..blocks` up to `longest` long.
fn sequences(blocks: usize, longest: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..longest {
        let until = all.len();
        for i in from..until {
            for block in 0..blocks {
                let mut next = all[i].clone();
                next.push(block);
                all.push(next);
            }
        }
        from = until;
    }
    all
}

/// A wait is the one asked for, between a second and two hours, and half an hour when none is
/// asked for, as the tool text says: every second up to 7300, and the largest number.
#[test]
fn a_wait_is_the_one_asked_for() {
    let mut wrong = Vec::new();
    for asked in (0..=7300).chain([u64::MAX]) {
        let have = resolve_timeout(Some(asked)).as_secs();
        let right = match asked {
            0 => have == 1,
            1..=7200 => have == asked,
            _ => have == 7200,
        };
        if !right {
            wrong.push(format!("{asked}: {have}"));
        }
    }
    let default = resolve_timeout(None).as_secs();
    let schema = tool_schema();
    let text = schema["inputSchema"]["properties"]["timeout_secs"]["description"].as_str().unwrap();
    if default != 1800 || !text.contains("default 1800, max 7200") {
        wrong.push(format!("none: {default}, {text}"));
    }
    finish(7303, &wrong);
}

/// `--tools` offers exactly the tools it names in full: up to four pieces of names, blanks,
/// prefixes and other letter cases between commas.
#[test]
fn a_tools_list_offers_only_what_it_names() {
    let pieces = [
        ("CctuiAgent", Some(TOOL_NAME)),
        (" CctuiAgent\t", Some(TOOL_NAME)),
        ("CctuiAgentArchive", Some(ARCHIVE_TOOL_NAME)),
        ("CctuiPeers", Some(PEERS_TOOL_NAME)),
        ("", None),
        (" ", None),
        ("cctuiagent", None),
        ("CctuiAgen", None),
        ("é", None),
    ];
    let all = sequences(pieces.len(), 4);
    let mut wrong = Vec::new();
    for seq in &all {
        let list = seq.iter().map(|i| pieces[*i].0).collect::<Vec<_>>().join(",");
        let offered = Offered::parse(Some(&list));
        let named = |tool: &str| seq.iter().any(|i| pieces[*i].1 == Some(tool));
        if TOOL_NAMES.iter().any(|tool| offered.contains(tool) != named(tool)) {
            wrong.push(format!("{list:?}: {offered:?}"));
        }
    }
    finish(all.len(), &wrong);
}

const BY_FEATURE: [(Feature, &[&str]); 5] = [
    (
        Feature::ChildSessions,
        &["CctuiAgent", "CctuiAgentArchive", "CctuiAgentDetach", "CctuiAgentAnswer"],
    ),
    (Feature::Rooms, &["CctuiPeers", "CctuiSend", "CctuiHistory", "CctuiRoom"]),
    (Feature::Voice, &["CctuiSpeak"]),
    (Feature::Context, &["CctuiContext"]),
    (Feature::Automation, &["CctuiTimer", "CctuiSchedule"]),
];

/// A relay started with the argv for a feature set lists the tools of the features that are on
/// and no other: every choice of the five features with tools, the others all on or all off.
#[test]
fn the_argv_carries_the_offered_tools() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for start in [FeatureSet::none(), FeatureSet::all()] {
        for bits in 0..32_usize {
            cases += 1;
            let mut set = start;
            let mut off: Vec<&str> = Vec::new();
            for (i, (feature, tools)) in BY_FEATURE.iter().enumerate() {
                if (bits >> i) & 1 == 1 {
                    set = set.with(*feature);
                } else {
                    set = set.without(*feature);
                    off.extend(*tools);
                }
            }
            let want: Vec<&str> = TOOL_NAMES.into_iter().filter(|t| !off.contains(t)).collect();
            let arg = tools_arg(set);
            let argv = relay_argv("s 1", Path::new("/tmp/é.sock"), arg.as_deref());
            let config = mcp_config("/bin/d", "s 1", Path::new("/tmp/é.sock"), arg.as_deref());
            let after = |flag: &str| {
                argv.iter()
                    .position(|a| a == flag)
                    .and_then(|i| argv.get(i + 1))
                    .map(String::as_str)
            };
            let schemas = Offered::parse(after("--tools")).schemas();
            let listed: Vec<&str> = schemas.iter().filter_map(|s| s["name"].as_str()).collect();
            let right = listed == want
                && after("--session") == Some("s 1")
                && after("--sock") == Some("/tmp/é.sock")
                && config["mcpServers"]["cctui"]["args"] == json!(argv);
            if !right {
                wrong.push(format!("{set}: {argv:?} lists {listed:?}"));
            }
        }
    }
    finish(cases, &wrong);
}

/// The answer to a call on a relay whose daemon is away; `None` is a call that was sent on.
fn ask(offered: &Offered, id: &Value, params: &Value) -> Option<Value> {
    let request = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params });
    let gone = Path::new("/nonexistent/cctui-every-case.sock");
    handle_request("s1", gone, offered, &request, &Outbox::new())
}

/// The text of a refusal that carries `id`.
fn refusal(answer: Option<&Value>, id: &Value) -> Option<String> {
    let answer = answer.filter(|a| a["id"] == *id && a["result"]["isError"] == true)?;
    answer["result"]["content"][0]["text"].as_str().map(str::to_owned)
}

/// A tool that is unknown or switched off is refused at once, by name and under the call's own
/// id: every such tool and seven names that are none, for every kind of id.
#[test]
fn a_tool_not_offered_is_refused_by_name() {
    let offered = Offered::parse(Some("CctuiUsage,CctuiOutcome"));
    let off = TOOL_NAMES.into_iter().filter(|t| !["CctuiUsage", "CctuiOutcome"].contains(t));
    let unknown = ["", "cctuiusage", "CctuiUsage ", "CctuiUsag", "usage", "spawn_agent", "é"];
    let names: Vec<Value> = off.chain(unknown).map(Value::from).collect();
    let (mut cases, mut wrong) = (0, Vec::new());
    for id in [json!(0), json!(7), json!(-1), json!(""), json!("é"), Value::Null] {
        for name in names.iter().chain([&json!(5), &Value::Null, &json!(["CctuiUsage"])]) {
            cases += 1;
            let answer = ask(&offered, &id, &json!({ "name": name, "arguments": {} }));
            let text = refusal(answer.as_ref(), &id);
            if !text.is_some_and(|t| t.contains(name.as_str().unwrap_or_default())) {
                wrong.push(format!("{id} {name}: {answer:?}"));
            }
        }
    }
    finish(cases, &wrong);
}

/// The tools with their advertised arguments.
fn advertised() -> Vec<(String, serde_json::Map<String, Value>)> {
    tool_schemas()
        .iter()
        .map(|tool| {
            let arguments = tool["inputSchema"]["properties"].as_object().unwrap();
            (tool["name"].as_str().unwrap().to_owned(), arguments.clone())
        })
        .collect()
}

fn wrong_values(kind: &str) -> Vec<Value> {
    match kind {
        "string" => vec![json!(5), json!(true), json!({}), json!(["x"])],
        "integer" => {
            vec![json!("soon"), json!("1.5"), json!("-1"), json!(1.5), json!(-1), json!(true)]
        }
        "number" => vec![json!("5 $"), json!("NaN"), json!(true), json!([])],
        "boolean" => vec![json!("yes"), json!(1), json!([])],
        "array" => vec![json!(5), json!(true), json!({})],
        _ => vec![json!(5), json!("x"), json!([])],
    }
}

/// The ways to get one argument wrong, each with what its refusal has to say beside the name.
fn wrong_uses(key: &str, schema: &Value) -> Vec<(Value, String)> {
    let kind = schema["type"].as_str().unwrap();
    let mut uses: Vec<(Value, String)> = wrong_values(kind)
        .into_iter()
        .filter(|value| key != "after" || *value != json!(-1))
        .map(|value| (value, kind.to_owned()))
        .collect();
    if let Some(word) = schema["enum"].get(0).and_then(Value::as_str) {
        uses.push((json!("bogus"), word.to_owned()));
    }
    if let Some(item) = schema["items"]["type"].as_str() {
        uses.push((json!([5]), item.to_owned()));
    }
    match key {
        "match" => uses.push((json!({ "path": ["/w"] }), "path".to_owned())),
        "hook_rules" => {
            uses.push((json!([{ "event": "Stop", "cmd": "x" }]), "cmd".to_owned()));
            uses.push((json!([{ "event": "Start", "command": "x" }]), "SessionStart".to_owned()));
        }
        _ => {}
    }
    uses
}

/// An argument a tool does not take, or one of another type or outside its list, is refused by
/// name and with what is expected: every argument of every tool with each wrong kind of value,
/// three names it does not take, and arguments that are no object. A tool without arguments has
/// nothing to refuse.
#[test]
fn an_argument_the_tool_does_not_take_is_refused() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for (tool, arguments) in advertised().into_iter().filter(|(_, known)| !known.is_empty()) {
        let mut bad: Vec<(Value, String, String)> = Vec::new();
        for (key, value) in [("sessionId", json!("c1")), ("timeout", json!(60)), ("é", json!(true))]
        {
            let first = arguments.keys().next().map_or("none", String::as_str);
            if STRICT_TOOLS.contains(&tool.as_str()) {
                bad.push((json!({ key: value }), key.to_owned(), first.to_owned()));
            }
        }
        for (key, schema) in &arguments {
            for (value, expected) in wrong_uses(key, schema) {
                let named = if key == "match" && expected == "path" { &expected } else { key };
                bad.push((json!({ key: value }), named.clone(), expected.clone()));
            }
        }
        for args in [json!("{\"model\":\"m\"}"), json!(5), json!(["m"]), json!(true)] {
            bad.push((args, "arguments".to_owned(), "object".to_owned()));
        }
        for (args, named, expected) in bad {
            cases += 1;
            let params = json!({ "name": tool, "arguments": args });
            let answer = ask(&Offered::default(), &json!(1), &params);
            let text = refusal(answer.as_ref(), &json!(1)).unwrap_or_default();
            if !(text.contains(&named) && text.contains(&expected)) {
                wrong.push(format!("{tool} {args}: {answer:?}"));
            }
        }
    }
    finish(cases, &wrong);
}

/// The arguments the daemon gets for a call the client makes; `None` when it is refused.
fn sent_on(tool: &str, args: &Value) -> Option<Value> {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": tool, "arguments": args },
    });
    if handle_request("s1", &sock, &Offered::default(), &request, &Outbox::new()).is_some() {
        return None;
    }
    let (mut stream, _) = listener.accept().unwrap();
    let mut line = String::new();
    BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
    writeln!(stream, "{}", json!({ "ok": true, "result": "fine" })).unwrap();
    let sent: Value = serde_json::from_str(&line).unwrap();
    Some(sent["args"].clone())
}

/// What a client may write for one argument, and what the daemon has to get.
fn spellings(schema: &Value) -> Vec<(Value, Value)> {
    let words = schema["enum"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut all: Vec<(Value, Value)> = words
        .iter()
        .filter_map(Value::as_str)
        .flat_map(|word| {
            [word.to_owned(), word.to_uppercase(), format!(" {word}\n")].map(|w| (w, word))
        })
        .map(|(written, word)| (json!(written), json!(word)))
        .collect();
    let same = |value: Value| (value.clone(), value);
    match schema["type"].as_str().unwrap() {
        "string" if words.is_empty() => all.extend([same(json!(" é\n")), same(json!("5"))]),
        "integer" => all.extend([
            same(json!(60)),
            (json!("60"), json!(60)),
            (json!(60.0), json!(60)),
            (json!("60.0"), json!(60)),
            same(json!("")),
        ]),
        "boolean" => all.extend([
            same(json!(true)),
            (json!("true"), json!(true)),
            (json!(" false"), json!(false)),
        ]),
        "number" => all.extend([
            same(json!(1.5)),
            same(json!(2)),
            (json!("1.5"), json!(1.5)),
            (json!("2"), json!(2)),
        ]),
        _ => {}
    }
    all
}

/// Clean numbers in quotes, whole floats and other letter cases of a listed word arrive as the
/// schema writes them, and free text as it was: every argument, and the nested ones by hand.
#[test]
fn a_clean_spelling_is_understood() {
    let rule = |event: &str, wait: Value| {
        let rule = json!({ "event": event, "command": " x ", "timeout_secs": wait });
        json!({ "hook_rules": [rule] })
    };
    let from_show = json!({ "match": { "paths": ["/w"], "reach": "owner", "dispatch": true } });
    let mut calls = vec![
        (TOOL_NAME.to_owned(), rule("pretooluse", json!("5")), rule("PreToolUse", json!(5))),
        (
            HISTORY_TOOL_NAME.to_owned(),
            json!({ "roles": "user,tool" }),
            json!({ "roles": "user,tool" }),
        ),
        (CONTEXT_TOOL_NAME.to_owned(), from_show.clone(), from_show),
    ];
    for (tool, arguments) in advertised() {
        for (key, schema) in &arguments {
            for (written, meant) in spellings(schema) {
                calls.push((tool.clone(), json!({ key: written }), json!({ key: meant })));
            }
        }
    }
    let mut wrong = Vec::new();
    for (tool, written, meant) in &calls {
        let have = sent_on(tool, written);
        if have.as_ref() != Some(meant) {
            wrong.push(format!("{tool} {written}: {have:?}"));
        }
    }
    finish(calls.len(), &wrong);
}

/// What was understood before calls were checked still is: the field a client adds to every call,
/// for every tool, fillers for a tool or a call without arguments, and two values the schema does
/// not name.
#[test]
fn what_worked_unadvertised_still_works() {
    let mut calls: Vec<(&str, Value, Value)> = TOOL_NAMES
        .into_iter()
        .map(|tool| (tool, json!({ "wait_for_previous": true }), json!({})))
        .collect();
    for filler in [json!(""), json!([]), json!({ "random_string": "x" }), json!({ "": "" })] {
        calls.push((PEERS_TOOL_NAME, filler, json!({})));
    }
    calls.push((USAGE_TOOL_NAME, json!(" "), json!({})));
    calls.push((USAGE_TOOL_NAME, json!([]), json!({})));
    for tool in TOOL_NAMES.into_iter().filter(|tool| !STRICT_TOOLS.contains(tool)) {
        calls.push((tool, json!({ "sessionId": 5, "é": "x" }), json!({})));
    }
    let habit = json!({ "description": "x", "subagent_type": "y", "run_in_background": true });
    calls.push((TOOL_NAME, habit, json!({})));
    let from_start = json!({ "session_id": "c1", "after": -1 });
    calls.push((HISTORY_TOOL_NAME, from_start.clone(), from_start));
    let whip = json!({ "permission_mode": "whip" });
    calls.push((TOOL_NAME, whip.clone(), whip));
    let mut wrong = Vec::new();
    for (tool, written, meant) in &calls {
        let have = sent_on(tool, written);
        if have.as_ref() != Some(meant) {
            wrong.push(format!("{tool} {written}: {have:?}"));
        }
    }
    finish(calls.len(), &wrong);
}

fn right_value(schema: &Value) -> Value {
    match schema["type"].as_str().unwrap() {
        "string" => schema["enum"].get(0).cloned().unwrap_or_else(|| json!("日本")),
        "integer" => json!(60),
        "number" => json!(1.5),
        "boolean" => json!(false),
        "array" => json!([]),
        _ => json!({}),
    }
}

/// A call that keeps to the schema is sent on: every tool with all its arguments, all of them
/// null, none, no `arguments` at all and null for them.
#[test]
fn a_call_that_keeps_to_the_schema_is_sent_on() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for (tool, arguments) in advertised() {
        let all: serde_json::Map<String, Value> =
            arguments.iter().map(|(key, schema)| (key.clone(), right_value(schema))).collect();
        let empty: serde_json::Map<String, Value> =
            arguments.keys().map(|key| (key.clone(), Value::Null)).collect();
        for params in [
            json!({ "name": tool, "arguments": all }),
            json!({ "name": tool, "arguments": empty }),
            json!({ "name": tool, "arguments": {} }),
            json!({ "name": tool, "arguments": null }),
            json!({ "name": tool }),
        ] {
            cases += 1;
            if let Some(answer) = ask(&Offered::default(), &json!(1), &params) {
                wrong.push(format!("{params}: {answer}"));
            }
        }
    }
    finish(cases, &wrong);
}

struct Relayed {
    text: String,
    is_error: bool,
    requests: Vec<Value>,
}

/// One call to a daemon that hangs up on the first `drops` requests and answers the next one.
fn relay(drops: usize, kind: &str, args: &Value, peers: bool) -> Relayed {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let daemon = std::thread::spawn(move || {
        let mut requests = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            if line.is_empty() {
                return requests;
            }
            requests.push(serde_json::from_str(&line).unwrap());
            if requests.len() > drops {
                writeln!(stream, "{}", json!({ "ok": true, "result": "the answer" })).unwrap();
            }
        }
    });
    let reattach = Reattach { window: Duration::ZERO, peers };
    let (text, is_error) =
        call_daemon_with("s1", &sock, kind, args, None, &Outbox::new(), reattach);
    // A connection without a request ends the daemon.
    drop(UnixStream::connect(&sock).unwrap());
    Relayed { text, is_error, requests: daemon.join().unwrap() }
}

/// The daemon gets the call as it was made, with the wait of its kind: every tool, and for
/// `CctuiAgent` the waits around each limit.
#[test]
fn a_call_reaches_the_daemon_whole() {
    let mut calls = vec![(AGENT, json!({ "prompt": "é" }), 1800)];
    for (asked, want) in [(0, 1), (1, 1), (600, 600), (7200, 7200), (7201, 7200)] {
        calls.push((AGENT, json!({ "prompt": "go", "timeout_secs": asked }), want));
    }
    for tool in TOOL_NAMES {
        let kind = tool_kind(tool).unwrap();
        let want = match kind {
            AGENT => 5,
            "speak" => 120,
            _ => 30,
        };
        calls.push((kind, json!({ "timeout_secs": 5, "text": "日本 \"\n" }), want));
    }
    let mut wrong = Vec::new();
    for (kind, args, want) in &calls {
        let have = relay(0, kind, args, true);
        let request = json!({
            "kind": kind, "session_id": "s1", "args": args, "timeout_secs": want, "proto": 2,
        });
        if have.is_error || have.text != "the answer" || have.requests != [request] {
            wrong.push(format!("{kind} {args}: {} {:?}", have.text, have.requests));
        }
    }
    finish(calls.len(), &wrong);
}

const SESSIONS: [(Option<&str>, Option<&str>); 6] = [
    (None, None),
    (Some(""), None),
    (Some(" \t"), None),
    (Some("c1"), Some("c1")),
    (Some(" c1\n"), Some("c1")),
    (Some("日本"), Some("日本")),
];

const PROMPTS: [(Option<&str>, bool); 5] =
    [(None, false), (Some(""), false), (Some(" \n"), false), (Some("go"), true), (Some("é"), true)];

/// When the daemon hangs up, only a call that waits for a known child is repeated, and without a
/// prompt, so that nothing is asked twice: every spelling of the session id and the prompt.
#[test]
fn only_a_waiting_call_is_repeated() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for (session, child) in SESSIONS {
        for (prompt, asks) in PROMPTS {
            cases += 1;
            let mut args = json!({ "model": "m" });
            if let Some(session) = session {
                args["session_id"] = json!(session);
            }
            if let Some(prompt) = prompt {
                args["prompt"] = json!(prompt);
            }
            let have = relay(1, AGENT, &args, true);
            let again: Vec<&Value> = have.requests.iter().skip(1).map(|r| &r["args"]).collect();
            let right = match child {
                Some(child) if !asks => {
                    have.text == "the answer" && again == [&json!({ "session_id": child })]
                }
                Some(child) => {
                    again.is_empty()
                        && have.is_error
                        && have.text.contains(child)
                        && have.text.contains("send the prompt again")
                }
                None => again.is_empty() && have.is_error && have.text.contains("restart"),
            };
            if !right {
                wrong.push(format!("{args}: {} {again:?}", have.text));
            }
        }
    }
    finish(cases, &wrong);
}

/// A waiting call is repeated three times, then the text names the child to come back to: zero to
/// five hang-ups.
#[test]
fn a_waiting_call_is_repeated_three_times() {
    let mut wrong = Vec::new();
    for drops in 0..=5 {
        let have = relay(drops, AGENT, &json!({ "session_id": "c1" }), true);
        let sent = have.requests.len();
        let right = if drops <= 3 {
            have.text == "the answer" && !have.is_error && sent == drops + 1
        } else {
            have.is_error && sent == 4 && have.text.contains("session_id \"c1\" and no prompt")
        };
        if !right {
            wrong.push(format!("{drops}: {sent} sent, {}", have.text));
        }
    }
    finish(6, &wrong);
}

/// Without the peer tools the text of a lost call names none of them: a new child, a follow-up
/// and a waiting call.
#[test]
fn a_lost_call_names_only_offered_tools() {
    let mut wrong = Vec::new();
    for args in [
        json!({ "model": "m", "prompt": "go" }),
        json!({ "session_id": "c1", "prompt": "go" }),
        json!({ "session_id": "c1" }),
    ] {
        let have = relay(9, AGENT, &args, false);
        let (_, rooms) = BY_FEATURE[1];
        if !have.is_error || rooms.iter().any(|tool| have.text.contains(tool)) {
            wrong.push(format!("{args}: {}", have.text));
        }
    }
    finish(3, &wrong);
}

/// A lost call promises the answer of a child, and never that of a detached session, which is
/// not delivered here: with and without the peer tools.
#[test]
fn a_lost_detached_session_promises_no_answer() {
    let mut wrong = Vec::new();
    for detached in [false, true] {
        for peers in [false, true] {
            let args = json!({ "model": "m", "prompt": "go", "detached": detached });
            let have = relay(1, AGENT, &args, peers);
            if !have.is_error || have.text.contains("delivered to this session") == detached {
                wrong.push(format!("detached {detached}, peers {peers}: {}", have.text));
            }
        }
    }
    finish(4, &wrong);
}

/// How the relay reads `bytes` from a daemon that then hangs up, and the child they named.
fn read(bytes: &[u8]) -> (String, Option<String>) {
    let (relay, mut daemon) = UnixStream::pair().unwrap();
    daemon.write_all(bytes).unwrap();
    daemon.shutdown(std::net::Shutdown::Write).unwrap();
    let outbox = Outbox::new();
    let mut progress = Progress { token: None, outbox: &outbox, seq: 0 };
    let mut child = None;
    let wait = Duration::from_secs(5);
    let end = match exchange(&relay, &json!({}), wait, &mut progress, &mut child) {
        Exchange::Done(text, is_error) => format!("error {is_error}: {text}"),
        Exchange::Malformed => "malformed".to_owned(),
        Exchange::Lost { closed } => format!("lost, closed {closed}"),
    };
    (end, child)
}

/// The agent reads the daemon's result, or its error as an error, whatever came before, and the
/// last child named is kept: up to three progress frames before each kind of end.
#[test]
fn the_result_is_read_after_any_progress() {
    let frames = [
        (json!({ "progress": "x" }), None),
        (json!({ "progress": "é 日本", "child": "c1" }), Some("c1")),
        (json!({ "progress": "", "child": "" }), None),
        (json!({ "progress": "p", "child": "c2" }), Some("c2")),
    ];
    let ends = [
        (json!({ "ok": true, "result": "é\n\"日本\"" }).to_string(), "error false: é\n\"日本\""),
        (json!({ "ok": true, "result": "r", "error": "e" }).to_string(), "error false: r"),
        (json!({ "ok": true }).to_string(), "error false: no output"),
        (json!({ "ok": false, "error": "é" }).to_string(), "error true: é"),
        (json!({ "error": "e" }).to_string(), "error true: e"),
        (json!({ "ok": "true", "result": "r" }).to_string(), "error true: no output"),
        ("no json".to_owned(), "malformed"),
        (String::new(), "lost, closed true"),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    for seq in sequences(frames.len(), 3) {
        let lines: Vec<String> = seq.iter().map(|i| format!("{}\n", frames[*i].0)).collect();
        let before = lines.concat();
        let child = seq.iter().rev().find_map(|i| frames[*i].1);
        for (end, want) in &ends {
            cases += 1;
            let have = read(format!("{before}{end}\n").as_bytes());
            if have.0 != *want || have.1.as_deref() != child {
                wrong.push(format!("{before}{end}: {have:?}"));
            }
        }
    }
    finish(cases, &wrong);
}

/// A daemon that goes away in the middle of a line is a lost connection, which is worth another
/// try, and half a line is no answer: a progress frame and a result, cut at every byte.
#[test]
fn half_a_line_is_a_lost_connection() {
    let first = json!({ "progress": "é", "child": "c1" }).to_string();
    let last = json!({ "ok": true, "result": "é \"日本\" \\ {}" }).to_string();
    let whole = format!("{first}\n{last}\n");
    let mut wrong = Vec::new();
    for cut in 0..=whole.len() {
        let have = read(&whole.as_bytes()[..cut]);
        let answered = cut + 1 >= whole.len();
        let want = if answered { "error false: é \"日本\" \\ {}" } else { "lost, closed true" };
        let child = (cut >= first.len()).then_some("c1");
        if have.0 != want || have.1.as_deref() != child {
            wrong.push(format!("cut at {cut}: {have:?}"));
        }
    }
    finish(whole.len() + 1, &wrong);
}

/// A progress notification carries the client's own token, and none is sent for a null or
/// missing one: every kind of token.
#[test]
fn progress_carries_the_clients_token() {
    let tokens = [json!(0), json!(7), json!(""), json!("é"), Value::Null];
    let mut wrong = Vec::new();
    for token in &tokens {
        let have = progress_token(&json!({ "params": { "_meta": { "progressToken": token } } }));
        let sent = have.as_ref().map(|t| progress_notification(t, 3, "日本"));
        let right = sent.as_ref().map_or_else(
            || token.is_null(),
            |s| {
                let want = json!({ "progressToken": token, "progress": 3, "message": "日本" });
                s["params"] == want && s.get("id").is_none() && !token.is_null()
            },
        );
        if !right {
            wrong.push(format!("{token}: {sent:?}"));
        }
    }
    if progress_token(&json!({ "params": {} })).is_some() {
        wrong.push("no token".to_owned());
    }
    finish(tokens.len() + 1, &wrong);
}

/// A line that is no JSON is answered under its own id, not one from inside the call, and a
/// readable line is read whole: five kinds of damage and none, four ids and no id, before and
/// after the call.
#[test]
fn a_broken_line_is_answered_under_its_id() {
    let damages: [(&[u8], bool); 6] = [
        (b"\\ud83d\\ude00", true),
        (b"\\ud83d", false),
        (b"\\ude00", false),
        (b"\\x", false),
        (b"\xff", false),
        (b"\t", false),
    ];
    let ids = [json!(0), json!(7), json!("é"), json!("a\"b"), Value::Null];
    let (mut cases, mut wrong) = (0, Vec::new());
    for (damage, readable) in damages {
        for id in &ids {
            for first in [true, false] {
                cases += 1;
                let field = if id.is_null() { String::new() } else { format!("\"id\":{id}") };
                let call = r#""method":"tools/call","params":{"id":99,"x":"\"id\":5, "#;
                let mut line = Vec::from(*b"{");
                if first && !field.is_empty() {
                    line.extend(format!("{field},").bytes());
                }
                line.extend(call.bytes());
                line.extend(damage);
                line.extend(b"\"}");
                if !first && !field.is_empty() {
                    line.extend(format!(",{field}").bytes());
                }
                line.extend(b"}\n");
                let have = read_request(&line);
                let right = match &have {
                    Ok(request) => readable && request.get("id").unwrap_or(&Value::Null) == id,
                    Err(answer) => {
                        !readable && answer["id"] == *id && answer["error"]["code"] == -32700
                    }
                };
                if !right {
                    wrong.push(format!("{}: {have:?}", String::from_utf8_lossy(&line)));
                }
            }
        }
    }
    finish(cases, &wrong);
}

/// An unreadable line gets an answer only when its id is known: an error under no id is no answer
/// to any call.
#[test]
fn an_unreadable_line_without_an_id_is_skipped() {
    let answer = |line: &str| {
        let gone = Path::new("/nonexistent/cctui-every-case.sock");
        answer_line("s1", gone, &Offered::default(), line.as_bytes(), &Outbox::new())
    };
    let mut wrong = Vec::new();
    for line in ["no json", "{", r#"{"id":1"#, r#"{"method":"notifications/x","params":"\x"}"#] {
        if let Some(have) = answer(line) {
            wrong.push(format!("{line}: {have}"));
        }
    }
    if answer(r#"{"id":1,"x":"\x"}"#).is_none_or(|have| have["id"] != 1) {
        wrong.push("a known id".to_owned());
    }
    finish(5, &wrong);
}

/// A line cut short is never read as a request, and its answer has the right id or none: a call
/// cut at every byte.
#[test]
fn a_cut_line_never_answers_another_call() {
    let head = r#"{"jsonrpc":"2.0","id":123"#;
    let whole = format!("{head},\"params\":{{\"id\":9,\"x\":\"é\"}}}}");
    let mut wrong = Vec::new();
    for cut in 0..whole.len() {
        let have = read_request(&whole.as_bytes()[..cut]);
        let want = if cut > head.len() { json!(123) } else { Value::Null };
        if !have.as_ref().is_err_and(|answer| answer["id"] == want) {
            wrong.push(format!("cut at {cut}: {have:?}"));
        }
    }
    if read_request(whole.as_bytes()).is_err() {
        wrong.push("the whole line".to_owned());
    }
    finish(whole.len() + 1, &wrong);
}
