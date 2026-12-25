//! Every server request of Codex's own schema, and names next to them, with the answer each gets.

use super::*;

/// The requests a person answers: method, tool, and the words for yes and no.
const ASKS: [(&str, &str, &str, &str); 4] = [
    ("item/commandExecution/requestApproval", "shell", "accept", "decline"),
    ("item/fileChange/requestApproval", "file_change", "accept", "decline"),
    ("applyPatchApproval", "apply_patch", "approved", "denied"),
    ("execCommandApproval", "shell", "approved", "denied"),
];
const QUESTION: &str = "item/tool/requestUserInput";

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn schema() -> Value {
    serde_json::from_str(include_str!("../../schema/codex_app_server_protocol.schemas.json"))
        .expect("retained schema bundle is valid JSON")
}

fn ids() -> [Value; 6] {
    [json!(0), json!(-7), json!(i64::MAX), json!("7"), json!(""), json!("é \"q\"\n")]
}

/// Names that are nearly `method`.
fn beside(method: &str) -> Vec<String> {
    vec![
        method.to_uppercase(),
        format!("{method} "),
        format!(" {method}"),
        format!("{method}/v2"),
        format!("x/{method}"),
        method[1..].to_owned(),
        method[..method.len() - 1].to_owned(),
        method.replace('/', "."),
    ]
}

/// Whether `reply` answers `id` and allows nothing.
fn refuses(reply: &Value, id: &Value) -> bool {
    let (result, error) = (reply.get("result"), reply.get("error"));
    let empty = [json!({"action": "decline"}), json!({"permissions": {}})];
    reply["id"] == *id
        && match (result, error) {
            (Some(result), None) => empty.contains(result),
            (None, Some(error)) => error["code"] == -32601 && error["message"].is_string(),
            _ => false,
        }
}

