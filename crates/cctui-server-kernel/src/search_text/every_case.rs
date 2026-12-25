use serde_json::json;

use super::*;

/// Prints the count and shows the first mismatches.
fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every sequence of up to `longest` numbers below `of`.
fn sequences(of: usize, longest: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..longest {
        let to = all.len();
        for at in from..to {
            for next in 0..of {
                let mut longer: Vec<usize> = all[at].clone();
                longer.push(next);
                all.push(longer);
            }
        }
        from = to;
    }
    all
}

/// The text of a message is what the webui shows of it: every word, no markup, nothing of a picture.
/// Bound: every sequence of up to 3 of 18 pieces. The same pieces go through the webui's renderer in
/// `webui/src/lib/searchText.every.test.ts`.
#[test]
fn a_message_is_found_by_the_words_it_shows() {
    let pieces = [
        ("word ", "word "),
        ("é日本🦀 ", "é日本🦀 "),
        ("`co de` ", "co de "),
        ("**bold** ", "bold "),
        ("*it* ", "it "),
        ("[link](https://x.y/z?a=1) ", "link "),
        ("\x1b[31mred\x1b[0m ", "red "),
        ("x < y & z ", "x < y & z "),
        ("![a](cctui-img://ab-1) ", " "),
        ("![a](cctui-img://s_1/ab-1) ", " "),
        ("\n## Head\n", " Head "),
        ("\n> quoted\n", " quoted "),
        ("\n- item\n", " item "),
        ("```sh\nls -l\n``` ", " ls -l "),
        ("```npm test``` ", " npm test "),
        ("```\n![a](cctui-img://ab-1)\n``` ", " ![a](cctui-img://ab-1) "),
        ("\n| h | **i** |\n|---|:-:|\n| c \\| d | `e` |\n", " h i c | d e "),
        ("\n| h | ```v w``` |\n|---|---|\n| ![a](cctui-img://ab-1) | x |\n", " h v w x "),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    for sequence in sequences(pieces.len(), 3) {
        cases += 1;
        let written: String = sequence.iter().map(|at| pieces[*at].0).collect();
        let shown: String = sequence.iter().map(|at| pieces[*at].1).collect();
        let want = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        let got = client_text(&json!({"type": "reply", "content": written}));
        if got != want {
            wrong.push(format!("{written:?}: {got:?}"));
        }
    }
    settle(cases, &wrong);
}

/// A message that holds the placeholders of blocks itself gets no block for them: tables that name
/// the one before ten times each would grow tenfold with every table.
#[test]
fn a_message_cannot_name_a_block() {
    let mut written = "\n| h |\n|---|\n| word |\n".to_owned();
    for at in 0..5 {
        let named = format!("{BLOCK_L}{at}{BLOCK_R}").repeat(10);
        written.push_str(&["\n| h |\n|---|\n| ", &named, " |\n"].concat());
    }
    let got = markdown_text(&written);
    assert!(got.len() <= written.len(), "{} bytes from {}", got.len(), written.len());
    assert_eq!(got.matches("word").count(), 1);
}

/// Folding makes typographic forms plain and every gap one blank, keeps all else, and folding again
/// changes nothing. Bound: every sequence of up to 4 of 13 pieces.
#[test]
fn folding_only_makes_plain() {
    let pieces = [
        ("a", "a"),
        ("É", "É"),
        ("本", "本"),
        ("🦀", "🦀"),
        ("\u{2019}", "'"),
        ("\u{201C}", "\""),
        ("\u{FB01}", "fi"),
        ("\u{FF11}", "1"),
        ("\u{200B}", ""),
        ("\u{AD}", ""),
        ("•", " "),
        ("\r\n\t", " "),
        ("\u{A0}", " "),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    for sequence in sequences(pieces.len(), 4) {
        cases += 1;
        let text: String = sequence.iter().map(|at| pieces[*at].0).collect();
        let plain: String = sequence.iter().map(|at| pieces[*at].1).collect();
        let want = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        let got = fold(&text);
        if got != want || fold(&got) != got {
            wrong.push(format!("{text:?}: {got:?}"));
        }
    }
    settle(cases, &wrong);
}

/// A tool result is found by its text blocks and never by a picture's bytes; data a tool printed is
/// found as printed. A call is found by its name and values. Bound: every sequence of up to 3 of 5
/// content blocks, 9 outputs, 6 values.
#[test]
fn a_tool_is_found_by_what_it_printed() {
    let blocks = [
        (json!({"type": "text", "text": "one"}), "one"),
        (json!({"type": "text", "text": "é 日本\nx"}), "é 日本 x"),
        (json!({"type": "image", "source": {"type": "base64", "data": "SECRET"}}), ""),
        (json!({"type": "document", "source": {"data": "SECRET"}}), ""),
        (json!({"type": "tool_result", "content": [{"type": "text", "text": "deep"}]}), "deep"),
    ];
    let (mut cases, mut wrong) = (0, Vec::new());
    let mut check = |event: Value, want: &str| {
        cases += 1;
        let got = client_text(&event);
        if got != want {
            wrong.push(format!("{event}: {got:?}, not {want:?}"));
        }
    };
    let printed = |text: &str| json!({"type": "tool_result", "output_summary": text});
    for sequence in sequences(blocks.len(), 3) {
        // Without a text, picture or document it is no content.
        if sequence.iter().all(|at| *at == 4) {
            continue;
        }
        let chosen: Vec<&Value> = sequence.iter().map(|at| &blocks[*at].0).collect();
        let words: Vec<&str> = sequence.iter().map(|at| blocks[*at].1).collect();
        let want = words.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
        check(printed(&json!(chosen).to_string()), &want);
    }
    for output in [
        "plain é",
        "[x] done",
        "[1,22,333]",
        "[{\"number\":7,\"title\":\"fix\"}]",
        "[{\"type\":\"file\",\"name\":\"a\"}]",
        "[\"a\",\"b\"]",
        "[]",
        "{\"type\":\"text\"}",
        "",
    ] {
        check(printed(output), output);
    }
    for (value, want) in [
        (json!("ls -l"), "Bash ls -l"),
        (json!({"a": ["x", {"b": "é"}]}), "Bash x é"),
        (json!({"issue": 1052}), "Bash 1052"),
        (json!([1.5, -2]), "Bash 1.5 -2"),
        (json!({"a": null, "b": true}), "Bash"),
        (json!({}), "Bash"),
    ] {
        check(json!({"type": "tool_call", "tool": "Bash", "input": value}), want);
    }
    check(json!({"type": "turn_summary", "detail": "is `it` done"}), "is `it` done");
    check(json!({"type": "context_reset"}), "");
    settle(cases, &wrong);
}

/// A run of 200 or more letters of an encoding goes, a shorter one stays, and so does all around
/// it. Bound: runs of 198 to 202 letters, two at a time, between three kinds of neighbours.
#[test]
fn only_a_long_run_is_a_blob() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for letter in ['a', '9', '+', '/', '=', '-', '_'] {
        for (first, second) in (198..=202).flat_map(|a| (198..=202).map(move |b| (a, b))) {
            for between in [" ", "é", ".日"] {
                cases += 1;
                let runs = [first, second].map(|n| letter.to_string().repeat(n));
                let [a, b] =
                    [&runs[0], &runs[1]].map(|r| if r.len() < 200 { r.as_str() } else { " " });
                let text = format!("{between}{}{between}{}", runs[0], runs[1]);
                if strip_blobs(&text) != format!("{between}{a}{between}{b}") {
                    wrong.push(format!("{letter} {first} {second} {between:?}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// Chunks are pieces of the text from its start to its end, none over the limit, each beginning at
/// least the overlap before the last one ended, and cut at a blank when one is near. So every phrase
/// up to the overlap lies whole in one. Bound: 7 kinds of text at the lengths around one, two and
/// three chunks. A text over the cap keeps its beginning.
#[test]
fn every_phrase_lies_in_a_chunk() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for unit in ["a", "é", "本", "🦀", "ab ", "é日 ", "a word of prose "] {
        let limits = [0, CHUNK_BYTES, 2 * CHUNK_BYTES - OVERLAP_BYTES, 3 * CHUNK_BYTES];
        for bytes in limits.into_iter().flat_map(|at| at.saturating_sub(9)..at + 9) {
            for lead in ["", "x"] {
                cases += 1;
                let text = format!("{lead}{}", unit.repeat(bytes / unit.len()));
                let (mut from, mut to) = (0, 0);
                let mut fine = true;
                for (i, chunk) in chunks(&text).into_iter().enumerate() {
                    let start = chunk.as_ptr() as usize - text.as_ptr() as usize;
                    let end = start + chunk.len();
                    fine &= chunk.len() <= CHUNK_BYTES && (i == 0 || start > from);
                    fine &= if i == 0 { start == 0 } else { start + OVERLAP_BYTES <= to };
                    let blank = text[start..end].bytes().rev().take(200).any(|b| b == b' ');
                    fine &= end == text.len() || !blank || text[end..].starts_with(' ');
                    (from, to) = (start, end);
                }
                if !fine || to != text.len() {
                    wrong.push(format!("{lead}{unit:?} for {bytes} bytes"));
                }
            }
        }
        cases += 1;
        let long = format!("x{}", unit.repeat(2 * MAX_TEXT_BYTES / unit.len()));
        let got = client_text(&json!({"type": "tool_result", "output_summary": long}));
        // A run of `a` alone is a blob.
        let kept = unit == "a" || (MAX_TEXT_BYTES - 4..=MAX_TEXT_BYTES).contains(&got.len());
        if !kept || !(long.starts_with(&got) || got.trim().is_empty()) {
            wrong.push(format!("{unit:?} over the cap: {} bytes", got.len()));
        }
    }
    settle(cases, &wrong);
}
