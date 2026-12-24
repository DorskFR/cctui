//! Every known kind of secret in every surrounding it is seen in.

use super::tests::fixtures;
use super::*;
use serde_json::json;

const KEY: &[u8] = b"test-key-32-bytes-test-key-32byt";

fn redacted(text: &str, p: &CompiledPatterns) -> String {
    let mut v = json!(text);
    redact_json(&mut v, p);
    v.as_str().unwrap().to_owned()
}

/// The part of `text` that `masked` replaced by one placeholder.
fn hidden<'a>(text: &'a str, masked: &str) -> &'a str {
    let from = masked.find("[REDACTED:").unwrap();
    let after = masked.len() - masked.rfind(']').unwrap() - 1;
    &text[from..text.len() - after]
}

/// A secret is masked whatever delimits it, and nothing around it changes. The delimiters are
/// those that cannot belong to a secret themselves. A variable needs its line to itself; its value
/// and an `otpauth` address run on to the next space, so a closing delimiter may go with them.
#[test]
fn a_secret_is_masked_in_every_surrounding() {
    let p = compile(true, &[], KEY);
    let around = [
        ("", ""),
        ("the token is ", " and more"),
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("(", ")"),
        ("<", ">"),
        ("{\\\"token\\\":\\\"", "\\\"}"),
        ("--header \"X-Key: ", "\""),
        ("https://example.com/?key=", "&page=2"),
        ("\u{1b}[31m", "\u{1b}[0m"),
        ("é", "é"),
        ("a\n", "\nb"),
        ("a\r\n", "\r\nb"),
        ("\t", ","),
        ("[link](", ")."),
    ];
    let mut cases = 0;
    let mut open = Vec::new();
    for (kind, secret) in fixtures() {
        let alone = redacted(&secret, &p);
        let core = hidden(&secret, &alone);
        assert!(core.len() >= 8, "{kind}: {core}");
        for (before, after) in around {
            if kind == "env_assignment" && !before.trim_start_matches('a').trim().is_empty() {
                continue;
            }
            cases += 1;
            let text = format!("{before}{secret}{after}");
            let got = redacted(&text, &p);
            let runs_on = matches!(kind, "env_assignment" | "otpauth_uri");
            let kept = got.starts_with(before) && (runs_on || got.ends_with(after));
            if got.contains(core) || !kept {
                open.push(format!("{kind} in {before:?}…{after:?}: {got}"));
            }
            assert_eq!(redacted(&got, &p), got, "a second pass changes nothing");
        }
    }
    assert!(open.is_empty(), "{}", open.join("\n"));
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
