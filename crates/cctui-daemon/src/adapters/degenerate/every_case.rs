//! Every small mix of prose and runaway output: the junk goes, the prose stays.

use super::*;

/// A piece of a model's text, and whether it is a leaked token.
const PIECES: &[(&str, bool)] = &[
    ("ok", false),
    ("é日本🙂", false),
    ("\n", false),
    ("a < b | c > d", false),
    ("<|im_end|>", false),
    // The two halves of a token, each alone in prose.
    ("<｜ ", false),
    (" ｜>", false),
    ("<｜DSML｜function_calls>", false),
    ("ok｜>", false),
    ("<｜User｜>", true),
    ("<｜place▁holder▁no▁571｜>", true),
    ("<｜end▁of▁sentence｜>", true),
];

fn report(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn sequences(pieces: usize, max: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..max {
        let to = all.len();
        for i in from..to {
            for piece in 0..pieces {
                let mut next = all[i].clone();
                next.push(piece);
                all.push(next);
            }
        }
        from = to;
    }
    all
}

/// Each leaked token goes and is counted, every other character stays: all texts of up to 4 of
/// 12 pieces. A token has no blank, `<` or `>` inside.
#[test]
fn only_leaked_tokens_go() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for sequence in sequences(PIECES.len(), 4) {
        cases += 1;
        let pieces = || sequence.iter().map(|&i| PIECES[i]);
        let text: String = pieces().map(|(piece, _)| piece).collect();
        let kept: String = pieces().filter(|(_, leaked)| !leaked).map(|(piece, _)| piece).collect();
        let leaked = pieces().filter(|(_, leaked)| *leaked).count();
        let got = strip_special_tokens(&text);
        if got != (kept, leaked) {
            wrong.push(format!("{text:?}: {got:?}"));
        }
    }
    report(cases, &wrong);
}

/// A leaked token costs an answer nothing but the token: answers of 1 to 200 lines, short, long
/// and multi-byte, with the token before, inside or after.
#[test]
fn a_leaked_token_costs_no_prose() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for lines in [1, 2, 39, 40, 41, 200] {
        for line in ["x".to_owned(), "é日本🙂 ".repeat(10), "word ".repeat(900)] {
            let answer: Vec<String> = (0..lines).map(|i| format!("{i} {line}.")).collect();
            let answer = answer.join("\n");
            let token = "<｜end▁of▁sentence｜>";
            for text in [
                format!("{token}{answer}"),
                answer.replacen(' ', &format!("{token} "), 1),
                format!("{answer}{token}"),
            ] {
                cases += 1;
                let got = elide(&text).map(|e| (e.text, e.repeated, e.leaked_tokens));
                if got.as_ref().map(|(text, ..)| text) != Some(&answer) {
                    let left = got.map(|(text, ..)| text.len());
                    wrong.push(format!("{lines} lines, {} bytes: {left:?} left", answer.len()));
                } else if got.is_some_and(|(_, repeated, leaked)| (repeated, leaked) != (0, 1)) {
                    wrong.push(format!("{lines} lines: wrong count"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// The junk lines at 3 places among the prose, every second one indented.
fn mixed(prose: &[String], junk: &str, count: usize) -> [String; 3] {
    let junk: Vec<String> = (0..count)
        .map(|i| if i % 2 == 0 { junk.to_owned() } else { format!("\t{junk} ") })
        .collect();
    let mut between = Vec::new();
    for i in 0..prose.len().max(count) {
        between.extend(prose.get(i).cloned());
        between.extend(junk.get(i).cloned());
        if i == 0 {
            between.push(String::new());
        }
    }
    [
        [prose, junk.as_slice()].concat().join("\n"),
        [junk.as_slice(), prose].concat().join("\r\n"),
        between.join("\n"),
    ]
}

/// A line repeated 20 times and in most lines goes, 10 lines of tool-call markup go, prose stays
/// in order, and anything less is untouched: 11 kinds of line, 0 to 45 of them, 0 to 39 of prose.
#[test]
fn only_a_runaway_goes_and_prose_stays() {
    let longest = "é".repeat(64);
    let too_long = "é".repeat(65);
    let kinds: [(&str, usize); 11] = [
        ("}", 20),
        ("</EDITED>", 20),
        ("<functions>", 20),
        ("<invoke", 20),
        ("say </invoke>", 20),
        (longest.as_str(), 20),
        (too_long.as_str(), usize::MAX),
        ("</function>", 10),
        ("<function=read>", 10),
        ("<function_calls> <invoke name=\"é\">", 10),
        ("</parameter></invoke></function_calls>", 10),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (junk, enough) in kinds {
        for lines in [0, 1, 5, 10, 19, 20, 21, 38, 39] {
            let prose: Vec<String> = (0..lines).map(|i| format!("  line {i}")).collect();
            for count in [0, 1, 9, 10, 11, 19, 20, 21, 22, 38, 39, 40, 45] {
                let runaway = count >= enough && (enough == 10 || count > lines);
                for text in mixed(&prose, junk, count) {
                    cases += 1;
                    let got = elide(&text);
                    if !runaway {
                        if got.is_some() {
                            wrong.push(format!("{count} of {junk} in {lines}: elided"));
                        }
                        continue;
                    }
                    let tail = format!("… {count} repeated lines elided");
                    let right = got.is_some_and(|e| {
                        let shown: Vec<&str> =
                            e.text.lines().filter(|l| !l.trim().is_empty()).collect();
                        e.text.ends_with(&tail)
                            && shown.len() == lines + 1
                            && shown.iter().zip(&prose).all(|(a, b)| a == b)
                            && (e.repeated, e.leaked_tokens) == (count, 0)
                    });
                    if !right {
                        wrong.push(format!("{count} of {junk} in {lines}: {:?}", elide(&text)));
                    }
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Beside a runaway the prose is shown from its start, in whole lines, within 40 lines and 4000
/// bytes, the rest is counted, and it is never hidden altogether: 9 lengths by 9 widths.
#[test]
fn the_excerpt_is_a_bounded_start_of_the_prose() {
    let junk = "\n</function>".repeat(30);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for lines in [1, 2, 3, 39, 40, 41, 42, 80, 200] {
        for width in [1, 9, 97, 98, 99, 100, 1995, 3996, 5000] {
            for fill in ["x", "é", "日"] {
                cases += 1;
                let line = fill.repeat(width / fill.len() + 1);
                let text = (0..lines).fold(String::new(), |all, i| all + &format!("{i} {line}\n"));
                let text = text.trim_end();
                let first = text.lines().next().unwrap_or_default().len();
                let got = elide(&format!("{text}{junk}")).map(|e| e.text).unwrap_or_default();
                let (head, tail) = got.rsplit_once("\n\n… ").unwrap_or(("", got.as_str()));
                let shown = head.lines().count();
                let omitted = tail
                    .strip_prefix("30 repeated lines elided, ")
                    .and_then(|t| t.strip_suffix(" more lines omitted"))
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(0);
                let whole = text.lines().take(shown).eq(head.lines()) && shown + omitted == lines;
                let next = text.lines().nth(shown).map_or(usize::MAX, str::len);
                let full = shown == 40 || shown == lines || head.len() + next > 3900;
                let bounded = shown <= 40 && head.len() <= 4040;
                let started = !head.is_empty() && text.starts_with(head);
                let right = started && bounded && (first > 4000 || (whole && full));
                if !right {
                    wrong.push(format!("{lines} x {width} {fill}: {shown} shown, {tail}"));
                }
            }
        }
    }
    report(cases, &wrong);
}
