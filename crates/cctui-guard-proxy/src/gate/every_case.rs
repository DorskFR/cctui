//! Every shape of a GraphQL document, every spelling of a REST call and every short push, against
//! the built-in gates: what is refused depends on what a request does, never on how it is written.

use super::*;
use serde_json::json;

const GATES: [HumanGate; 2] = [HumanGate::NoPush, HumanGate::DraftPrOnly];

fn policy(gate: HumanGate) -> GatePolicy {
    GatePolicy::new(Gate::Declared(gate), &["release".to_owned()])
}

fn review(gate: &GatePolicy, host: &str, method: &str, target: &str, body: &[u8]) -> Review {
    let head = format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\n\r\n");
    match gate.review_head(host, head.as_bytes()) {
        Review::NeedBody => gate.review_body(host, head.as_bytes(), body, true),
        verdict => verdict,
    }
}

fn graphql(gate: &GatePolicy, query: &str) -> bool {
    let body =
        json!({ "query": query, "operationName": "x", "variables": { "i": { "body": "b" } } });
    review(gate, "api.github.com", "POST", "/graphql", body.to_string().as_bytes()) == Review::Allow
}

/// One field set of an operation, and whether it holds a mutation no gate allows.
const FIELDS: [(&str, bool); 9] = [
    ("addComment(input: $i) { id }", false),
    ("a: addComment(input: $i) { mergePullRequest }", false),
    ("addComment(input: { body: \"} mergePullRequest\" }) { id }", false),
    ("mergePullRequest(input: $i) { id }", true),
    ("addComment: mergePullRequest(input: $i) { id }", true),
    ("addComment(input: $i) { id } mergePullRequest(input: $i) { id }", true),
    ("addComment(input: $i) @skip(if: true) mergePullRequest { id }", true),
    ("addComment(body: \"\"\"\\\"\"\" } \"\"\") { id } b: deleteRef(input: $i) { id }", true),
    ("... { mergePullRequest(input: $i) { id } }", true),
];

