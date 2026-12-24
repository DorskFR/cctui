const MAX_TERMS: usize = 8;

/// Whitespace-split into terms, but a `"…"`-quoted span stays a single exact
/// term (spaces preserved).
///
/// Mirrors the server's tokenizer; terms are AND-matched server-side and
/// highlighted client-side with the same split.
#[must_use]
pub fn tokenize_query(q: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    for c in q.chars() {
        if c == '"' {
            if !cur.is_empty() {
                terms.push(std::mem::take(&mut cur));
            }
            cur.clear();
            in_quote = !in_quote;
        } else if c.is_whitespace() && !in_quote {
            if !cur.is_empty() {
                terms.push(std::mem::take(&mut cur));
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        terms.push(cur);
    }
    terms.truncate(MAX_TERMS);
    terms
}

/// One lowercase char per input char: index alignment with the original text is
/// what lets a match be spliced back with its original casing.
fn lower(chars: &[char]) -> Vec<char> {
    chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect()
}

/// Longest term first, so a term that is a prefix of another does not shadow it.
fn ordered_terms(terms: &[String]) -> Vec<Vec<char>> {
    let mut kept: Vec<Vec<char>> =
        terms.iter().filter(|t| !t.is_empty()).map(|t| t.chars().collect()).collect();
    kept.sort_by_key(|t| std::cmp::Reverse(t.len()));
    kept
}

/// Non-overlapping `[start, end)` char ranges, left to right.
fn ranges(text: &[char], terms: &[Vec<char>]) -> Vec<(usize, usize)> {
    let hay = lower(text);
    let needles: Vec<Vec<char>> = terms.iter().map(|t| lower(t)).collect();
    let mut hits = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let hit = needles
            .iter()
            .find(|n| !n.is_empty() && i + n.len() <= hay.len() && hay[i..i + n.len()] == n[..]);
        if let Some(n) = hit {
            hits.push((i, i + n.len()));
            i += n.len();
        } else {
            i += 1;
        }
    }
    hits
}

/// Char ranges of every term occurrence in `text`.
///
/// The caller styles a match itself: the TUI's transcript highlight.
#[must_use]
pub fn match_ranges(text: &str, terms: &[String]) -> Vec<(usize, usize)> {
    let needles = ordered_terms(terms);
    if needles.is_empty() {
        return Vec::new();
    }
    ranges(&text.chars().collect::<Vec<char>>(), &needles)
}

#[cfg(test)]
mod range_tests {
    use super::{match_ranges, tokenize_query};

    fn terms(q: &str) -> Vec<String> {
        tokenize_query(q)
    }

    #[test]
    fn ranges_cover_every_occurrence_case_insensitively() {
        assert_eq!(match_ranges("Parser parses", &terms("parse")), [(0, 5), (7, 12)]);
        assert_eq!(match_ranges("nothing here", &terms("zzz")), []);
        assert_eq!(match_ranges("anything", &terms("")), []);
    }

    #[test]
    fn a_longer_term_wins_over_one_that_prefixes_it() {
        assert_eq!(match_ranges("parser", &terms("parse parser")), [(0, 6)]);
    }

    #[test]
    fn ranges_index_chars_not_bytes() {
        let hits = match_ranges("héllo wörld", &terms("wörld"));
        assert_eq!(hits, [(6, 11)]);
        let chars: Vec<char> = "héllo wörld".chars().collect();
        let (start, end) = hits[0];
        assert_eq!(chars[start..end].iter().collect::<String>(), "wörld");
    }

    #[test]
    fn a_quoted_phrase_and_a_word_mark_every_hit() {
        let text = "Parser parses the parse tree";
        let chars: Vec<char> = text.chars().collect();
        let spliced: String = match_ranges(text, &terms("parse \"parses\""))
            .iter()
            .map(|(s, e)| chars[*s..*e].iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("|");
        assert_eq!(spliced, "Parse|parses|parse");
    }
}
