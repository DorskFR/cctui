//! Every short transcript, sliced at every message in every way.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// What the user typed.
    Prompt,
    /// A reply sent through cctui: claude marks it `isMeta` too.
    Reply,
    /// Another session's message, `isMeta` as well.
    Peer,
    /// A user line claude wrote itself: a skill's text, a stop hook's answer.
    Injected,
    Text,
    /// A tool call; right behind a `Text` it is a second line of the same message.
    Call,
    TextAndCall,
    /// The result of the last call that has none yet.
    Result,
    /// A file or hook output claude puts into the chain.
    Attachment,
}

const STEPS: [Step; 9] = [
    Step::Prompt,
    Step::Reply,
    Step::Peer,
    Step::Injected,
    Step::Text,
    Step::Call,
    Step::TextAndCall,
    Step::Result,
    Step::Attachment,
];

impl Step {
    /// Somebody wrote to claude: a turn starts.
    const fn is_message(self) -> bool {
        matches!(self, Self::Prompt | Self::Reply | Self::Peer)
    }
}

struct Line {
    step: Step,
    message: Option<String>,
    /// The call this line makes or answers.
    call: Option<usize>,
    value: Value,
}

/// The transcript of `steps`, `None` when a result has no call to answer.
fn transcript(steps: &[Step]) -> Option<Vec<Line>> {
    let mut open = Vec::new();
    let mut lines: Vec<Line> = Vec::new();
    for (i, &step) in steps.iter().enumerate() {
        let say = json!({ "type": "text", "text": format!("say{i}") });
        let tool =
            json!({ "type": "tool_use", "id": format!("t{i}"), "name": "Bash", "input": {} });
        let same = lines.last().filter(|l| step == Step::Call && l.step == Step::Text);
        let message = same.map_or_else(|| Some(format!("m{i}")), |l| l.message.clone());
        let (kind, message, call, content) = match step {
            Step::Prompt | Step::Reply => ("user", None, None, json!(format!("say{i}"))),
            Step::Peer => {
                let text = format!("Another session sent a message:\n<system-reminder>say{i}");
                ("user", None, None, json!(text))
            }
            Step::Injected => ("user", None, None, json!(format!("Stop hook feedback:\nsay{i}"))),
            Step::Text => ("assistant", message, None, json!([say])),
            Step::Call => ("assistant", message, Some(i), json!([tool])),
            Step::TextAndCall => ("assistant", message, Some(i), json!([say, tool])),
            Step::Result => {
                let call: usize = open.pop()?;
                let result = json!({
                    "type": "tool_result", "tool_use_id": format!("t{call}"), "content": "ok"
                });
                ("user", None, Some(call), json!([result]))
            }
            Step::Attachment => ("attachment", None, None, json!([say])),
        };
        if matches!(step, Step::Call | Step::TextAndCall) {
            open.push(i);
        }
        let mut value = json!({
            "type": kind, "uuid": format!("u{i}"), "parentUuid": "elsewhere",
            "sessionId": "parent", "session_id": "parent",
            "message": { "id": message, "content": content },
        });
        if matches!(step, Step::Reply | Step::Peer | Step::Injected) {
            value["isMeta"] = json!(true);
        }
        if step == Step::Peer {
            value["origin"] = json!({ "kind": "peer" });
        }
        lines.push(Line { step, message, call, value });
    }
    Some(lines)
}

/// The uuids a slice of the lines `keep` chooses has to hold: no attachment of a turn left out,
/// nothing before the first user line, no call without its result and no result without its call.
fn expected(lines: &[Line], keep: impl Fn(usize) -> bool) -> Vec<String> {
    let chosen: Vec<(usize, &Line)> = lines
        .iter()
        .enumerate()
        .filter(|(i, line)| line.step != Step::Attachment && keep(*i))
        .skip_while(|(_, line)| !line.step.is_message() && line.step != Step::Injected)
        .collect();
    let paired = |line: &Line| {
        let is_result = line.step == Step::Result;
        chosen.iter().any(|(_, l)| l.call == line.call && (l.step == Step::Result) != is_result)
    };
    chosen
        .iter()
        .filter(|(_, l)| !matches!(l.step, Step::Call | Step::Result) || paired(l))
        .map(|(i, _)| format!("u{i}"))
        .collect()
}