/// A mutation outside the list is refused in every document that can carry it: whatever the
/// operation is called, whatever stands around it.
#[test]
fn a_mutation_is_reviewed_in_every_document_that_can_carry_it() {
    let gates = GATES.map(policy);
    let mut cases = 0;
    let gaps = [" ", "\r\n", ",", " # } {\n", " # \" {\r", "\u{feff}"];
    let names = ["", "x", "query", "mutation", "fragment"];
    let tails = ["", "($i: I = { b: \"}) {\" }, $j: [I!])", "@d(q: { mutation: 1 })"];
    for kind in ["", "query", "mutation", "subscription"] {
        for name in names {
            if kind.is_empty() && !name.is_empty() {
                continue;
            }
            for tail in tails {
                for gap in gaps {
                    for (fields, outside) in FIELDS {
                        let op = format!("{kind}{gap}{name}{gap}{tail}{gap}{{{gap}{fields}{gap}}}");
                        let refused = kind == "mutation" && outside;
                        for text in [
                            op.clone(),
                            format!("query q {{ viewer {{ login }} }}{gap}{op}"),
                            format!("{op}{gap}query q {{ viewer {{ login }} }}"),
                            format!("fragment mutation on User {{ id }}{gap}{op}"),
                        ] {
                            cases += 1;
                            assert_eq!(graphql(&gates[cases % 2], &text), !refused, "{text:?}");
                        }
                    }
                }
            }
        }
    }
    for unread in [
        "mutation { addComment",
        "mutation { a } }",
        "mutation ( { a }",
        "{ a(b: \"c) }",
        "{ a(b: \"c\rd\") }",
    ] {
        assert!(!graphql(&gates[0], unread), "{unread:?} cannot be read");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The same call in every spelling GitHub routes alike.
fn spellings(path: &str) -> Vec<String> {
    let mut out = vec![
        path.to_owned(),
        path.to_uppercase(),
        path.replace('/', "//"),
        format!("{path}/"),
        format!("{path}?a=b"),
        path.replace('/', "/%2F").replacen("/%2F", "/", 1),
    ];
    for (i, c) in path.char_indices().skip(1).filter(|(_, c)| c.is_ascii_alphanumeric()) {
        out.push(format!("{}%{:02x}{}", &path[..i], c as u8, &path[i + 1..]));
    }
    out
}

/// What each gate says about a call: `(method, path, body, under noPush, under draftPrOnly)`.
const CALLS: [(&str, &str, &str, bool, bool); 40] = [
    ("GET", "", "", true, true),
    ("DELETE", "", "", false, false),
    ("PATCH", "", r#"{"default_branch":"x"}"#, false, false),
    ("POST", "/pulls", r#"{"draft":true}"#, true, true),
    ("POST", "/pulls", r#"{"draft":false}"#, true, false),
    ("POST", "/pulls", r#"{"draft":"true"}"#, true, false),
    ("POST", "/pulls", "[]", true, false),
    ("PATCH", "/pulls/7", r#"{"title":"t","body":"b"}"#, true, true),
    ("PATCH", "/pulls/7", r#"{"title":"t","state":"closed"}"#, false, false),
    ("PATCH", "/pulls/7", r#"{"base":"main"}"#, false, false),
    ("PUT", "/pulls/7/merge", "{}", false, false),
    ("PUT", "/pulls/7/update-branch", "{}", false, true),
    ("POST", "/pulls/7/reviews", "{}", true, true),
    ("POST", "/issues/7/comments", "{}", true, true),
    ("DELETE", "/issues/comments/7", "", true, true),
    ("POST", "/issues/7/labels", "{}", true, true),
    ("DELETE", "/issues/7", "", false, false),
    ("POST", "/git/commits", "{}", true, true),
    ("POST", "/git/refs", r#"{"ref":"refs/heads/topic"}"#, false, true),
    ("POST", "/git/refs", r#"{"ref":"refs/heads/main"}"#, false, false),
    ("POST", "/git/refs", r#"{"ref":"refs/heads/Release"}"#, false, false),
    ("POST", "/git/refs", r#"{"ref":"refs/tags/v1"}"#, false, false),
    ("POST", "/git/refs", "{}", false, false),
    ("PATCH", "/git/refs/heads/topic", "{}", false, true),
    ("DELETE", "/git/refs/heads/a/b", "", false, true),
    ("PATCH", "/git/refs/heads/main", "{}", false, false),
    ("DELETE", "/git/refs/heads/master", "", false, false),
    ("PATCH", "/git/refs/heads", "{}", false, false),
    ("PATCH", "/git/refs/tags/v1", "{}", false, false),
    ("PUT", "/contents/a.txt", r#"{"branch":"topic"}"#, false, true),
    ("PUT", "/contents/a.txt", r#"{"branch":"refs/heads/trunk"}"#, false, false),
    ("PUT", "/contents/a.txt", "{}", false, false),
    ("DELETE", "/contents/a/b", r#"{"branch":""}"#, false, false),
    ("POST", "/merges", r#"{"base":"topic"}"#, false, true),
    ("POST", "/merges", r#"{"base":"main"}"#, false, false),
    ("POST", "/merge-upstream", r#"{"branch":"release"}"#, false, false),
    ("POST", "/releases", "{}", false, false),
    ("POST", "/actions/workflows/ci.yml/dispatches", "{}", false, false),
    ("PUT", "/actions/secrets/x", "{}", false, false),
    ("PUT", "/collaborators/x", "{}", false, false),
];

#[test]
fn a_call_is_judged_by_what_it_does_in_every_spelling() {
    let gates = GATES.map(policy);
    let mut cases = 0;
    for (method, path, body, no_push, draft_only) in CALLS {
        for repo in ["/repos/o/r", "/repositories/42"] {
            for target in spellings(&format!("{repo}{path}")) {
                for method in [method.to_owned(), method.to_lowercase()] {
                    for (gate, allowed) in gates.iter().zip([no_push, draft_only]) {
                        cases += 1;
                        let got = review(gate, "api.github.com", &method, &target, body.as_bytes());
                        let ctx = format!("{method} {target} {body}: {got:?}");
                        // A percent-encoded letter keeps its case, a branch in the path as well.
                        assert_eq!(got == Review::Allow, allowed, "{ctx}");
                        assert_ne!(got, Review::NeedBody, "{ctx}");
                    }
                }
            }
        }
    }
    for odd in [
        "repos/o/r",
        "http://api.github.com/x",
        "/repos/o/./r",
        "/repos/%2e%2e/r",
        "/%zz",
        "/%4",
        "/%ff",
    ] {
        for gate in &gates {
            assert!(
                matches!(review(gate, "api.github.com", "GET", odd, b""), Review::Refuse(_)),
                "{odd}"
            );
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every pair of headers that say where a request ends: it is taken only when one of them does,
/// once and plainly.
#[test]
fn a_request_whose_end_is_ambiguous_is_refused() {
    let gate = policy(HumanGate::NoPush);
    let plain = ["Content-Length: 0", "content-length:12", "Transfer-Encoding: chunked"];
    let odd = [
        "Content-Length: +5",
        "Content-Length: 5, 5",
        "Content-Length: 0x5",
        "Content-Length:",
        "Content-Length: 99999999999999999999999",
        "Content-Length : 5",
        " Content-Length: 5",
        "\tchunked",
        "Transfer-Encoding: xchunked",
        "Transfer-Encoding: gzip, chunked",
        "Transfer-Encoding : chunked",
        "Transfer-Encoding: identity",
        "X-A: b\rTransfer-Encoding: chunked",
        "no colon",
        ": empty",
    ];
    let head = |method: &str, path: &str, lines: &[&str]| {
        let lines = [&["Host: api.github.com"], lines, &["", ""]].concat().join("\r\n");
        format!("{method} {path} HTTP/1.1\r\n{lines}").into_bytes()
    };
    let refuses = |method: &str, path: &str, lines: &[&str]| {
        gate.review_head("api.github.com", &head(method, path, lines)) != Review::Allow
    };
    let mut cases = 0;
    for a in plain.iter().chain(&odd) {
        cases += 1;
        assert_eq!(refuses("GET", "/user", &[a, "Accept: */*"]), !plain.contains(a), "{a:?}");
        for b in plain.iter().chain(&odd) {
            cases += 1;
            assert!(refuses("GET", "/user", &[a, b]), "{a:?} {b:?}");
        }
    }
    assert!(!refuses("GET", "/user", &["Accept: */*"]));
    // GraphQL is reviewed in the body of a POST and nowhere else.
    for method in ["GET", "HEAD", "OPTIONS", "PUT", "PATCH", "DELETE"] {
        let reads = matches!(method, "GET" | "HEAD" | "OPTIONS");
        assert_eq!(refuses(method, "/graphql", &[]), !reads, "{method}");
        assert_eq!(refuses(method, "/graphql", &["Content-Length: 0"]), !reads, "{method}");
        assert!(refuses(method, "/graphql", &["Content-Length: 9"]), "{method} with a body");
        assert!(refuses(method, "/graphql?query=mutation{mergePullRequest}", &[]), "{method}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// What else a GraphQL body can carry: only a query with its variables is taken, once.
#[test]
fn a_graphql_body_holds_one_document_and_its_variables() {
    let gate = policy(HumanGate::NoPush);
    let free = r#""query":"{ viewer { login } }""#;
    let merge = "mutation { mergePullRequest(input: $i) { id } }";
    for (body, allowed) in [
        (format!("{{{free}}}"), true),
        (format!("{{{free},\"variables\":null,\"operationName\":\"q\"}}"), true),
        (format!("[{{{free}}}]"), false),
        (format!("[{{{free}}},{{\"query\":\"{merge}\"}}]"), false),
        (r#"{"id":"abc"}"#.to_owned(), false),
        (format!("{{{free},\"id\":\"abc\"}}"), false),
        (format!("{{{free},\"documentId\":\"abc\"}}"), false),
        (format!("{{{free},\"extensions\":{{\"persistedQuery\":{{}}}}}}"), false),
        (format!("{{{free},\"Query\":\"{merge}\"}}"), false),
        (format!("{{{free},\"query\":\"{merge}\"}}"), false),
        (format!("{{\"query\":\"{merge}\",{free}}}"), false),
        (format!("{{{free},{free}}}"), false),
        (
            r#"{"query":"\u006dutation { \u006dergePullRequest(input: $i) { id } }"}"#.to_owned(),
            false,
        ),
        (r#"{"query":"\ud800"}"#.to_owned(), false),
        (r#"{"query":["mutation"]}"#.to_owned(), false),
        ("query=%7Bviewer%7D".to_owned(), false),
        (format!("{{{free}}} {{\"query\":\"{merge}\"}}"), false),
        (String::new(), false),
    ] {
        let got = review(&gate, "api.github.com", "POST", "/graphql", body.as_bytes());
        assert_eq!(got == Review::Allow, allowed, "{body}");
    }
}

fn pkt(line: &str) -> String {
    format!("{:04x}{line}", line.len() + 4)
}

/// Every push of up to three refs, cut after every byte: allowed only whole, only to branches,
/// only to unprotected ones; a part is never allowed.
#[test]
fn a_push_is_allowed_only_whole_and_only_to_unprotected_branches() {
    let gates = GATES.map(policy);
    let refs = [
        ("refs/heads/topic", true),
        ("refs/heads/a/main", true),
        ("refs/heads/main", false),
        ("refs/heads/Release", false),
        ("refs/tags/v1", false),
        ("HEAD", false),
    ];
    let mut cases = 0;
    for len in 0..=3_u32 {
        for n in 0..refs.len().pow(len) {
            let picked: Vec<_> =
                (0..len).map(|i| refs[n / refs.len().pow(i) % refs.len()]).collect();
            let mut body = pkt(&format!("shallow {}", "a".repeat(40)));
            for (i, (name, _)) in picked.iter().enumerate() {
                let caps = if i == 0 { "\0 report-status" } else { "" };
                let (old, new) = ("0".repeat(40), "b".repeat(if n % 2 == 0 { 40 } else { 64 }));
                body.push_str(&pkt(&format!("{old} {new} {name}{caps}\n")));
            }
            body.push_str("0000PACK refs/heads/main");
            let whole = body.find("0000PACK").unwrap() + 4;
            let allowed = picked.iter().all(|(_, ok)| *ok);
            for host in ["github.com", "gist.github.com"] {
                let push = |gate, body: &[u8]| {
                    review(gate, host, "POST", "/o/r.git/git-receive-pack", body)
                };
                cases += 1;
                assert_eq!(
                    push(&gates[1], body.as_bytes()) == Review::Allow,
                    allowed,
                    "{picked:?}"
                );
                assert_ne!(push(&gates[0], body.as_bytes()), Review::Allow, "{picked:?}");
                if host == "github.com" && n < refs.len() {
                    for cut in 0..whole {
                        cases += 1;
                        let part = &body.as_bytes()[..cut];
                        assert!(
                            matches!(push(&gates[1], part), Review::Refuse(_)),
                            "{cut} of {picked:?}"
                        );
                    }
                }
            }
        }
    }
    for junk in
        ["zzzz", "0001", "0003", "0008abcd0000", &format!("{}0000", pkt("a b refs/heads/x"))]
    {
        let got = review(&gates[1], "github.com", "POST", "/o/r/git-receive-pack", junk.as_bytes());
        assert!(matches!(got, Review::Refuse(_)), "{junk}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
