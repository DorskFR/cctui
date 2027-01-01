//! [`markdown_text`] ports `renderMarkdown` (`webui/src/lib/markdown.ts`) to its visible text.
//!
//! [`fold`] twins `foldSearchText` (`webui/src/lib/search.ts`): keep them in
//! step, `fixtures/parity/searchText.json` replays both.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

/// Any phrase up to [`OVERLAP_BYTES`] lies whole inside at least one chunk.
pub const CHUNK_BYTES: usize = 4096;
pub const OVERLAP_BYTES: usize = 512;
/// Folded text indexed per event; the rest of a huge tool output is not.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// An unbroken run of base64/hex alphabet this long is a payload, not prose.
const BLOB_RUN: usize = 200;
/// `QUOTE_DEPTH_MAX` of the webui: deeper `>` are text.
const QUOTE_DEPTH_MAX: usize = 8;
/// How far back from a chunk's end a space is preferred as the cut.
const CUT_SLACK: usize = 256;

const BLOCK_L: char = '\u{E000}';
const BLOCK_R: char = '\u{E001}';
const USER_PREFIX: &str = "▷ User:";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static search regex")
}

static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"[\x1B\x{9B}][\[\]()#;?]*(?:(?:(?:(?:;[-a-zA-Z0-9/#&.:=?%@~_]+)*|[a-zA-Z0-9]+(?:;[-a-zA-Z0-9/#&.:=?%@~_]*)*)?\x07)|(?:(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-PR-TZcf-ntqry=><~]))",
    )
});
static C0: LazyLock<Regex> = LazyLock::new(|| re(r"[\x00-\x08\x0B-\x1F\x7F]"));
static IMG_MARKER: LazyLock<Regex> =
    LazyLock::new(|| re(r"!\[[^\]]*\]\(cctui-img://(?:[A-Za-z0-9_-]+/)?[A-Za-z0-9-]+\)"));
static FENCE: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)```([^\n`]*)(\n?)(.*?)```"));
static TABLE_DELIM: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[ \t]*\|?[ \t]*:?-+:?[ \t]*(?:\|[ \t]*:?-+:?[ \t]*)*\|?[ \t]*$"));
static TABLE_PIPED: LazyLock<Regex> = LazyLock::new(|| re(r"^[ \t]*\|.*\|[ \t]*$"));
static INLINE_CODE: LazyLock<Regex> = LazyLock::new(|| re(r"`((?:[^`\n]|\n[ \t]*[^`\s])+\n?)`"));
static LINK: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\[([^\]]+)\]\(https?://[^\s)<>"'\x{E000}\x{E001}]+\)"#));
static BARE_URL: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(^|[^A-Za-z0-9])(https?://[^\s<>"'\x{E000}\x{E001}]+)"#));
static ITALIC_OPEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[^\p{L}\p{N}_])_+(?:\S[^\n]*)?$"));
static MARKS: LazyLock<Regex> = LazyLock::new(|| re(r"\*+|_+|~+"));
static RULE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[ \t]{0,3}(?:(?:-[ \t]*){3,}|(?:\*[ \t]*){3,}|(?:_[ \t]*){3,})$"));
static ITEM: LazyLock<Regex> = LazyLock::new(|| re(r"^([ \t]*)([-*]|\d{1,3}[.)])[ \t]+(\S.*)$"));
static TASK: LazyLock<Regex> = LazyLock::new(|| re(r"^\[[ xX]\][ \t]+(\S.*)$"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"^#{1,6}[ \t]+(.+)$"));
static QUOTE_MARK: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^>[ \t]?"));
/// Text that is shown as written, whatever its lines start with.
static LITERAL: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?is)```.*?```|`[^`\n]+`|<unredacted>.*?</unredacted>"));
static BLOCK_REF: LazyLock<Regex> = LazyLock::new(|| re(r"\x{E000}(\d+)\x{E001}"));

/// `stripAnsi` from `webui/src/lib/highlight.ts`.
#[must_use]
pub fn strip_ansi(s: &str) -> String {
    let s = ANSI.replace_all(s, "");
    C0.replace_all(&s, "").into_owned()
}

/// `text` with the blocks its placeholders stand for.
fn restore(text: &str, blocks: &[String]) -> String {
    let block = |c: &regex::Captures<'_>| {
        c[1].parse::<usize>().ok().and_then(|i| blocks.get(i)).cloned().unwrap_or_default()
    };
    BLOCK_REF.replace_all(text, block).into_owned()
}