/// What is wrong with a slice that has to hold the lines `want` behind the header.
fn fault(got: anyhow::Result<Vec<Value>>, want: &[String]) -> Option<&'static str> {
    let Ok(got) = got else { return (!want.is_empty()).then_some("refused") };
    if want.is_empty() {
        return Some("not refused");
    }
    let text = |line: &Value, key: &str| line[key].as_str().map(str::to_owned);
    let Some((header, lines)) = got.split_first() else { return Some("empty") };
    if text(header, "type").as_deref() != Some("custom-title") {
        return Some("no header");
    }
    let uuids: Vec<String> = lines.iter().filter_map(|l| text(l, "uuid")).collect();
    if uuids != want {
        return Some("wrong lines");
    }
    let mut calls = Vec::new();
    let mut results = Vec::new();
    let mut parent = None;
    for line in lines {
        if line.get("parentUuid").is_none() || text(line, "parentUuid") != parent {
            return Some("broken chain");
        }
        parent = text(line, "uuid");
        let content = &line["message"]["content"];
        let blocks = content.as_array().cloned().unwrap_or_default();
        if content.as_str().is_none() && blocks.is_empty() {
            return Some("empty line");
        }
        calls.extend(blocks.iter().filter_map(|b| text(b, "id")));
        results.extend(blocks.iter().filter_map(|b| text(b, "tool_use_id")));
    }
    calls.sort_unstable();
    results.sort_unstable();
    if calls != results {
        return Some("half a tool pair");
    }
    got.iter()
        .any(|l| l["sessionId"] != "child" || l.get("session_id").is_some_and(|s| s != "child"))
        .then_some("the parent's session id")
}

/// Every transcript that starts with a header and a prompt and goes on with up to 4 of 9 steps.
fn transcripts() -> Vec<(Vec<Step>, Vec<Line>)> {
    let mut all = vec![vec![Step::Prompt]];
    let mut from = 0;
    for _ in 0..4 {
        let to = all.len();
        for i in from..to {
            for step in STEPS {
                let mut next = all[i].clone();
                next.push(step);
                all.push(next);
            }
        }
        from = to;
    }
    all.into_iter().filter_map(|steps| transcript(&steps).map(|lines| (steps, lines))).collect()
}

fn sliced(lines: &[Line], mode: ForkMode, ids: &[&str]) -> anyhow::Result<Vec<Value>> {
    let header = json!({ "type": "custom-title", "customTitle": "x", "sessionId": "parent" });
    let all: Vec<Value> =
        std::iter::once(header).chain(lines.iter().map(|l| l.value.clone())).collect();
    let extract = ForkExtract {
        mode,
        anchor_message_id: ids.first().map(|id| (*id).to_owned()),
        selected_message_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
    };
    slice_transcript(&all, &extract, "child")
}

fn message_ids(lines: &[Line]) -> Vec<&str> {
    let mut ids: Vec<&str> = lines.iter().filter_map(|l| l.message.as_deref()).collect();
    ids.dedup();
    ids
}

fn report(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// "Up to" keeps all lines to the end of the message, "after" the lines behind it from the first
/// user line on, both in order, linked, with whole tool pairs, or refuse when nothing is left.
#[test]
fn a_cut_keeps_one_side_and_no_more() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (steps, lines) in transcripts() {
        for id in message_ids(&lines) {
            let last = lines.iter().rposition(|l| l.message.as_deref() == Some(id)).unwrap_or(0);
            for (mode, want) in [
                (ForkMode::UpTo, expected(&lines, |i| i <= last)),
                (ForkMode::After, expected(&lines, |i| i > last)),
            ] {
                cases += 1;
                if let Some(fault) = fault(sliced(&lines, mode, &[id]), &want) {
                    wrong.push(format!("{mode:?} {id} of {steps:?}: {fault}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// A selection keeps every turn that has a selected message, from its prompt to the next prompt,
/// and nothing of another: every set of messages of every transcript.
#[test]
fn a_selection_keeps_whole_turns() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (steps, lines) in transcripts() {
        let turn = |i: usize| lines[..=i].iter().filter(|l| l.step.is_message()).count();
        let ids = message_ids(&lines);
        for set in 1..1_usize << ids.len() {
            cases += 1;
            let chosen: Vec<&str> = ids
                .iter()
                .enumerate()
                .filter(|(i, _)| set & (1_usize << i) != 0)
                .map(|(_, id)| *id)
                .collect();
            let turns: Vec<usize> = (0..lines.len())
                .filter(|&i| lines[i].message.as_deref().is_some_and(|m| chosen.contains(&m)))
                .map(turn)
                .collect();
            let want = expected(&lines, |i| turns.contains(&turn(i)));
            if let Some(fault) = fault(sliced(&lines, ForkMode::Selected, &chosen), &want) {
                wrong.push(format!("{chosen:?} of {steps:?}: {fault}"));
            }
        }
    }
    report(cases, &wrong);
}

/// A slice of nothing, or of a message that isn't there, is refused.
#[test]
fn a_slice_of_nothing_is_refused() {
    let lines = transcript(&[Step::Prompt, Step::Text]).unwrap_or_default();
    let mut wrong = Vec::new();
    let choices: [&[&str]; 4] = [&[], &["m9"], &[""], &["u1"]];
    for mode in [ForkMode::UpTo, ForkMode::After, ForkMode::Selected] {
        for ids in choices {
            if sliced(&lines, mode, ids).is_ok() {
                wrong.push(format!("{mode:?} {ids:?}"));
            }
        }
    }
    report(12, &wrong);
}
