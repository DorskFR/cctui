//! Runaway model output: one short line repeated, tool-call markup written as
//! text, or leaked tokenizer special tokens.

use serde_json::{Value, json};

const MIN_REPEATS: usize = 20;
const SHORT_LINE: usize = 64;
const MIN_MARKUP_LINES: usize = 10;
const HEAD_LINES: usize = 40;
const HEAD_BYTES: usize = 4000;
const MARKUP_TAGS: &[&str] = &["function", "function_calls", "invoke", "parameter"];

/// The turn outcome detail for a turn whose output was elided.
pub const DEGRADED_DETAIL: &str = "turn degraded: runaway model output trimmed";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elided {
    pub text: String,
    pub repeated: usize,
    pub leaked_tokens: usize,
}

impl Elided {
    #[must_use]
    pub fn notice(&self) -> String {
        let mut parts = Vec::new();
        if self.repeated > 0 {
            parts.push(format!("{} repeated lines elided", self.repeated));
        }
        if self.leaked_tokens > 0 {
            parts.push(format!("{} leaked special tokens removed", self.leaked_tokens));
        }
        format!("· degenerate model output: {}", parts.join(", "))
    }

    #[must_use]
    pub fn notice_payload(&self, message_id: Option<&str>) -> Value {
        let text = self.notice();
        json!({
            "type": "text",
            "content": text,
            "role": "assistant",
            "text": text,
            "meta": true,
            "level": "warning",
            "degraded": true,
            "message_id": message_id,
        })
    }
}

#[must_use]
pub fn elide(text: &str) -> Option<Elided> {
    let (clean, leaked_tokens) = strip_special_tokens(text);
    let junk = junk_line(&clean);
    if junk.is_none() && leaked_tokens == 0 {
        return None;
    }
    let prose_lines = clean.lines().filter(|l| !l.trim().is_empty()).count();
    let leaking = leaked_tokens >= MIN_REPEATS && leaked_tokens * 2 > prose_lines;
    let mut repeated = 0;
    let mut kept = Vec::new();
    for line in clean.lines() {
        if junk.as_ref().is_some_and(|is_junk| is_junk(line.trim())) {
            repeated += 1;
        } else {
            kept.push(line);
        }
    }
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    // Only a runaway is cut to an excerpt: a leaked token costs no prose.
    let (mut head, omitted) =
        if junk.is_some() || leaking { head_excerpt(&kept) } else { (kept.join("\n"), 0) };
    let mut tail = Vec::new();
    if repeated > 0 {
        tail.push(format!("{repeated} repeated lines elided"));
    }
    if omitted > 0 {
        tail.push(format!("{omitted} more lines omitted"));
    }
    if !tail.is_empty() {
        if !head.is_empty() {
            head.push_str("\n\n");
        }
        head.push_str("… ");
        head.push_str(&tail.join(", "));
    }
    Some(Elided { text: head, repeated, leaked_tokens })
}

type JunkTest = Box<dyn Fn(&str) -> bool>;

fn junk_line(text: &str) -> Option<JunkTest> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let markup = lines.iter().filter(|l| is_markup_line(l)).count();
    if markup >= MIN_MARKUP_LINES {
        return Some(Box::new(is_markup_line));
    }
    let (line, count) = most_common_short_line(&lines)?;
    (count >= MIN_REPEATS && count * 2 > lines.len())
        .then(|| Box::new(move |l: &str| l == line) as JunkTest)
}

fn most_common_short_line(lines: &[&str]) -> Option<(String, usize)> {
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in lines.iter().filter(|l| l.chars().count() <= SHORT_LINE) {
        *counts.entry(line).or_default() += 1;
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(l, n)| (l.to_owned(), n))
}

/// A line made only of `<function…>`, `</invoke>`, `</function_calls>`-style tags,
/// also in the `<｜DSML｜invoke>` spelling.
fn is_markup_line(line: &str) -> bool {
    let mut rest = line.trim();
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('<') else { return false };
        let Some(end) = after.find('>') else { return false };
        let name = after[..end].trim_start_matches('/');
        let name = name.strip_prefix("｜DSML｜").unwrap_or(name);
        let name = name.split(|c: char| c.is_whitespace() || c == '=').next().unwrap_or_default();
        if !MARKUP_TAGS.contains(&name) {
            return false;
        }
        rest = after[end + 1..].trim_start();
    }
    true
}

/// Removes `<｜…｜>` tokens (fullwidth bars) a model leaked from its tokenizer.
/// A token has no blank, `<` or `>` inside: a lone opening half takes no prose.
fn strip_special_tokens(text: &str) -> (String, usize) {
    const OPEN: &str = "<｜";
    let mut out = String::with_capacity(text.len());
    let mut count = 0;
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let body = &rest[start + OPEN.len()..];
        let end =
            body.find(|c: char| matches!(c, '<' | '>') || c.is_whitespace()).unwrap_or(body.len());
        let (name, after) = body.split_at(end);
        if name.ends_with('｜')
            && let Some(after) = after.strip_prefix('>')
        {
            out.push_str(&rest[..start]);
            rest = after;
            count += 1;
        } else {
            out.push_str(&rest[..start + OPEN.len()]);
            rest = body;
        }
    }
    out.push_str(rest);
    (out, count)
}