fn stash(blocks: &mut Vec<String>, text: String) -> String {
    blocks.push(text);
    format!("{BLOCK_L}{}{BLOCK_R}", blocks.len() - 1)
}

/// `splitRow`: cells of one GFM table row, honouring `\|`.
fn split_row(row: &str) -> Vec<String> {
    let t = row.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'|') {
            cur.push('|');
            chars.next();
        } else if c == '|' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    cells.push(cur);
    cells
}

fn table_text(header: &str, rows: &[&str], blocks: &mut Vec<String>) -> String {
    let mut row = |r: &str| {
        let cells: Vec<String> =
            split_row(r).iter().map(|c| emphasis(&hold_atoms(c.trim(), blocks))).collect();
        cells.join(" ")
    };
    let mut lines = vec![row(header)];
    lines.extend(rows.iter().map(|r| row(r)));
    format!("\n{}\n", lines.join("\n"))
}

/// `replaceTables`.
fn replace_tables(text: &str, blocks: &mut Vec<String>) -> String {
    if !text.contains('|') {
        return text.to_owned();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let head = lines[i];
        let delim = lines.get(i + 1).copied().unwrap_or_default();
        let mut to = i + 2;
        if head.contains('|') && delim.contains('|') && TABLE_DELIM.is_match(delim) {
            let piped = TABLE_PIPED.is_match(head) && TABLE_PIPED.is_match(delim);
            let cells = split_row(delim).len();
            let is_row = |l: &&str| {
                if piped {
                    l.trim_start_matches([' ', '\t']).starts_with('|')
                } else {
                    l.contains('|')
                }
            };
            if piped || (cells > 1 && split_row(head).len() == cells) {
                while lines.get(to).is_some_and(is_row) {
                    to += 1;
                }
            }
        }
        if to > i + 2 {
            let table = restore(&table_text(head, &lines[i + 2..to], blocks), blocks);
            out.push(stash(blocks, table));
            i = to;
        } else {
            out.push(head.to_owned());
            i += 1;
        }
    }
    out.join("\n")
}

/// `urlEnd`: how much of `raw` is the URL.
fn url_end(raw: &str, before: &str) -> usize {
    let italic = ITALIC_OPEN.is_match(before);
    let closing = |c: char| ".,;:!?*~".contains(c) || (italic && c == '_');
    let mut url = raw;
    loop {
        let mut next = url.trim_end_matches(closing);
        if (next.ends_with(')') && !next.contains('('))
            || (next.ends_with(']') && !next.contains('['))
        {
            next = &next[..next.len() - 1];
        }
        if next.len() == url.len() {
            return url.len();
        }
        url = next;
    }
}

/// `holdAtoms`: code, links and URLs as placeholders, so no marker in them counts.
fn hold_atoms(s: &str, blocks: &mut Vec<String>) -> String {
    let s = INLINE_CODE.replace_all(s, |c: &regex::Captures<'_>| {
        let code = restore(&c[1], blocks);
        stash(blocks, code)
    });
    let s = LINK.replace_all(&s, |c: &regex::Captures<'_>| {
        let text = restore(&emphasis(&c[1]), blocks);
        stash(blocks, text)
    });
    BARE_URL
        .replace_all(&s, |c: &regex::Captures<'_>| {
            let raw = &c[2];
            let at = c.get(2).map_or(0, |m| m.start());
            let line = &s[s[..at].rfind('\n').map_or(0, |i| i + 1)..at];
            let from = line.char_indices().rev().nth(199).map_or(0, |(i, _)| i);
            let end = url_end(raw, &line[from..]);
            format!("{}{}{}", &c[1], stash(blocks, raw[..end].to_owned()), &raw[end..])
        })
        .into_owned()
}

/// A letter or digit of a script that puts spaces between words.
fn is_letter(c: char) -> bool {
    let unspaced = matches!(c,
        '\u{0E00}'..='\u{0E7F}' | '\u{2E80}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}'
        | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}');
    c.is_alphanumeric() && !unspaced
}

