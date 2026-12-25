//! A text is put together from paths and from things that only look like one; exactly the paths
//! are found, in order.

use super::*;

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every way to put one to `most` of `parts` in a row.
fn rows(parts: &[&'static str], most: usize) -> Vec<Vec<&'static str>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..most {
        let to = all.len();
        for at in from..to {
            for part in parts {
                let mut row = all[at].clone();
                row.push(*part);
                all.push(row);
            }
        }
        from = to;
    }
    all.remove(0);
    all
}

const PATHS: [&str; 7] = [
    "/a.rs",
    "/home/dev/a.rs",
    "~/src/x.tar.gz",
    "/a/.b/c_d+e@1%-.md",
    "/v1.2/3.mp4",
    "/a/.env.local",
    "/Shots/Shot 2026-09-29 at 10.11.12.png",
];

/// A path is found whatever stands around it, unless what is before it makes it part of something
/// larger. Every path after 29 beginnings and before 13 ends; the beginnings the web links after
/// are all allowed ones, or its link would be refused.
#[test]
fn a_path_is_found_between_anything() {
    let before = [
        ("", true),
        ("see ", true),
        ("é\n", true),
        ("a\t", true),
        ("a\r\n", true),
        ("(", true),
        ("](", true),
        ("[", true),
        ("é;", true),
        ("<b>", true),
        ("say \"", true),
        ("'", true),
        ("`", true),
        ("a,", true),
        ("path=", true),
        ("**", true),
        ("見て\u{3000}", true),
        ("a\u{a0}", true),
        ("<", true),
        ("|", true),
        ("a &&", true),
        ("\u{feff}", true),
        ("https:/", false),
        ("file://h", false),
        ("x", false),
        ("é", false),
        ("a:", false),
        ("..", false),
        ("$HOME", false),
    ];
    let after = [
        "",
        " now",
        ".",
        "...",
        ". Then é",
        ") x",
        "`",
        "\"",
        ", b",
        ":12",
        "\nx",
        "\u{3000}次",
        "|",
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for path in PATHS {
        for (lead, free) in before {
            for tail in after {
                cases += 1;
                let text = format!("{lead}{path}{tail}");
                let got = scan(&text);
                if got != [path][..usize::from(free)] {
                    wrong.push(format!("{text:?}: {got:?}"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// The name in a closing tag is no file, or every component of a page would be one: it would open
/// in the TUI before the real path of its line, and take its place in the index.
#[test]
fn a_closing_tag_is_no_path() {
    let mut wrong = Vec::new();
    for (text, want) in [
        ("</Dialog.Title>", vec![]),
        ("<Card.Root>x</Card.Root></b.c> /a.rs", vec!["/a.rs"]),
        ("</Dialog.Title>\n</home/a.rs>", vec!["/home/a.rs"]),
        ("cat </a.rs", vec!["/a.rs"]),
        ("cat </a.rs >/b.rs", vec!["/a.rs", "/b.rs"]),
        ("<~/a.rs>", vec!["~/a.rs"]),
    ] {
        if scan(text) != want {
            wrong.push(format!("{text:?}: {:?}", scan(text)));
        }
    }
    searched(6, &wrong);
}

/// Lines don't touch each other: the paths of a text are those of its lines. Every row of up to
/// three lines out of seven paths and eleven look-alikes; the index holds each once, in order.
#[test]
fn every_line_gives_its_own_path() {
    let mut lines = PATHS.to_vec();
    lines.extend([
        "",
        "https://h.io/a.png and x/a.rs",
        "/a/.env",
        "/usr/bin",
        "/a/b.",
        "~user/a.rs",
        "/a/b.ninechars",
        "/a/é.rs",
        "日本/a.rs",
        "/v1.2/x",
        "and/or 1/2",
    ]);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for row in rows(&lines, 3) {
        cases += 1;
        let text = row.join("\n");
        let want: Vec<&str> = row.iter().copied().filter(|line| PATHS.contains(line)).collect();
        let mut index = BTreeSet::from(["/z.rs".to_owned()]);
        scan_into(&text, &mut index);
        let mut sorted = [&want[..], &["/z.rs"]].concat();
        sorted.sort_unstable();
        sorted.dedup();
        if scan(&text) != want || !index.iter().eq(sorted) {
            wrong.push(format!("{text:?}: {:?}", scan(&text)));
        }
    }
    searched(cases, &wrong);
}

/// A slash that names nothing is no path: division, "and / or", a comment. Every row of up to five
/// out of six words.
#[test]
fn a_slash_alone_is_no_path() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for row in rows(&["/", "//", "see", "é", "main.rs", "/a/"], 5) {
        cases += 1;
        let text = row.join(" ");
        if !scan(&text).is_empty() {
            wrong.push(format!("{text:?}: {:?}", scan(&text)));
        }
    }
    searched(cases, &wrong);
}

/// A name may hold up to five single spaces before the extension, which then is letters only; it
/// ends with the first word that has one. Every number of words up to seven, with every last word.
#[test]
fn a_name_may_hold_spaces() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for words in 0..7 {
        for (last, ends) in [
            ("z.png", true),
            ("1.2.png", true),
            ("z.jpgetc", true),
            ("z.abcdefgh", true),
            ("z.abcdefghi", false),
            ("z.123", false),
            ("z", false),
            ("é.png", false),
            (" z.png", false),
        ] {
            for tail in ["", " b.txt", ".", " /c.rs"] {
                cases += 1;
                let name = format!("/d/Shot{} {last}", " w1".repeat(words));
                let own = ends && words < 5;
                let mut want: Vec<&str> = if own { vec![name.as_str()] } else { Vec::new() };
                if tail == " /c.rs" {
                    want.push("/c.rs");
                }
                let text = format!("{name}{tail}");
                let next_fits =
                    tail == " b.txt" && words < 4 && !ends && !last.contains(['é', ' ']);
                if next_fits {
                    want.push(&text);
                }
                if scan(&text) != want {
                    wrong.push(format!("{text:?}: {:?}", scan(&text)));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// An extension is one to eight ASCII letters or digits after the last dot of the last name, and
/// not all of that name. Every length up to ten behind four beginnings, and a list.
#[test]
fn extensions() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut check = |path: &str, want: Option<&str>| {
        cases += 1;
        if extension_of(path) != want || has_extension(path) != want.is_some() {
            wrong.push(format!("{path:?}: {:?}", extension_of(path)));
        }
    };
    for length in 0..=10 {
        let ext = "a1Z".repeat(4)[..length].to_owned();
        let good = Some(ext.as_str()).filter(|_| (1..=8).contains(&length));
        for (begin, named) in [("/d/a.", true), ("a.b.", true), ("/a.b/.", false), (".", false)] {
            check(&format!("{begin}{ext}"), good.filter(|_| named));
        }
    }
    for (path, want) in [
        ("", None),
        ("/", None),
        ("/a.rs/b", None),
        ("/a.rs/", None),
        ("/a/b.é", None),
        ("/a/é.rs", Some("rs")),
        ("/a/b.r-s", None),
        ("/a/.env.local", Some("local")),
    ] {
        check(path, want);
    }
    searched(cases, &wrong);
}

fn opens(word: &str) -> bool {
    word.starts_with(['/', '~'])
}

/// The cursor opens the path it stands on, else the first of the line. Every row of up to three
/// words out of seven, at every byte and one past the end.
#[test]
fn the_cursor_opens_what_it_stands_on() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for row in rows(&["/a.rs", "/b/c.rs", "~/a.rs", "x/a.rs", "x/b/c.rs", "é", "word"], 3) {
        let line = row.join(" ");
        let first = row.iter().copied().find(|word| opens(word));
        let mut start = 0;
        for word in &row {
            for col in start..=start + word.len() {
                cases += 1;
                let on = opens(word) && col < start + word.len();
                let want = if on { Some(*word) } else { first };
                if at_column(&line, col).as_deref() != want {
                    wrong.push(format!("{line:?} at {col}"));
                }
            }
            start += word.len() + 1;
        }
    }
    searched(cases, &wrong);
}
