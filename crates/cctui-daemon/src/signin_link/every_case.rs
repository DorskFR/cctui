//! Every way a terminal wraps a sign-in URL, every place a chunk can end, and every host and path
//! built from pieces.

use super::*;

const CLAUDE: &str = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9&code_challenge=Xk3vQ9pLm2RtYw8ZbNc4HdFg7JsKe1UaVo6&state=Qm8vT2xRk9LpWn3ZcYb7HdFs4JgKe1UaVo6A";
const OPENAI: &str = "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&state=Lp9Wn3ZcYb7HdFs4JgKe";
const DEVICE: &str = "https://github.com/login/device";

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// `text` in rows of `width`, each inside `edges`, padded to the full width in a box.
fn rows(text: &str, width: usize, edges: (&str, &str), down: &str) -> String {
    let rows: Vec<String> = text
        .as_bytes()
        .chunks(width)
        .map(|row| {
            let row = String::from_utf8_lossy(row);
            if edges.1.is_empty() {
                format!("{}{row}", edges.0)
            } else {
                format!("{}{row:width$}{}", edges.0, edges.1)
            }
        })
        .collect();
    rows.join(down)
}

/// A sign-in URL is found whole, and nothing else, however the terminal breaks it: two URLs, with
/// and without words before them, 57 widths, nine ways to the next row and four kinds of margin.
/// A row of less than `MIN_WRAPPED_LINE` before the last one is out of bounds.
#[test]
fn a_wrapped_url_is_found_whole() {
    let downs = [
        "\n",
        "\r\n",
        "\r\r\n",
        "\u{1b}[39m\r\n\u{1b}[38;5;246m",
        "\r\u{1b}[39m\u{1b}[K\n",
        "\r\u{1b}[1B",
        "\r\u{1b}[B",
        "\u{1b}[E",
        "\u{1b}[39m\u{1b}[5;1H\u{1b}[2m",
    ];
    let margins = [("", ""), ("   ", ""), ("", "  "), ("│ ", " │")];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (url, lead) in [(CLAUDE, ""), (CLAUDE, "Open: "), (OPENAI, ""), (OPENAI, "Open: ")] {
        for width in (20..76).chain([400]) {
            for down in downs {
                for edges in margins {
                    let url_rows = rows(&format!("{lead}{url}"), width, edges, down);
                    let blank = rows(" ", width, edges, down);
                    let screen = format!(
                        "Sign in:{down}{url_rows}{down}{blank}{down}Paste code here if prompted >"
                    );
                    cases += 1;
                    let got = Scanner::default().scan(&screen);
                    if got != [url] {
                        wrong.push(format!("{lead}{width} {down:?} {edges:?}: {got:?}"));
                    }
                }
            }
        }
    }
    searched(cases, &wrong);
}

fn screens() -> Vec<String> {
    let link = |row: &str, end: &str| format!("\u{1b}]8;id=1;{CLAUDE}{end}{row}\u{1b}]8;;{end}");
    let labelled: Vec<String> =
        rows(CLAUDE, 60, ("", ""), "\n").split('\n').map(|row| link(row, "\u{7}")).collect();
    let boxed = rows(CLAUDE, 60, ("│ ", " │"), "\r\n");
    [
        CLAUDE.to_owned(),
        format!("╭────╮\r\n{boxed}\r\n╰────╯"),
        rows(CLAUDE, 60, ("", ""), "\u{1b}[39m\u{1b}[3;1H\u{1b}[38;5;246m"),
        rows(CLAUDE, 60, ("  ", ""), "\u{1b}[39m\r\u{1b}[1B\u{1b}[38;5;246m"),
        labelled.join("\r\n"),
        link("here", "\u{1b}\\"),
    ]
    .map(|url| {
        format!("\u{1b}[2J\u{1b}[HUse this URL:\r\n\r\n{url}\u{1b}[0m\r\n\r\nPaste the code here >")
    })
    .into()
}

/// What a fresh scanner raises for `chunks`, repeats left out.
fn raised<'a>(chunks: impl Iterator<Item = &'a [u8]>) -> Vec<String> {
    let mut scanner = Scanner::default();
    let mut got: Vec<String> =
        chunks.flat_map(|chunk| scanner.scan(&String::from_utf8_lossy(chunk))).collect();
    got.dedup();
    got
}