fn can_open(c: char, n: usize, prev: Option<char>, next: Option<char>) -> bool {
    let Some(next) = next.filter(|n| !n.is_whitespace() && !")]},;".contains(*n)) else {
        return false;
    };
    if n == 1 && c != '_' && "/.".contains(next) {
        return false;
    }
    prev.is_none_or(|p| !(n == 1 && p == '.' || is_letter(p) || "/\\$@#%^".contains(p)))
}

fn can_close(n: usize, prev: Option<char>, next: Option<char>, after: Option<char>) -> bool {
    if prev.is_none_or(|p| p.is_whitespace() || "([{".contains(p)) {
        return false;
    }
    match next {
        None => true,
        Some('.') => !after.is_some_and(is_letter),
        Some(c) if is_letter(c) => n == 2 && !c.is_numeric(),
        Some(c) => !"/\\$@#%^".contains(c),
    }
}

struct Opener {
    mark: char,
    left: usize,
    line: usize,
    path: bool,
    part: usize,
}

/// `OPEN_MAX` of the webui.
const OPEN_MAX: usize = 32;

/// `emphasis` without its tags: the markers that mean something are gone.
fn emphasis(s: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut open: Vec<Opener> = Vec::new();
    let (mut at, mut line) = (0, 0);
    for m in MARKS.find_iter(s) {
        let mark = s[m.start()..].chars().next().unwrap_or_default();
        let n = m.len();
        let gap = &s[at..m.start()];
        line += gap.matches('\n').count();
        parts.push(gap.to_owned());
        at = m.end();
        parts.push(m.as_str().to_owned());
        if n > if mark == '~' { 2 } else { 3 } {
            continue;
        }
        let part = parts.len() - 1;
        let prev = s[..m.start()].chars().next_back();
        let mut rest = s[at..].chars();
        let next = rest.next();
        let mut left = n;
        if can_close(n, prev, next, rest.next()) {
            while left > 0 {
                let found = open.iter().rposition(|o| {
                    o.mark == mark
                        && (o.left == left || o.left == 3 || left == 3)
                        && (o.line == line || o.left.min(left) > 1)
                        && !(o.path && prev == Some('/'))
                });
                let Some(i) = found else { break };
                let taken = open[i].left.min(left);
                open[i].left -= taken;
                left -= taken;
                parts[open[i].part].truncate(open[i].left);
                parts[part].truncate(left);
                open.truncate(if open[i].left > 0 { i + 1 } else { i });
            }
        }
        if left == n && can_open(mark, n, prev, next) {
            if open.len() == OPEN_MAX {
                open.remove(0);
            }
            let path = matches!(next, Some('/' | '*' | '.'));
            open.push(Opener { mark, left, line, path, part });
        }
    }
    parts.push(s[at..].to_owned());
    parts.concat()
}

