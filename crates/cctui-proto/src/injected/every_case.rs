//! What cctui put in front of a turn and what the user wrote are told apart, letter for letter.

use std::fmt::Write as _;

use super::*;

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

use InjectedKind::{PreviousConversation as Previous, SessionContext as Context};

/// Every wrapper there is or was, by the name stored in old turns.
const TAGS: [(&str, InjectedKind); 7] = [
    ("cctui-session-context", Context),
    ("session-context", Context),
    ("cctui-children", Context),
    ("cctui-held-messages", Context),
    ("cctui-previous-conversation", Previous),
    ("previous-conversation", Previous),
    ("cctui-previous-sessions", Previous),
];
/// Bodies, with `@` for the wrapper's own tag. One that names its own tag closes it again.
const BODIES: [&str; 9] = [
    "",
    "x",
    "é 日本 🎉",
    "one\n\n===\n\ntwo",
    "old\n<@>\nolder\n</@>\nmore",
    "<@ id=\"s0\">a</@><@>b</@>",
    "<@-x>",
    "a < b > c </other>",
    "<cctui-peer-message from=\"s\">\nhi\n</cctui-peer-message>",
];
const BETWEEN: [&str; 4] = ["", " \n", "\n\n", "\n\n===\n\n"];
/// What a user may write that is no wrapper.
const PROSE: [&str; 12] = [
    "",
    "fix é 日本 🎉",
    "look: <session-context>\nx\n</session-context>",
    "<cctui-peer-message from=\"s\">\nhi\n</cctui-peer-message>",
    "<cctui-room>\nhi\n</cctui-room>",
    "====\nhead",
    "=== head",
    "<cctui-session-contextual>x</cctui-session-contextual>",
    "<cctui-children\nnever closed",
    "<cctui-children/>x</cctui-children>",
    "</previous-conversation",
    "< cctui-children>x</cctui-children>",
];

/// `parts` written one after the other, and whether they are read back the same.
fn read_back(parts: &[((&str, InjectedKind), &str)], between: &str, prose: &str) -> Option<String> {
    let mut text = String::new();
    let mut want = Vec::new();
    for ((tag, kind), body) in parts {
        let body = body.replace('@', tag);
        let _ = write!(text, "<{tag} n=\"1\">\n{body}\n</{tag}>{between}");
        want.push((*kind, (*tag).to_owned(), body));
    }
    text.push_str(prose);
    let (blocks, rest) = split_injected(&text);
    let got: Vec<_> =
        blocks.iter().map(|b| (b.kind, b.tag.to_owned(), b.body.to_owned())).collect();
    let same = got == want && rest == prose && blocks.iter().all(|b| b.attrs == "n=\"1\"");
    (!same).then(|| format!("{text:?}: {got:?} and {rest:?}"))
}

/// Wrappers at the head are taken off one by one and the user's words stay as written. Every one
/// wrapper with every body, separator and prose; every two with every two bodies; every three.
/// The words don't open with a wrapper or a `===` line, and hold no closing tag of a wrapper
/// before them.
#[test]
fn wrappers_come_off_and_the_words_stay() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for one in TAGS {
        for a in BODIES {
            for between in BETWEEN {
                for prose in PROSE {
                    cases += 1;
                    wrong.extend(read_back(&[(one, a)], between, prose));
                }
            }
            for two in TAGS {
                for b in BODIES {
                    cases += 1;
                    wrong.extend(read_back(&[(one, a), (two, b)], "\n\n", "é"));
                }
            }
        }
        for two in TAGS {
            for three in TAGS {
                for between in BETWEEN {
                    cases += 1;
                    let parts = [(one, "x"), (two, BODIES[4]), (three, "")];
                    wrong.extend(read_back(&parts, between, "é"));
                }
            }
        }
    }
    for prose in PROSE {
        cases += 1;
        let text = format!("\n {prose} ");
        if split_injected(&text) != (Vec::new(), text.as_str()) {
            wrong.push(format!("{text:?} was changed"));
        }
    }
    searched(cases, &wrong);
}

