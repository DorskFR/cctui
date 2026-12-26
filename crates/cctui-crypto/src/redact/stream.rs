use std::collections::{BTreeMap, HashMap};

use regex::Regex;

use super::{CompiledPatterns, OverWords, redact_string};

pub const STREAM_HOLD_MAX: usize = 4096;

const KEY_BLOCK_OPEN: &str = "-----BEGIN ";
const KEY_BLOCK_CLOSE: &str = "-----END ";
const KEY_BLOCK_DASHES: &str = "-----";

/// `NAME =` and `label:` widen the hold to the line: the detector needs that
/// prefix in the same haystack as the value.
fn secret_hold_from(s: &str, unredacted: bool) -> usize {
    let floor = s.ceil_char_boundary(s.len().saturating_sub(STREAM_HOLD_MAX));
    if unredacted && let Some(at) = super::unredacted::open_at(&s[floor..]) {
        return floor + at;
    }
    if let Some(at) = s[floor..].rfind(KEY_BLOCK_OPEN) {
        let open = floor + at;
        let end = s[open..].find(KEY_BLOCK_CLOSE).and_then(|at| {
            let label = open + at + KEY_BLOCK_CLOSE.len();
            s[label..].find(KEY_BLOCK_DASHES).map(|n| label + n + KEY_BLOCK_DASHES.len())
        });
        // The end line has spaces of its own: no word cut inside the block.
        if end.is_none_or(|end| !s[end..].contains(char::is_whitespace)) {
            return open;
        }
    }
    let word = s
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    let line = s[..word].rfind('\n').map_or(0, |i| i + 1);
    let before = s[line..word].trim_end();
    let waits = before.ends_with(['=', ':']) || is_variable_name(before);
    let cut = if waits { line } else { word };
    let cut = cut.max(floor);
    // A span the word cut would split is only recognised whole.
    let spans = if unredacted { super::unredacted::spans(&s[floor..]) } else { Vec::new() };
    let split = spans.into_iter().find_map(|(start, end)| {
        let open = floor + start - super::unredacted::OPEN.len();
        (open < cut && cut < floor + end + super::unredacted::CLOSE.len()).then_some(open)
    });
    split.unwrap_or(cut)
}

/// `FOO_TOKEN` or `export FOO_TOKEN`, whose `=` may still be on its way.
fn is_variable_name(line: &str) -> bool {
    let name = line.trim_start();
    let name = name.strip_prefix("export").map_or(name, str::trim_start);
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Beyond this a match is waited for until the text is over.
const REACH_MAX: usize = 256;

/// Rather too often than once too few: a wrong yes only makes the text come later.
fn matches_over_words(regex: &str) -> bool {
    let regex = regex.replace(r"\\", "_").replace(r"\.", "").replace(r"[^\s", "[");
    let escapes = [r"\s", r"\W", r"\D", r"\n", r"\r", r"\t", r"\v", r"\f", r"\a"];
    let codes = [r"\x", r"\u", r"\U", r"\p", r"\P", r"\0"];
    regex.contains(char::is_whitespace)
        || [".", "[^", "[:"].iter().chain(&escapes).chain(&codes).any(|part| regex.contains(part))
}

/// The most characters `regex` can match, or more. Every character it matches takes at least one
/// of its own, times what a counted repeat says.
fn reach(regex: &str) -> Option<usize> {
    if regex.contains(['*', '+']) {
        return None;
    }
    let mut most = regex.chars().count();
    for (at, _) in regex.match_indices('{') {
        let inside = regex[at + 1..].split('}').next()?;
        let times = inside.rsplit(',').next()?.trim();
        if let Ok(times) = times.parse::<usize>() {
            most = most.checked_mul(times.max(1))?;
        } else if ![r"\p", r"\P", r"\x", r"\u", r"\U"].iter().any(|c| regex[..at].ends_with(c)) {
            return None;
        }
    }
    (most <= REACH_MAX).then_some(most)
}

pub(super) fn over_words(user: &[(String, String)]) -> OverWords {
    let wide = || user.iter().map(|(_, regex)| regex.as_str()).filter(|r| matches_over_words(r));
    OverWords {
        patterns: wide().filter_map(|regex| Regex::new(regex).ok()).collect(),
        reach: wide().map(reach).try_fold(0, |most, one| Some(most.max(one?))),
    }
}

/// Where the text is final for the patterns that match across words, too: no match can still
/// begin before it, and none that begins there reaches it.
fn hold_from(s: &str, patterns: &CompiledPatterns) -> usize {
    let words = |s: &str| secret_hold_from(s, patterns.honours_unredacted());
    let OverWords { patterns: wide, reach } = &patterns.over_words;
    if wide.is_empty() {
        return words(s);
    }
    let Some(reach) = reach else { return 0 };
    // One more: `\b` and `$` look at the character behind.
    let sure = s.char_indices().rev().nth(*reach).map_or(0, |(at, _)| at);
    let mut cut = words(s).min(words(&s[..sure]));
    while let Some(start) = wide
        .iter()
        .flat_map(|re| re.find_iter(s))
        .filter(|m| m.start() < cut && cut <= m.end())
        .map(|m| m.start())
        .min()
    {
        cut = words(&s[..start]);
    }
    cut
}

/// Returns `(redacted text to show now, raw tail)`. The tail is unredacted:
/// feed it back in front of the next chunk, never show it.
#[must_use]
pub fn split_streamed_secrets(s: &str, patterns: &CompiledPatterns) -> (String, String) {
    if patterns.is_empty() {
        return (s.to_owned(), String::new());
    }
    let cut = hold_from(s, patterns);
    let (ready, hold) = s.split_at(cut);
    let emit =
        redact_string(ready, patterns, &mut BTreeMap::new()).unwrap_or_else(|| ready.to_owned());
    (emit, hold.to_owned())
}

/// Text held back from the delta streams of each session's items.
///
/// The item fed last stands at the end. Nothing says that an item is over, and a server without the
/// turn-end signal gets none, so only the newest are kept.
#[derive(Default)]
pub struct Held(HashMap<String, Vec<(String, String)>>);

/// Far more than ever stream at the same time.
pub const HELD_ITEMS: usize = 64;

impl Held {
    pub fn take(&mut self, local_id: &str, item_id: &str) -> String {
        let Some(items) = self.0.get_mut(local_id) else { return String::new() };
        let at = items.iter().position(|(id, _)| id == item_id);
        at.map_or_else(String::new, |at| items.remove(at).1)
    }

    pub fn put(&mut self, local_id: &str, item_id: &str, text: String) {
        let items = self.0.entry(local_id.to_owned()).or_default();
        if items.len() >= HELD_ITEMS {
            items.remove(0);
        }
        items.push((item_id.to_owned(), text));
    }

    pub fn forget(&mut self, local_id: &str) {
        self.0.remove(local_id);
    }
}

#[cfg(test)]
mod tests;