fn indent_of(line: &str) -> usize {
    line.chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// `emphasisByBlock` and `layout`: no bullets, boxes, rules or heading marks; numbers stay.
fn lines_text(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut buf: Vec<String> = Vec::new();
    let mut item: Option<usize> = None;
    let flush = |buf: &mut Vec<String>, out: &mut Vec<String>| {
        if !buf.is_empty() {
            out.push(emphasis(&buf.join("\n")));
            buf.clear();
        }
    };
    for line in text.split('\n') {
        if line.trim().is_empty() {
            flush(&mut buf, &mut out);
            out.push(String::new());
        } else if RULE.is_match(line) {
            flush(&mut buf, &mut out);
            item = None;
        } else if let Some(c) = ITEM.captures(line) {
            flush(&mut buf, &mut out);
            item = Some(indent_of(line));
            buf.push(if matches!(&c[2], "-" | "*") {
                TASK.replace(&c[3], "${1}").into_owned()
            } else {
                format!("{} {}", &c[2], &c[3])
            });
        } else if let Some(c) = HEADING.captures(line) {
            flush(&mut buf, &mut out);
            out.push(emphasis(&c[1]));
            item = None;
        } else {
            if item.is_some_and(|i| indent_of(line) < i + 2) {
                flush(&mut buf, &mut out);
                item = None;
            }
            buf.push(line.to_owned());
        }
    }
    flush(&mut buf, &mut out);
    out.join("\n")
}

/// `replaceQuotes`: each run of `>` lines outside literal text as what `render`
/// makes of it.
fn replace_quotes(src: &str, mut render: impl FnMut(&str) -> String) -> String {
    let line_end = |at: usize| src[at..].find('\n').map_or(src.len(), |i| at + i);
    let quoted = |at: usize| src.as_bytes().get(at) == Some(&b'>');
    let mut next = LITERAL.find(src);
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    loop {
        let mut end = line_end(pos);
        if quoted(pos) {
            while quoted(end + 1) {
                end = line_end(end + 1);
            }
            out.push_str(&render(&QUOTE_MARK.replace_all(&src[pos..end], "")));
        } else {
            let mut from = pos;
            loop {
                if next.is_some_and(|m| m.start() < from) {
                    next = LITERAL.find_at(src, from);
                }
                let Some(literal) = next.filter(|m| m.start() < end) else { break };
                from = literal.end();
                if from > end {
                    end = line_end(from);
                }
            }
            out.push_str(&src[pos..end]);
        }
        if end >= src.len() {
            return out;
        }
        out.push('\n');
        pos = end + 1;
    }
}

/// The visible text of `renderMarkdown(src, { sessionId })`.
#[must_use]
pub fn markdown_text(src: &str) -> String {
    // A placeholder in the message itself would stand for a block, and tables of
    // them for ever larger ones.
    level_text(&strip_ansi(src).replace([BLOCK_L, BLOCK_R], ""), 0)
}

fn level_text(src: &str, depth: usize) -> String {
    let mut blocks: Vec<String> = Vec::new();
    let src = if depth < QUOTE_DEPTH_MAX {
        replace_quotes(src, |inner| {
            stash(&mut blocks, format!("\n{}\n", level_text(inner, depth + 1)))
        })
    } else {
        src.to_owned()
    };
    let s = FENCE
        .replace_all(&src, |c: &regex::Captures<'_>| {
            // On one line there is no language, only code.
            let code = if c[2].is_empty() { [&c[1], &c[3]].concat() } else { c[3].to_owned() };
            stash(&mut blocks, format!("\n{}\n", code.strip_suffix('\n').unwrap_or(&code)))
        })
        .into_owned();
    // After the fences: in code a picture's marker is text.
    let s = IMG_MARKER.replace_all(&s, "");
    let s = replace_tables(&s, &mut blocks);
    let s = lines_text(&hold_atoms(&s, &mut blocks));
    restore(&s, &blocks)
}

/// NFKC, typographic quotes to straight ones, list bullets and every
/// whitespace run to one space, invisible characters dropped. Case is kept.
#[must_use]
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.nfkc() {
        let c = match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => '"',
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}' => {
                continue;
            }
            '•' => ' ',
            c => c,
        };
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    out
}

const fn is_blob_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')
}

/// Replace every run of [`BLOB_RUN`]+ base64/hex-alphabet characters with a
/// space: inline images, keys and dumps nobody reads or searches.
#[must_use]
pub fn strip_blobs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run_start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        if is_blob_char(c) {
            run_start.get_or_insert(i);
            continue;
        }
        if let Some(start) = run_start.take() {
            push_run(&mut out, &s[start..i]);
        }
        out.push(c);
    }
    if let Some(start) = run_start {
        push_run(&mut out, &s[start..]);
    }
    out
}

fn push_run(out: &mut String, run: &str) {
    if run.len() >= BLOB_RUN {
        out.push(' ');
    } else {
        out.push_str(run);
    }
}

fn push_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Number(n) => out.push(n.to_string()),
        Value::Array(items) => items.iter().for_each(|i| push_strings(i, out)),
        Value::Object(map) => map.values().for_each(|i| push_strings(i, out)),
        _ => {}
    }
}

/// Text blocks of a content array; image and document blocks are skipped.
fn push_blocks(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|i| push_blocks(i, out)),
        Value::Object(map) => match map.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = map.get("text").and_then(Value::as_str) {
                    out.push(t.to_owned());
                }
            }
            Some("image" | "document") => {}
            _ => {
                if let Some(c) = map.get("content") {
                    push_blocks(c, out);
                }
            }
        },
        _ => {}
    }
}