/// Whatever the text, nothing is made up: the words are its end, the blocks stand in it in order,
/// without a block it is untouched, and behind another word no wrapper counts. Every row of up to
/// four out of twelve pieces.
#[test]
fn broken_wrappers_lose_nothing() {
    let pieces = [
        "<session-context>",
        "</session-context>",
        "<session-context ",
        "<cctui-children>x</cctui-children>",
        "===",
        "\n",
        " ",
        "é",
        "\"",
        ">",
        "<",
        "</",
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut texts = vec![String::new()];
    let mut from = 0;
    for _ in 0..4 {
        let to = texts.len();
        for at in from..to {
            for piece in pieces {
                texts.push(format!("{}{piece}", texts[at]));
            }
        }
        from = to;
    }
    for text in &texts {
        cases += 1;
        let (blocks, prose) = split_injected(text);
        let mut before = text.strip_suffix(prose).unwrap_or("");
        let mut found = true;
        for block in &blocks {
            let after = before.split_once(&format!("<{}", block.tag)).map_or("", |two| two.1);
            let end = after.find(&format!("</{}>", block.tag));
            found &= end.is_some() && after.contains(block.body) && after.contains(block.attrs);
            before = after;
        }
        let quoted = format!("é{text}");
        let stays = split_injected(&quoted) == (Vec::new(), quoted.as_str());
        if !text.ends_with(prose) || !found || (blocks.is_empty() && prose != text) || !stays {
            wrong.push(format!("{text:?}"));
        }
    }
    searched(cases, &wrong);
}

/// As the writers in `brief.rs` and `followup.ts` do it.
fn written(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

/// An attribute is read back as it was written, whatever another one says, and one that is not
/// there is none. Every three values out of ten for three names, plus spellings of the names.
#[test]
fn attributes_are_read_back() {
    let values = [
        "s-1",
        "",
        "wave é 日本",
        "a \"b\" & 'c'",
        "&lt;&amp;quot;",
        "a < b",
        "fix -> it",
        "the id=",
        "session=",
        "/=",
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for n in values {
        for session in values {
            for id in values {
                cases += 1;
                let attrs = format!(
                    "n=\"{}\" session=\"{}\"\n id=\"{}\"",
                    written(n),
                    written(session),
                    written(id)
                );
                let text = format!("<cctui-children {attrs}>\nb\n</cctui-children>\n\nhi");
                let (blocks, prose) = split_injected(&text);
                let right = prose == "hi"
                    && blocks.len() == 1
                    && blocks[0].body == "b"
                    && [("n", Some(n)), ("session", Some(session)), ("id", Some(id))]
                        .into_iter()
                        .chain(["i", "d", "sess", "ession", "N", "voice"].map(|name| (name, None)))
                        .all(|(name, want)| blocks[0].attr(name).as_deref() == want);
                if !right {
                    wrong.push(format!("{attrs:?}"));
                }
            }
        }
    }
    for (attrs, want) in [
        ("id=\"1\" id=\"2\"", Some("1")),
        ("x-id=\"1\" id=\"2\"", Some("2")),
        ("idid=\"1\"", None),
        ("id = \"1\"", None),
        ("id=1", None),
        ("id=\"1", None),
        ("id", None),
        ("", None),
    ] {
        cases += 1;
        if attr_value(attrs, "id").as_deref() != want {
            wrong.push(format!("{attrs:?}"));
        }
    }
    searched(cases, &wrong);
}

/// A quote too many in a tag does not pull the body into it: the tag ends on its own line. Every
/// odd head with every body of the lists.
#[test]
fn an_open_quote_stays_in_its_tag() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for head in ["session=\"5\" disk\" id=\"s1\"", "session=\"a", "\""] {
        for body in ["b", "a \"so > b", "\"a\"\n> \"b\" > c", "x\" <b> y"] {
            cases += 1;
            let text =
                format!("<previous-conversation {head}>\n{body}\n</previous-conversation>\n\nhi");
            let (blocks, prose) = split_injected(&text);
            let same = blocks.len() == 1 && (blocks[0].attrs, blocks[0].body) == (head, body);
            if !same || prose != "hi" {
                wrong.push(format!("{text:?}: {blocks:?}"));
            }
        }
    }
    searched(cases, &wrong);
}

/// Only a session context can say that a prompt was spoken (the first wrapper) or dictated (any
/// wrapper at the head), and only with the exact mark. Every one or two wrappers of every tag with
/// every mark, at the head and quoted.
#[test]
fn only_a_leading_context_marks_a_prompt() {
    let marks = [
        "",
        "voice=\"spoken\"",
        "input=\"dictated\"",
        "voice=\"\"",
        "voice=\"Spoken\"",
        "input=\"spoken\"",
        "xvoice=\"spoken\"",
        "input='dictated'",
    ];
    let wrappers: Vec<(String, bool, bool)> = TAGS
        .iter()
        .flat_map(|(tag, kind)| {
            marks.map(|mark| {
                let own = *kind == Context;
                let text = format!("<{tag} {mark}>\nx\n</{tag}>\n\n");
                (text, own && mark == marks[1], own && mark == marks[2])
            })
        })
        .collect();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (a, spoken_a, dictated_a) in &wrappers {
        for (b, _, dictated_b) in &wrappers {
            for (text, spoken, dictated) in [
                (format!("{a}{b}hi"), *spoken_a, *dictated_a || *dictated_b),
                (format!("\n{a}see {b}"), *spoken_a, *dictated_a),
                (format!("see {a}{b}"), false, false),
                (format!("<cctui-peer-message>\n{a}</cctui-peer-message>{b}"), false, false),
            ] {
                cases += 1;
                if (is_spoken_prompt(&text), is_dictated_prompt(&text)) != (spoken, dictated) {
                    wrong.push(format!("{text:?}"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// A dictated prompt keeps the words and is marked, whatever they quote; so does one that already
/// has wrappers in front. The words don't open with a space, a wrapper or a `===` line.
#[test]
fn a_dictated_prompt_keeps_its_words() {
    let mut wrong = Vec::new();
    let more = [" x ", "a </cctui-session-context> b", "a <cctui-session-context> b"];
    let words: Vec<&str> = PROSE.into_iter().chain(more.map(str::trim_start)).collect();
    for text in &words {
        let prompt = dictated_prompt(text);
        let (blocks, prose) = split_injected(&prompt);
        if !is_dictated_prompt(&prompt)
            || is_spoken_prompt(&prompt)
            || prose != *text
            || blocks.len() != 1
        {
            wrong.push(format!("{text:?}"));
        }
    }
    searched(words.len(), &wrong);
}

/// A peer's message is known by its opening tag at the very start. Both names in nine forms.
#[test]
fn a_peer_message_opens_on_its_tag() {
    let mut wrong = Vec::new();
    for tag in ["cctui-peer-message", "cross-session-message"] {
        for (form, opens) in [
            ("<@>", true),
            ("<@ from=\"s\">", true),
            ("<@\n", true),
            ("<@", false),
            ("<@s>", false),
            ("</@>", false),
            (" <@>", false),
            ("é<@>", false),
            ("@", false),
        ] {
            let text = form.replace('@', tag);
            if starts_with_peer_tag(&text) != opens {
                wrong.push(text);
            }
        }
    }
    for (tag, _) in TAGS {
        if starts_with_peer_tag(&format!("<{tag}>")) {
            wrong.push(tag.to_owned());
        }
    }
    searched(25, &wrong);
}
