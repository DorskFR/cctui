//! `<unredacted>…</unredacted>` spans exempt from the heuristic detectors only.
//! Opt-in: anything sent to a model provider must never honour them.

pub const OPEN: &str = "<unredacted>";
pub const CLOSE: &str = "</unredacted>";
pub const MAX_SPAN: usize = 4096;

pub fn spans(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if !s.contains("</") {
        return out;
    }
    let lower = s.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(OPEN) {
        let inner_start = from + at + OPEN.len();
        let rest = &lower[inner_start..];
        let Some(close) = rest.find(CLOSE) else { break };
        if let Some(reopen) = rest[..close].find(OPEN) {
            from = inner_start + reopen;
            continue;
        }
        if close > 0 && close <= MAX_SPAN {
            out.push((inner_start, inner_start + close));
        }
        from = inner_start + close + CLOSE.len();
    }
    out
}

pub fn covers(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    spans.iter().any(|&(s, e)| s <= start && end <= e)
}

pub fn open_at(s: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    let at = lower.rfind(OPEN)?;
    (!lower[at..].contains(CLOSE)).then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_span_yields_its_inner_range() {
        let s = "a <unredacted>xyz</unredacted> b";
        let got = spans(s);
        assert_eq!(got.len(), 1);
        assert_eq!(&s[got[0].0..got[0].1], "xyz");
    }

    #[test]
    fn tags_match_case_insensitively() {
        assert_eq!(spans("<UNREDACTED>x</Unredacted>").len(), 1);
    }

    #[test]
    fn an_unclosed_open_exempts_nothing() {
        assert!(spans("<unredacted>xyz").is_empty());
        assert_eq!(spans("<unredacted>x</unredacted> <unredacted>y").len(), 1);
    }

    #[test]
    fn spans_do_not_nest() {
        let s = "<unredacted>a <unredacted>b</unredacted> c</unredacted>";
        let got = spans(s);
        assert_eq!(got.len(), 1);
        assert_eq!(&s[got[0].0..got[0].1], "b");
    }

    #[test]
    fn an_oversized_body_exempts_nothing() {
        let big = format!("{OPEN}{}{CLOSE}", "a".repeat(MAX_SPAN + 1));
        assert!(spans(&big).is_empty());
        let max = format!("{OPEN}{}{CLOSE}", "a".repeat(MAX_SPAN));
        assert_eq!(spans(&max).len(), 1);
    }

    #[test]
    fn open_at_finds_only_an_unclosed_tag() {
        assert_eq!(open_at("ab <unredacted>x"), Some(3));
        assert_eq!(open_at("<unredacted>x</unredacted>"), None);
        assert_eq!(open_at("plain"), None);
    }
}