fn head_excerpt(lines: &[&str]) -> (String, usize) {
    let mut head = String::new();
    let mut taken = 0;
    for line in lines.iter().take(HEAD_LINES) {
        if head.len() + line.len() > HEAD_BYTES {
            if taken == 0 {
                // Its start is shown; the line still counts as omitted.
                head.extend(line.chars().take(HEAD_BYTES / 4));
            }
            break;
        }
        if taken > 0 {
            head.push('\n');
        }
        head.push_str(line);
        taken += 1;
    }
    (head, lines.len() - taken)
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looping_closing_tags_are_elided_to_a_head_excerpt() {
        let text = format!("Here is the fix.\n{}", "</function>\n".repeat(500));
        let got = elide(&text).expect("degenerate");
        assert_eq!(got.repeated, 500);
        assert_eq!(got.text, "Here is the fix.\n\n… 500 repeated lines elided");
        assert!(got.notice().contains("500 repeated lines elided"));
    }

    #[test]
    fn mixed_tool_markup_lines_count_as_one_junk_class() {
        let block = "</invoke>\n</function_calls>\n<function_calls>\n<invoke name=\"x\">\n";
        let text = format!("Calling the tool.\n{}", block.repeat(10));
        let got = elide(&text).expect("degenerate");
        assert_eq!(got.repeated, 40);
        assert!(got.text.starts_with("Calling the tool."));
    }

    #[test]
    fn one_short_line_repeated_over_most_of_the_part_is_elided() {
        let text = format!("start\n{}", "</EDITED>\n".repeat(60));
        let got = elide(&text).expect("degenerate");
        assert_eq!(got.repeated, 60);
        assert_eq!(got.text, "start\n\n… 60 repeated lines elided");
    }

    #[test]
    fn leaked_special_tokens_are_removed_and_flagged() {
        let got = elide("ok<｜place▁holder▁no▁571｜> done").expect("degenerate");
        assert_eq!(got.leaked_tokens, 1);
        assert_eq!(got.repeated, 0);
        assert_eq!(got.text, "ok done");
        assert!(got.notice().contains("1 leaked special tokens removed"));
    }

    #[test]
    fn a_runaway_of_leaked_tokens_is_cut() {
        let text = format!("start\n{}end", "<｜end▁of▁sentence｜>\n".repeat(500));
        let got = elide(&text).expect("degenerate");
        assert_eq!(got.leaked_tokens, 500);
        assert!(got.text.starts_with("start\n"));
        assert!(got.text.lines().count() < 50, "{} lines", got.text.lines().count());
    }

    #[test]
    fn tokens_strewn_over_a_long_answer_cost_no_prose() {
        let lines: Vec<String> = (0..100).map(|i| format!("line {i}")).collect();
        let text = lines.join("\n").replace("0\n", "0<｜end▁of▁sentence｜>\n");
        let text = text.replace("5\n", "5<｜User｜>\n").replace("7\n", "7<｜User｜>\n");
        let got = elide(&text).expect("degenerate");
        assert_eq!((got.leaked_tokens, got.text), (30, lines.join("\n")));
    }

    #[test]
    fn looping_dsml_markup_before_a_leaked_token_is_elided() {
        let block = "<｜DSML｜function_calls>\n<｜DSML｜invoke name=\"x\">\n\
                     </｜DSML｜invoke>\n</｜DSML｜function_calls>\n";
        let text = format!("Calling it.\n{}<｜end▁of▁sentence｜>", block.repeat(100));
        let got = elide(&text).expect("degenerate");
        assert_eq!((got.repeated, got.leaked_tokens), (400, 1));
        assert_eq!(got.text, "Calling it.\n\n… 400 repeated lines elided");
    }

    #[test]
    fn the_head_excerpt_is_bounded() {
        let body = (0..200).map(|i| format!("line {i}\n")).collect::<Vec<_>>().concat();
        let text = format!("{body}{}", "</function>\n".repeat(50));
        let got = elide(&text).expect("degenerate");
        assert!(got.text.starts_with("line 0\n"));
        assert!(got.text.ends_with("… 50 repeated lines elided, 160 more lines omitted"));
    }

    #[test]
    fn normal_text_with_a_few_tags_is_untouched() {
        let text = "Claude-style tool calls look like this:\n\n```xml\n<function_calls>\n\
                    <invoke name=\"Read\">\n</invoke>\n</function_calls>\n```\n\nThat's all.";
        assert_eq!(elide(text), None);
    }

    #[test]
    fn a_long_answer_with_some_repeated_lines_is_untouched() {
        let body = (0..100).map(|i| format!("step {i}\n---\n")).collect::<Vec<_>>().concat();
        assert_eq!(elide(&body), None, "a repeated separator under half the lines is prose");
        assert_eq!(elide("}\n}\n}\nfn main() {}\n"), None);
    }
}