/// Whether an array holds content blocks rather than data that a tool printed.
fn is_content(items: &[Value]) -> bool {
    let kind = |item: &Value| item.get("type").and_then(Value::as_str).map(str::to_owned);
    let kinds: Vec<Option<String>> = items.iter().map(kind).collect();
    kinds.iter().all(Option::is_some)
        && kinds.iter().flatten().any(|k| matches!(k.as_str(), "text" | "image" | "document"))
}

/// A tool result's `output_summary`: plain text, or a stringified content
/// array whose text blocks are the readable part.
fn tool_result_text(summary: &str) -> String {
    if summary.trim_start().starts_with('[')
        && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(summary)
        && is_content(&items)
    {
        let mut parts = Vec::new();
        for item in &items {
            push_blocks(item, &mut parts);
        }
        return strip_ansi(&parts.join("\n"));
    }
    strip_ansi(summary)
}

/// The raw visible text of a canonical client payload ([`cctui_server_kernel::normalize::for_client`]).
fn visible_text(v: &Value) -> String {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
    match s("type") {
        "text" => {
            let content = s("content");
            let body = content.strip_prefix(USER_PREFIX).unwrap_or(content);
            markdown_text(body)
        }
        "reply" | "compact_summary" => markdown_text(s("content")),
        "turn_summary" => strip_ansi(s("detail")),
        "tool_call" => {
            let mut parts = vec![s("tool").to_owned()];
            if let Some(input) = v.get("input") {
                push_strings(input, &mut parts);
            }
            strip_ansi(&parts.join("\n"))
        }
        "tool_result" => tool_result_text(s("output_summary")),
        _ => String::new(),
    }
}

/// Largest char boundary at or below `i`.
const fn floor_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The folded searchable text of a canonical client payload, capped at
/// [`MAX_TEXT_BYTES`].
#[must_use]
pub fn client_text(v: &Value) -> String {
    let mut text = fold(&strip_blobs(&visible_text(v)));
    text.truncate(floor_boundary(&text, MAX_TEXT_BYTES));
    text
}