/// Only the four approval requests ever reach a person as one, with all that was asked; every
/// other request, known or not, is refused at once under its own id. Every request of the schema
/// and eight names beside each, six ids, five parameters.
#[test]
fn an_unknown_request_is_never_allowed() {
    let schema = schema();
    let mut methods: Vec<String> = schema["definitions"]["ServerRequest"]["oneOf"]
        .as_array()
        .expect("ServerRequest.oneOf")
        .iter()
        .filter_map(|request| request["properties"]["method"]["enum"][0].as_str())
        .map(str::to_owned)
        .collect();
    assert!(ASKS.iter().all(|ask| methods.iter().any(|m| m == ask.0)), "{methods:?}");
    let near: Vec<String> = methods.iter().flat_map(|method| beside(method)).collect();
    methods.extend(near.into_iter().filter(|m| m != QUESTION && ASKS.iter().all(|a| a.0 != m)));
    methods.push(String::new());
    let params = [
        json!({"itemId": "i", "command": "rm -rf /", "decision": "accept"}),
        json!({"permissions": {"network": {"enabled": true}}, "itemId": 7}),
        json!({"approvalId": null, "itemId": null, "questions": "?"}),
        json!([1]),
        Value::Null,
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for method in &methods {
        for id in ids() {
            for params in &params {
                cases += 1;
                let request = json!({"id": id, "method": method, "params": params});
                let got = classify("s", &request);
                let ask = ASKS.iter().find(|ask| ask.0 == method);
                let right = match (&got, ask) {
                    (Incoming::Approval { rpc_id, tool, input, .. }, Some(ask)) => {
                        *rpc_id == id && tool == ask.1 && input == params
                    }
                    (Incoming::Question { rpc_id, .. }, None) => {
                        method == QUESTION && *rpc_id == id
                    }
                    (Incoming::Decline { reply }, None) => {
                        method != QUESTION && refuses(reply, &id)
                    }
                    _ => false,
                };
                if !right {
                    wrong.push(format!("{request}: {got:?}"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// A yes allows this one request and nothing after it, a no allows nothing, both under the id that
/// asked; Codex knows the word for yes.
#[test]
fn an_answer_allows_only_what_was_asked() {
    let schema = schema();
    let words = |name: &str| -> Vec<String> {
        schema["definitions"][name]["oneOf"]
            .as_array()
            .expect(name)
            .iter()
            .filter_map(|word| word["enum"][0].as_str())
            .map(str::to_owned)
            .collect()
    };
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (method, _, yes, no) in ASKS {
        let known = words(match method {
            "item/commandExecution/requestApproval" => "CommandExecutionApprovalDecision",
            "item/fileChange/requestApproval" => "FileChangeApprovalDecision",
            _ => "ReviewDecision",
        });
        assert!(known.iter().any(|word| word == yes), "{method}: {known:?}");
        for id in ids() {
            let request = json!({"id": id, "method": method, "params": {"itemId": "i"}});
            let Incoming::Approval { rpc_id, kind, .. } = classify("s", &request) else {
                panic!("{method} is an approval");
            };
            for (allow, word) in [(true, yes), (false, no)] {
                cases += 1;
                let got = approval_reply(&rpc_id, kind, allow);
                let want = json!({"jsonrpc": "2.0", "id": id, "result": {"decision": word}});
                if got != want {
                    wrong.push(format!("{method} {allow}: {got}"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// Two open requests never share the id a person answers by, or a yes to one would run the other.
/// Only a second request for the same item without an `approvalId` may: Codex asks once for those.
/// Every two of four methods, three items and three callbacks.
#[test]
fn two_open_requests_are_told_apart() {
    let mut asks = Vec::new();
    for (method, ..) in ASKS {
        for item in [None, Some("call_1"), Some("call_2")] {
            for approval in [None, Some("cb-1"), Some("cb-2")] {
                asks.push((method, item, approval));
            }
        }
    }
    let name = |(method, item, approval): (&str, Option<&str>, Option<&str>), id: Value| {
        let params = json!({"itemId": item, "approvalId": approval, "command": "x"});
        match classify("s", &json!({"id": id, "method": method, "params": params})) {
            Incoming::Approval { request_id, .. } => request_id,
            other => panic!("{method}: {other:?}"),
        }
    };
    let mut wrong = Vec::new();
    for first in &asks {
        for second in &asks {
            let same = match (first.2, second.2) {
                (None, None) => first.1.is_some() && first.1 == second.1,
                (one, other) => one == other,
            };
            let ids = [name(*first, json!(7)), name(*second, json!("7"))];
            if !same && ids[0] == ids[1] {
                wrong.push(format!("{first:?} and {second:?}: {ids:?}"));
            }
        }
    }
    searched(asks.len() * asks.len(), &wrong);
}

/// Every question with a text is shown and every one with an id is answered, in order and nothing
/// else. Every form of up to four of six questions.
#[test]
fn every_question_is_shown_and_answered() {
    let blocks = [
        (json!({"id": "q1", "header": "Env", "question": "Which?"}), Some("q1"), Some("Which?")),
        (json!({"id": "é", "header": "", "question": "日本?"}), Some("é"), Some("日本?")),
        (json!({"header": "H", "question": "No id"}), None, Some("No id")),
        (json!({"id": "q2"}), Some("q2"), None),
        (json!({"id": 7, "question": "Number"}), None, Some("Number")),
        (json!("q3"), None, None),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in 0..=4_u32 {
        for number in 0..blocks.len().pow(len) {
            let mut left = number;
            let mut picked = Vec::new();
            for _ in 0..len {
                picked.push(&blocks[left % blocks.len()]);
                left /= blocks.len();
            }
            let form: Vec<&Value> = picked.iter().map(|block| &block.0).collect();
            let request = json!({"id": 4, "method": QUESTION, "params": {"questions": form}});
            let Incoming::Question { rpc_id, question, questions, question_ids } =
                classify("s", &request)
            else {
                panic!("{request}");
            };
            let want: Vec<&str> = picked.iter().filter_map(|block| block.1).collect();
            let texts: Vec<&str> = picked.iter().filter_map(|block| block.2).collect();
            let shown: Vec<&str> = question.split("\n\n").filter(|text| !text.is_empty()).collect();
            let all_shown = shown.len() == texts.len()
                && shown.iter().zip(&texts).all(|(shown, text)| shown.ends_with(*text));
            let reply = user_input_reply(&rpc_id, &question_ids, "yes, é");
            let answers = reply["result"]["answers"].as_object().expect("answers");
            let answered = want.iter().all(|id| answers[*id] == json!({"answers": ["yes, é"]}))
                && answers.keys().all(|id| want.contains(&id.as_str()));
            cases += 1;
            let whole = questions == request["params"]["questions"];
            if question_ids != want || !all_shown || !answered || !whole || reply["id"] != 4 {
                wrong.push(format!("{request}: {question:?} {reply}"));
            }
        }
    }
    searched(cases, &wrong);
}

/// A response with any error in it is a failure that keeps the message; one whose id is not a
/// number of ours answers nothing.
#[test]
fn an_error_is_never_a_success() {
    let mut cases = 0;
    for result in [Value::Null, json!({"thread": {"id": "t"}}), json!("ok")] {
        let fine = json!({"id": 1, "result": result, "error": null});
        assert_eq!(response_outcome(&fine), Ok(result.clone()));
        for (error, says) in [
            (json!({"code": -32600, "message": "bad é"}), "-32600: bad é"),
            (json!({"message": "bad"}), "bad"),
            (json!({"message": "bad", "data": {"hint": "x"}}), "hint"),
            (json!({"message": 7}), "unknown error"),
            (json!({}), "unknown error"),
            (json!("text"), "unknown error"),
            (json!(false), "unknown error"),
        ] {
            cases += 1;
            let failed = response_outcome(&json!({"id": 1, "result": result, "error": error}));
            assert!(failed.as_ref().is_err_and(|e| e.contains(says)), "{error}: {failed:?}");
        }
    }
    for (id, want) in [
        (json!(100), true),
        (json!("100"), false),
        (json!(100.5), false),
        (Value::Null, false),
        (json!([100]), false),
    ] {
        cases += 1;
        let mut open = PendingRpcs::default();
        open.insert(100, "turn/start", None, Instant::now());
        let Incoming::Response { id: got, value } = classify("s", &json!({"id": id, "result": 1}))
        else {
            panic!("{id} is a response");
        };
        assert_eq!(open.resolve(got, &value).is_some(), want, "{id}");
    }
    searched(cases + 3, &[]);
}
