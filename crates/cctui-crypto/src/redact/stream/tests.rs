//! Every way a secret can arrive in pieces. Bound: each built-in detector's fixture, whole, cut
//! once anywhere, and one character at a time. Not covered: a secret longer than the hold.

use super::*;
use crate::redact::compile;
use crate::redact::tests::fixtures;

const KEY: &[u8] = b"test-key-32-bytes-test-key-32byt";

fn stream<'a>(chunks: impl IntoIterator<Item = &'a str>, p: &CompiledPatterns) -> (String, String) {
    chunks.into_iter().fold(Default::default(), |(shown, held): (String, String), chunk| {
        let (emit, hold) = split_streamed_secrets(&(held + chunk), p);
        (shown + &emit, hold)
    })
}

fn chars(text: &str) -> impl Iterator<Item = &str> {
    text.char_indices().map(|(i, c)| &text[i..i + c.len_utf8()])
}

/// What was shown piece by piece is what masking the whole text shows, however it was cut.
#[test]
fn a_secret_in_pieces_is_masked_like_the_whole() {
    let p = compile(true, &[], KEY);
    let mut texts: Vec<String> =
        fixtures().into_iter().map(|(_, secret)| format!("see\n{secret}\nnext ")).collect();
    texts.extend(
        [
            "FIREWORKS_API_KEY = zX9qLmNb2v8Kd4Rt",
            "  export  DB_PASSWORD  =  zX9qLmNb2v8Kd4Rt",
            "X_TOKEN\t=zX9qLmNb2v8Kd4Rt",
            "a: -----BEGIN RSA PRIVATE KEY-----\nMIIabcdefghijklmnop\nshort=\n-----END RSA PRIVATE KEY----- b",
            "-----BEGIN PGP PRIVATE KEY BLOCK-----\nshort\n-----END PGP PRIVATE KEY BLOCK-----\n-----BEGIN PUBLIC KEY-----\nfree\n-----END PUBLIC KEY-----",
            "https://n8n.example/wait/1?signature=5ce8ef8a8245",
            "Hello there, how are you: fine = good\nNOT A NAME = x",
        ]
        .map(|t| format!("see\n{t}\nnext ")),
    );
    let mut cases = 0;
    for text in &texts {
        let whole = redact_string(text, &p, &mut BTreeMap::new()).unwrap_or_else(|| text.clone());
        assert_eq!(stream(chars(text), &p), (whole.clone(), String::new()), "one by one");
        for cut in (1..text.len()).filter(|&i| text.is_char_boundary(i)) {
            cases += 1;
            let (head, tail) = text.split_at(cut);
            assert_eq!(stream([head, tail], &p).0, whole, "cut after {head:?}");
        }
    }
    println!("akashi: {{\"cases\": {}, \"complete\": true}}", cases + texts.len());
}

#[test]
fn prose_is_shown_up_to_its_last_word() {
    let p = compile(true, &[], KEY);
    assert_eq!(stream(["Hello the", "re, how"], &p), ("Hello there, ".into(), "how".into()));
}

#[test]
fn a_run_without_an_end_is_held_up_to_the_limit() {
    let p = compile(true, &[], KEY);
    for unit in ["a", "é", "漢"] {
        let run = unit.repeat(STREAM_HOLD_MAX + 7);
        let (shown, held) = stream([run.as_str()], &p);
        assert!(held.len() <= STREAM_HOLD_MAX && held.len() + 4 > STREAM_HOLD_MAX);
        assert_eq!(shown + &held, run);
    }
}

#[test]
fn an_open_unredacted_span_is_held_until_it_closes() {
    let p = compile(true, &[], KEY).honouring_unredacted();
    let text = "ok <unredacted>id Zq8Lm2Vx9Rt4Kp7Wb3Nc6Hd1Fg5Js0Ye8Ua2Xo4Iq7Tv</unredacted> end ";
    assert_eq!(stream(chars(text), &p).0, text);
    let shut = "ok <unredacted>id";
    assert_eq!(stream([shut], &p), ("ok ".into(), "<unredacted>id".into()));
}

#[test]
fn nothing_is_held_while_masking_is_off() {
    assert_eq!(stream(["ghp_AB"], &CompiledPatterns::disabled()), ("ghp_AB".into(), String::new()));
}
