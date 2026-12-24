//! Every text of up to four pieces against sets of hidden values, whole and one character at a
//! time. The pieces are chosen so that values start, contain and follow each other.

use super::*;

const PIECES: [&str; 7] = ["ab", "cd", "x", "é", "<redacted>", "</REDacted>", "<red"];

fn literals(values: &[&str]) -> UserLiterals {
    let mut out = UserLiterals::new();
    for v in values {
        assert!(out.insert(v), "{v}");
    }
    out
}

/// Every sequence of up to `max` pieces.
fn texts(max: u32) -> impl Iterator<Item = String> {
    (0..=max).flat_map(|len| {
        (0..PIECES.len().pow(len)).map(move |n| {
            (0..len).map(|i| PIECES[n / PIECES.len().pow(i) % PIECES.len()]).collect()
        })
    })
}

fn streamed(text: &str, lits: &UserLiterals) -> (String, String) {
    text.char_indices().fold(Default::default(), |(shown, held): (String, String), (_, c)| {
        let (emit, hold) = split_streamed(&format!("{held}{c}"), lits);
        (shown + &emit, hold)
    })
}

/// However a text arrives, what was shown plus the masked rest is the whole text masked: no part
/// of a hidden value ever shows, and nothing else is lost.
#[test]
fn a_hidden_value_in_pieces_is_masked_like_the_whole() {
    let mut cases = 0;
    for values in
        [&[][..], &["abcd"], &["abcd", "abcdx"], &["abcdx", "xabab"], &["abcd", "abcdabcd"]]
    {
        let lits = literals(values);
        for text in texts(4) {
            cases += 1;
            let whole = mask_user_text(&text, &lits).0;
            let (shown, held) = streamed(&text, &lits);
            assert_eq!(
                shown.clone() + &mask_user_text(&held, &lits).0,
                whole,
                "{values:?} {text:?}"
            );
            for v in values {
                assert!(!whole.contains(v), "{values:?} {text:?}");
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A pair of tags hides what is between them up to the first closing tag, in any letter case; an
/// opening tag that is never closed and an empty pair hide nothing. A second pass changes nothing.
#[test]
fn tags_hide_exactly_what_they_enclose() {
    let none = UserLiterals::new();
    let mut cases = 0;
    for text in texts(4) {
        cases += 1;
        let mut want = String::new();
        let mut rest = text.as_str();
        let mut hidden = Vec::new();
        let tag = |s: &str, tag: &str| s.to_lowercase().find(tag);
        while let Some(open) = tag(rest, "<redacted>") {
            let inner = &rest[open + 10..];
            let Some(close) = tag(inner, "</redacted>") else { break };
            want.push_str(&rest[..open]);
            if close > 0 {
                want.push_str("[REDACTED:user]");
                hidden.push(&inner[..close]);
            } else {
                want.push_str(&rest[open..open + 21]);
            }
            rest = &inner[close + 11..];
        }
        want.push_str(rest);
        assert_eq!(mask_user_spans(&text), want, "{text:?}");
        assert_eq!(mask_user_spans(&want), want, "{text:?}");
        assert_eq!(user_span_values(&text), hidden, "{text:?}");
        assert_eq!(has_user_spans(&text), !hidden.is_empty());
        assert_eq!(mask_user_text(&text, &none).1, hidden.len());
        let mut found = UserLiterals::new();
        found.extend_from_text(&text);
        for value in hidden {
            let long = value.chars().count() >= MIN_ECHO_LITERAL_LEN;
            assert_eq!(
                found.contains(value),
                long && !USER_PLACEHOLDER.contains(value),
                "{value:?}"
            );
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
