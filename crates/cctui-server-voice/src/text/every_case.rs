//! What is read aloud of a reply is the same wherever its stream is cut or stalls.

use super::*;

/// Lines of a reply, and what is to be heard of each.
const LINES: [(&str, &str); 14] = [
    ("Look at it. Fine, go on.\n", "Look at it. Fine, go on."),
    ("How many? 12. All done.\n", "How many? 12. All done."),
    ("Left: 3. Nothing else.\n", "Left: 3. Nothing else."),
    ("- First, milk. Then tea.\n", "First, milk. Then tea."),
    ("1. Boil it. 2 cups.\n", "Boil it. 2 cups."),
    ("## Été… 日本. Bon\n", "Été… 日本. Bon"),
    ("| Cell one. Two | b, c |\n", ""),
    ("```\nlet x = 1. go, on\n```\n", ""),
    ("```ls -l``` lists it.\n", "ls -l lists it."),
    ("Result: it works. Yes, all.\n", ""),
    ("See **bold, a. b** and `x`.\n", "See bold, a. b and x."),
    ("Read [this, or. that](https://x.y/z?a=1) now.\n", "Read this, or. that now."),
    ("See https://a.b:80/c, then go.\n", "See then go."),
    ("It is 3.5, e.g. 1,000 m.\n", "It is 3.5, e.g. 1,000 m."),
];

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

/// "3." and "5" of "3.5" in two breaths.
fn cuts_a_number(said: &[String]) -> bool {
    said.windows(2).any(|pair| {
        let mut end = pair[0].chars().rev();
        matches!(end.next(), Some('.' | ','))
            && end.next().is_some_and(|c| c.is_ascii_digit())
            && pair[1].starts_with(|c: char| c.is_ascii_digit())
    })
}

/// What is wrong with what is said of `pieces`, the stream stalling after each if `stalls`.
fn heard(pieces: &[&str], stalls: bool, want: &str) -> Option<String> {
    let mut buffer = SentenceBuffer::default();
    let mut said = Vec::new();
    for piece in pieces {
        buffer.push(piece);
        said.extend(buffer.drain());
        if stalls {
            said.extend(buffer.pause());
        }
    }
    said.extend(buffer.flush());
    let twice = buffer.flush();
    let right = squeezed(&said.concat()) == want && !cuts_a_number(&said) && twice.is_empty();
    (!right).then(|| format!("{pieces:?}, stalls {stalls}: {said:?} {twice:?}"))
}

/// All words of a reply are read out once and in order, without markup, code, tables, addresses
/// and status lines, however it is streamed: every two of the lines, cut in two at every letter
/// with a stall there, letter by letter with a stall after each, and every line cut in two without
/// a stall. Assumed: spaces and the breaks between two breaths do not matter, but within a number.
#[test]
fn a_reply_sounds_the_same_however_it_is_streamed() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut hear = |pieces: &[&str], stalls: bool, want: &str| {
        cases += 1;
        wrong.extend(heard(pieces, stalls, want));
    };
    for (one, first) in LINES {
        let cuts = |text: &str| -> Vec<usize> { text.char_indices().map(|(i, _)| i).collect() };
        for at in cuts(one) {
            hear(&[&one[..at], &one[at..]], false, &squeezed(first));
        }
        for (two, second) in LINES {
            let text = format!("{one}{two}");
            let want = squeezed(&format!("{first}{second}"));
            for at in cuts(&text) {
                hear(&[&text[..at], &text[at..]], true, &want);
            }
            let letters: Vec<&str> = text.split_inclusive(|_: char| true).collect();
            hear(&letters, true, &want);
        }
    }
    let shown = &wrong[..wrong.len().min(10)];
    assert!(shown.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A long sentence is cut into pieces of at most 300 letters that hold all of it: each kind of
/// place to cut at every position around the limit, twice in a row.
#[test]
fn a_long_sentence_is_cut_without_loss() {
    let mut cases = 0;
    for sep in [",", ";", ":", " ", ", ", ""] {
        for at in 1..=320 {
            cases += 1;
            let run = format!("{}{sep}", "é".repeat(at));
            let text = format!("{run}{run}{}", "日".repeat(20));
            let pieces = split_sentences(&text);
            assert_eq!(squeezed(&pieces.concat()), squeezed(&text), "{sep:?} at {at}");
            assert!(pieces.iter().all(|p| p.chars().count() <= 300), "{sep:?} at {at}");
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Of a block, exactly the sentences not said yet are left: every set of its four.
#[test]
fn what_was_not_said_is_left() {
    let block = "Boil the water. **Add** the tea.\n\n- Wait, or not.\n1. Drink it.";
    let sentences = ["Boil the water.", "Add the tea.", "Wait, or not.", "Drink it."];
    for set in 0..16_u32 {
        let of = |said: bool, between: &str| {
            let some = (0..4).filter(|i| ((set >> i) & 1 == 1) == said).map(|i| sentences[i]);
            some.collect::<Vec<_>>().join(between)
        };
        assert_eq!(unsaid(&of(true, " "), block), of(false, "\n"), "{set:04b}");
    }
    println!("akashi: {{\"cases\": 16, \"complete\": true}}");
}

/// What was spoken at the end of a turn is not spoken again at the next one.
#[test]
fn a_flush_leaves_nothing_behind() {
    let mut buffer = SentenceBuffer::default();
    buffer.push("Done, and");
    assert_eq!(buffer.flush(), ["Done, and"]);
    assert!(buffer.flush().is_empty() && buffer.is_empty());
}