/// Split `text` into chunks of at most [`CHUNK_BYTES`], each starting
/// [`OVERLAP_BYTES`] or more before the previous one ended, cut at a space
/// when one is near the end.
#[must_use]
pub fn chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    if text.is_empty() {
        return out;
    }
    let mut start = 0;
    while text.len() - start > CHUNK_BYTES {
        let hard = floor_boundary(text, start + CHUNK_BYTES);
        let end = text[start..hard]
            .rfind(' ')
            .map(|i| start + i)
            .filter(|&i| i > hard - CUT_SLACK)
            .unwrap_or(hard);
        out.push(&text[start..end]);
        start = floor_boundary(text, end - OVERLAP_BYTES);
    }
    out.push(&text[start..]);
    out
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use serde_json::json;

    use super::*;

    fn rendered(md: &str) -> String {
        fold(&markdown_text(md))
    }

    #[test]
    fn parity_with_the_webui_renderer() {
        let fx: Value =
            serde_json::from_str(include_str!("../../../fixtures/parity/searchText.json")).unwrap();
        let cases = |k: &str| fx[k].as_array().unwrap().clone();
        for c in cases("markdownText") {
            assert_eq!(rendered(c["md"].as_str().unwrap()), c["out"], "{c}");
        }
        for c in cases("fold") {
            assert_eq!(fold(c["s"].as_str().unwrap()), c["out"], "{c}");
        }
    }

    #[test]
    fn inline_code_markers_vanish_so_a_copied_phrase_matches() {
        let text = rendered("Change the gate to `master...HEAD` (three dots).");
        assert_eq!(text, "Change the gate to master...HEAD (three dots).");
        let q = fold("Change the gate to master...HEAD (three dots).");
        assert!(text.contains(&q));
    }

    #[test]
    fn emphasis_links_headings_quotes_and_lists_render_to_their_text() {
        assert_eq!(rendered("a **bold** and *it* word"), "a bold and it word");
        assert_eq!(rendered("see [the docs](https://x.dev/a?b=1) now"), "see the docs now");
        assert_eq!(rendered("## Title here\nbody"), "Title here body");
        assert_eq!(rendered("> quoted line"), "quoted line");
        assert_eq!(rendered("- one\n- two"), "one two");
        assert_eq!(rendered("x ![shot](cctui-img://ab-12) y"), "x y");
    }

    #[test]
    fn fenced_code_keeps_its_body_and_drops_the_fence_and_language() {
        assert_eq!(rendered("run:\n```bash\nls -la `pwd`\n```\ndone"), "run: ls -la `pwd` done");
    }

    #[test]
    fn tables_render_cells_without_pipes() {
        let md = "| a | **b** |\n|---|:-:|\n| c \\| d | e |\n";
        assert_eq!(rendered(md), "a b c | d e");
    }

    #[test]
    fn fold_straightens_quotes_and_collapses_whitespace() {
        assert_eq!(fold("it\u{2019}s \u{201C}fine\u{201D}"), "it's \"fine\"");
        assert_eq!(fold("  a\n\n\tb\u{00A0}c\u{200B}d  "), "a b cd");
        assert_eq!(fold("ﬁle １２"), "file 12");
    }

    #[test]
    fn a_multi_line_copy_matches_soft_and_hard_breaks() {
        let text = rendered("first line\nsecond *line*\n\nthird");
        assert!(text.contains(&fold("first line\r\nsecond line\nthird")));
    }

    #[test]
    fn ansi_and_control_bytes_are_stripped() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m\r\n"), "red\n");
    }

    #[test]
    fn image_blocks_and_base64_runs_are_not_indexed() {
        let blob = "iVBORw0KGgo".repeat(60);
        let summary = json!([
            {"type": "text", "text": "Screenshot taken"},
            {"type": "image", "source": {"type": "base64", "data": blob}},
        ])
        .to_string();
        let v = json!({"type": "tool_result", "output_summary": summary});
        let text = client_text(&v);
        assert_eq!(text, "Screenshot taken");

        let inline =
            json!({"type": "text", "content": format!("look data:image/png;base64,{blob} ok")});
        let text = client_text(&inline);
        assert!(!text.contains("iVBOR"), "{text}");
        assert!(text.starts_with("look") && text.ends_with("ok"));
    }

    #[test]
    fn tool_calls_index_the_tool_and_input_values_not_json_syntax() {
        let v = json!({"type": "tool_call", "tool": "Bash", "input": {"command": "git diff\nmaster...HEAD"}});
        assert_eq!(client_text(&v), "Bash git diff master...HEAD");
    }

    #[test]
    fn user_turns_drop_the_storage_prefix() {
        let v = json!({"type": "text", "content": "▷ User: please *run* it"});
        assert_eq!(client_text(&v), "please run it");
    }

    #[test]
    fn chunks_overlap_so_text_after_8_kb_and_across_cuts_is_found() {
        let text =
            fold(&format!("{} needle phrase here {}", "word ".repeat(2000), "tail ".repeat(800)));
        let parts = chunks(&text);
        assert!(parts.len() >= 3, "{}", parts.len());
        assert!(parts.iter().all(|p| p.len() <= CHUNK_BYTES));
        assert!(parts.iter().any(|p| p.contains("needle phrase here")));
    }

    #[test]
    fn every_short_window_lies_inside_some_chunk() {
        let text = (0..3000).fold(String::new(), |mut acc, i| {
            let _ = write!(acc, "w{i} ");
            acc
        });
        let text = fold(&text);
        let parts = chunks(&text);
        let mut i = 0;
        while i + OVERLAP_BYTES <= text.len() {
            let w = &text[i..i + OVERLAP_BYTES];
            assert!(parts.iter().any(|p| p.contains(w)), "window at {i}");
            i += 97;
        }
    }

    #[test]
    fn chunks_respect_char_boundaries() {
        let text = "é".repeat(5000);
        let parts = chunks(&text);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.chars().all(|c| c == 'é')));
    }

    #[test]
    fn client_text_is_capped() {
        let v = json!({"type": "tool_result", "output_summary": "ab ".repeat(200_000)});
        assert!(client_text(&v).len() <= MAX_TEXT_BYTES);
    }
}
