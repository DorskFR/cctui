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

fn own(regexes: &[&str]) -> CompiledPatterns {
    let user: Vec<_> = regexes.iter().map(|r| ("own".to_owned(), (*r).to_owned())).collect();
    compile(true, &user, KEY)
}

/// The block's end masks what is still held.
fn finished((shown, held): (String, String), p: &CompiledPatterns) -> String {
    shown + &redact_string(&held, p, &mut BTreeMap::new()).unwrap_or(held)
}

#[test]
fn a_pattern_over_words_is_masked_like_the_whole_however_it_was_cut() {
    let texts = [
        "it was Anna\nBerg and Anna Berg, not Anna or Berg alone; ask Anna Berg",
        "nest 4711 nest 12 nest 471 nest 47110 and nest nest 4711.",
        "FOO_TOKEN = Anna Berg zX9qLmNb2v8Kd4Rt\nexport A_KEY=zX9qLmNb2v8Kd4Rt Anna Berg end",
        "Anna Berg Anna Berg Anna Berg, é漢 Anna Berg漢 x",
        "say\nX_TOKEN = zX9qLmNb2v8Kd4Rt end of it all and nothing more",
    ];
    let sets: [&[&str]; 8] = [
        &[r"Anna\sBerg"],
        &[r"nest \d{4}", r"Anna\sBerg"],
        &[r"nest \d{2,4}\b", r"\d nest"],
        &[r"\bAnna Berg\b", r"Berg.{1,6}Anna"],
        &[r"(?i)anna\s?berg", r"or Berg"],
        &[r"Anna\s+Berg"],
        &[r"Anna \b"],
        &[r"4Rt end"],
    ];
    for set in sets {
        let p = own(set);
        for text in texts {
            let whole =
                redact_string(text, &p, &mut BTreeMap::new()).unwrap_or_else(|| text.into());
            assert_eq!(finished(stream(chars(text), &p), &p), whole, "{set:?} one by one");
            for cut in (1..text.len()).filter(|&i| text.is_char_boundary(i)) {
                let (head, tail) = text.split_at(cut);
                let shown = stream([head], &p).0;
                assert!(whole.starts_with(&shown), "{set:?} shows {shown:?} after {head:?}");
                assert_eq!(finished(stream([head, tail], &p), &p), whole, "{set:?} {head:?}");
            }
        }
    }
}

#[test]
fn a_short_pattern_over_words_holds_no_more_than_it_can_reach() {
    let p = own(&[r"Anna\sBerg"]);
    let text = "The tides follow the moon and the sun, and the shore decides how high they get.";
    let mut held = String::new();
    for c in chars(text) {
        held = split_streamed_secrets(&(held + c), &p).1;
        assert!(held.len() <= 10 + 1 + "decides ".len(), "{held:?}");
    }
    let endless = own(&[r"Anna\s+Berg"]);
    assert_eq!(stream(chars(text), &endless), (String::new(), text.into()));
}

#[test]
fn a_pattern_that_can_match_a_space_is_told_from_one_that_cannot() {
    for regex in [
        r"NEST \d+",
        r"a.c",
        r"pass:\s*\S+",
        r"x[^,]+",
        r"\D{9}",
        r"[[:print:]]+",
        r"a\u{20}b",
        r"a\\.b",
    ] {
        assert!(matches_over_words(regex), "{regex}");
    }
    for regex in [r"NEST-\d{4}", r"acme\.com/\w+", r"tok_\S+", r"key-[^\s,]+", r"a\\\.b", r"a\\sb"]
    {
        assert!(!matches_over_words(regex), "{regex}");
    }
}

#[test]
fn the_reach_is_never_too_short() {
    for (regex, most) in [
        (r"a b", Some(3)),
        (r"a b{4}", Some(24)),
        (r"(a b{2,3}){4}", Some(13 * 12)),
        (r"a\p{L}b", Some(7)),
        (r"a b{4,}", None),
        (r"a b{1000}", None),
        (r"a b*", None),
        (r"a b+", None),
    ] {
        assert_eq!(reach(regex), most, "{regex}");
    }
}