/// The same one URL is raised wherever the output is cut into chunks, and never a part of it: six
/// screens, cut in two at every byte, and byte by byte.
#[test]
fn a_chunk_may_end_anywhere() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (number, screen) in screens().iter().enumerate() {
        let bytes = screen.as_bytes();
        for at in 0..=bytes.len() {
            let got = raised([&bytes[..at], &bytes[at..]].into_iter());
            cases += 1;
            if got != [CLAUDE] {
                wrong.push(format!("screen {number}, cut at {at}: {got:?}"));
            }
        }
        let got = raised(bytes.chunks(1));
        cases += 1;
        if got != [CLAUDE] {
            wrong.push(format!("screen {number}, byte by byte: {got:?}"));
        }
    }
    searched(cases, &wrong);
}

/// What stands on the next row or in the label of a link does not become part of the URL. After a
/// long URL a single word on the very next row could be its last piece, so that is left out.
#[test]
fn a_neighbour_is_not_part_of_the_url() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut check = |screen: String, want: &[&str]| {
        cases += 1;
        let got = Scanner::default().scan(&screen);
        if got != want {
            wrong.push(format!("{screen:?}: {got:?}"));
        }
    };
    let end = "\r\n\r\nWaiting for you";
    for next in ["ABCD-1234", "Cancel", "Esc", "https://example.com/x", "Paste it", "[x]"] {
        for url in [CLAUDE, OPENAI, DEVICE] {
            for blank in ["\n\n", "\r\n\r\n", "\r\u{1b}[2B", "\u{1b}[3B", "\r\n│   │\r\n"] {
                check(format!("Open\r\n{url}{blank}{next}{end}"), &[url]);
            }
            for close in ["\u{7}", "\u{1b}\\"] {
                let label = format!("\u{1b}]8;;{url}{close}{next}\u{1b}]8;;{close}");
                check(format!("Open\r\n{label}{end}"), &[url]);
                check(format!("Open {url}\r\n{label}{end}"), &[url]);
            }
            if url == DEVICE || next.starts_with("https:") {
                for down in ["\n", "\r\n", " │\r\n│ ", "\u{1b}[4;1H"] {
                    check(format!("Open\r\n{url}{down}{next}{end}"), &[url]);
                }
            }
        }
    }
    check(format!("{CLAUDE}\r\n{OPENAI}\r\n{DEVICE}{end}"), &[CLAUDE, OPENAI, DEVICE]);
    searched(cases, &wrong);
}

/// The pages a sign-in link may open, written down apart from the code.
fn known(url: &str) -> bool {
    let page = url.split(['?', '#']).next().unwrap_or("");
    let page = page.strip_suffix('/').unwrap_or(page);
    [
        "https://claude.com/cai/oauth/authorize",
        "https://claude.ai/oauth/authorize",
        "https://platform.claude.com/oauth/authorize",
        "https://console.anthropic.com/oauth/authorize",
        "https://auth.openai.com/oauth/authorize",
        "https://github.com/login/device",
        "https://github.com/login/oauth/authorize",
    ]
    .contains(&page)
}

/// A link to any other host or page is never raised: every four of 15 pieces after `https://`.
/// The bare ones among them that are known pages are raised.
#[test]
fn a_foreign_link_is_never_raised() {
    const PIECES: [&str; 15] = [
        "",
        "claude.com",
        "auth.openai.com",
        "evil.example",
        ".",
        "@",
        ":443",
        "/cai/oauth/authorize",
        "/oauth/authorize",
        "?u=https://claude.com",
        "#",
        "\r\n",
        "\u{1b}[31m",
        "\u{1b}]8;;https://evil.example/oauth/authorize\u{7}",
        "é",
    ];
    let count = PIECES.len();
    let mut raised = 0;
    let mut wrong = Vec::new();
    for number in 0..count.pow(4) {
        let picked = [
            number / count.pow(3),
            number / count.pow(2) % count,
            number / count % count,
            number % count,
        ];
        let link: String = picked.iter().map(|i| PIECES[*i]).collect();
        // Two words: a single one on the row below could be the last piece of the link.
        let got = Scanner::default().scan(&format!("https://{link} now or later"));
        raised += got.len();
        let missed = known(&format!("https://{link}")) && got.is_empty();
        if missed || !got.iter().all(|url| known(url)) {
            wrong.push(format!("{link:?}: {got:?}"));
        }
    }
    assert!(raised > 100, "{raised}");
    searched(count.pow(4), &wrong);
}
