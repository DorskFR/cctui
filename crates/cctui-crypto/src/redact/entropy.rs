//! Post-match checks for the run detectors, whose regexes alone would match
//! every long identifier, path and digest.

use super::floor_boundary;
use super::signin::in_public_oauth_param;

pub const MIN_BASE64_LEN: usize = 40;
pub const MIN_BASE64_ENTROPY: f64 = 4.5;
pub const MIN_BASE64_DIGITS: usize = 2;
pub const MIN_BASE64_CASE: usize = 4;
pub const MIN_HEX_LEN: usize = 48;
pub const MIN_HEX_ENTROPY: f64 = 3.4;
pub const DIGEST_HEX_LENS: [usize; 5] = [40, 56, 64, 96, 128];
/// More `/`, `-` or `_` than one per this many chars reads as a path or identifier.
pub const MAX_SEPARATOR_RATIO: usize = 12;
/// `ABCDEF`, `012345`: an alphabet constant or a fixture, never random data.
pub const MAX_ASCENDING_RUN: usize = 6;
const SRI_PREFIXES: [&str; 4] = ["sha1-", "sha256-", "sha384-", "sha512-"];
const DIGEST_LABELS: [&str; 2] = ["md5", "blake"];
const DIGEST_LABEL_WINDOW: usize = 12;
/// PEM body lines are at most this wide; only such runs can sit in a PEM block.
const PEM_LINE_MAX: usize = 76;
const PEM_LOOKBACK: usize = 4096;
const PEM_OPEN: &str = "-----BEGIN ";
/// A longer base64 word in a PEM block is taken for its body.
const PEM_WORD_MIN: usize = 16;
const ARMOR_HEADERS: [&str; 4] = ["Version: ", "Comment: ", "Charset: ", "Hash: "];

pub fn shannon_entropy(s: &[u8]) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0usize; 256];
    for &b in s {
        counts[usize::from(b)] += 1;
    }
    let n = s.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

fn has_ascending_run(s: &[u8]) -> bool {
    let mut run = 1;
    for w in s.windows(2) {
        run = if w[1] == w[0].wrapping_add(1) { run + 1 } else { 1 };
        if run >= MAX_ASCENDING_RUN {
            return true;
        }
    }
    false
}

/// A line of a public PEM block (certificate, public key): a private one is
/// already masked whole by the `private_key` detector before this runs. Only
/// lines of the block may stand between its first line and the run, all bare or
/// all behind the same mark as the first line (`ca.pem:3:`, ` 12 | `).
fn in_pem_block(hay: &str, start: usize, end: usize) -> bool {
    if end - start > PEM_LINE_MAX {
        return false;
    }
    let window = &hay[floor_boundary(hay, start.saturating_sub(PEM_LOOKBACK))..start];
    let Some(at) = window.rfind(PEM_OPEN) else { return false };
    let Some((_, body)) = window[at + PEM_OPEN.len()..].split_once("-----") else { return false };
    let plain = |line: &str| {
        !line.contains([' ', '=', ':'])
            || ARMOR_HEADERS.iter().any(|h| line.starts_with(h))
            || line_mark(line).is_empty()
    };
    let mut lines = body.split('\n').flat_map(|line| line.split("\\n")).map(str::trim);
    if lines.clone().all(plain) {
        return true;
    }
    let mark = line_mark(window[..at].rsplit('\n').next().unwrap_or_default());
    !mark.is_empty() && lines.next().is_some_and(plain) && lines.all(|line| line_mark(line) == mark)
}

/// What a line of a PEM block holds besides its body, without the digits that
/// count the lines.
fn line_mark(line: &str) -> String {
    let in_body = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/');
    line.split_whitespace()
        .flat_map(|word| {
            let rest = word.trim_end_matches(in_body);
            let long = word.len() - rest.len() >= PEM_WORD_MIN;
            if long { rest.chars() } else { word.chars() }
        })
        .filter(|c| !c.is_ascii_digit())
        .collect()
}

const WORDY_PERCENT: usize = 40;

/// Hosts whose links name a document by 44 random characters; the run begins with the `com`
/// of the host.
const LINK_HOSTS: [&str; 2] = ["://docs.google.", "://drive.google."];

/// Whether the run is all of `com/archives/CHANNEL/pDIGITS` in a link to a chat message,
/// `https://TEAM.slack.com/...`: two ids that open nothing without a login.
fn is_chat_link(before: &str, run: &str) -> bool {
    let is_id = |id: &str, len: std::ops::RangeInclusive<usize>, of: fn(&u8) -> bool| {
        len.contains(&id.len()) && id.as_bytes().iter().all(of)
    };
    let Some((channel, message)) =
        run.strip_prefix("com/archives/").and_then(|r| r.split_once("/p"))
    else {
        return false;
    };
    let Some((_, team)) = before.strip_suffix(".slack.").and_then(|b| b.rsplit_once("https://"))
    else {
        return false;
    };
    channel.starts_with(['C', 'D', 'G'])
        && is_id(channel, 9..=12, |b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && is_id(message, 16..=16, u8::is_ascii_digit)
        && is_id(team, 1..=40, |b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// `sha`, `sha256`, `shasum`, `shake256`, but not the start of `shared`.
fn names_a_digest(label: &str) -> bool {
    DIGEST_LABELS.iter().any(|l| label.contains(l))
        || label.match_indices("sha").any(|(at, name)| {
            let rest = &label[at + name.len()..];
            ["sum", "ke128", "ke256"].iter().any(|end| rest.starts_with(end))
                || !rest.starts_with(|c: char| c.is_ascii_alphabetic())
        })
}

/// Whether words make up most of `run`, as in a file name: their letters stand in rows of small
/// ones. Of random runs of 40 characters about 3 in 1,000 look like that, of longer ones less.
fn is_wordy(run: &str) -> bool {
    let rows = run.split(|c: char| !c.is_ascii_lowercase()).map(str::len).filter(|len| *len >= 4);
    rows.sum::<usize>() * 100 >= run.len() * WORDY_PERCENT
}

/// Whether a part of the path `run` is a digest, as in a link to one version of a file.
fn has_digest_part(run: &str) -> bool {
    run.contains('/')
        && run.split('/').any(|part| {
            DIGEST_HEX_LENS.contains(&part.len()) && part.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

/// Whether a piece of `run` between two of `separators` is a secret: the regex
/// takes a path or a flag in front of a secret into the run.
fn holds_secret(hay: &str, start: usize, run: &str, separators: &[char]) -> bool {
    let mut next = start;
    run.split(separators).any(|part| {
        let from = next;
        next += part.len() + 1;
        base64_secret(hay, from, from + part.len())
    })
}

/// A long, mixed-case, random-looking base64 or base64url run.
pub fn base64_secret(hay: &str, start: usize, end: usize) -> bool {
    let run = hay[start..end].trim_end_matches('=');
    let b = run.as_bytes();
    if b.len() < MIN_BASE64_LEN
        || SRI_PREFIXES.iter().any(|p| run.starts_with(p))
        || (run.starts_with("com/") && LINK_HOSTS.iter().any(|host| hay[..start].ends_with(host)))
        || is_chat_link(&hay[..start], run)
        || in_public_oauth_param(hay, start, end)
    {
        return false;
    }
    let count = |f: fn(&u8) -> bool| b.iter().filter(|c| f(c)).count();
    let standard = count(|c| matches!(*c, b'+' | b'/')) > 0;
    let url_safe = count(|c| matches!(*c, b'-' | b'_')) > 0;
    if standard && url_safe {
        // A digest's name may be glued itself, as in a diff: `+sha512-`.
        let digest = SRI_PREFIXES.iter().filter_map(|p| run.find(p)).min();
        let run = &run[..digest.unwrap_or(run.len())];
        return holds_secret(hay, start, run, &['-', '_'])
            || holds_secret(hay, start, run, &['+', '/']);
    }
    // A path: only a part of it can be a secret.
    if is_wordy(run) || has_digest_part(run) {
        return run.contains('/') && holds_secret(hay, start, run, &['/']);
    }
    if count(|c| matches!(*c, b'/' | b'-' | b'_')) * MAX_SEPARATOR_RATIO > b.len() {
        return false;
    }
    if b.iter().all(|c| c.is_ascii_hexdigit() || *c == b'-') {
        return false;
    }
    count(u8::is_ascii_digit) >= MIN_BASE64_DIGITS
        && count(u8::is_ascii_uppercase) >= MIN_BASE64_CASE
        && count(u8::is_ascii_lowercase) >= MIN_BASE64_CASE
        && !has_ascending_run(b)
        && shannon_entropy(b) >= MIN_BASE64_ENTROPY
        && !in_pem_block(hay, start, end)
}

/// A long random hex run that is not digest-sized and not labelled as a digest.
pub fn hex_secret(hay: &str, start: usize, end: usize) -> bool {
    let b = &hay.as_bytes()[start..end];
    if b.len() < MIN_HEX_LEN
        || DIGEST_HEX_LENS.contains(&b.len())
        || in_public_oauth_param(hay, start, end)
    {
        return false;
    }
    let label = hay[floor_boundary(hay, start.saturating_sub(DIGEST_LABEL_WINDOW))..start]
        .to_ascii_lowercase();
    !names_a_digest(&label) && !has_ascending_run(b) && shannon_entropy(b) >= MIN_HEX_ENTROPY
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entropy_of_a_constant_is_zero_and_of_uniform_bytes_is_log2_n() {
        assert!(shannon_entropy(b"aaaaaaaa").abs() < f64::EPSILON);
        assert!((shannon_entropy(b"0123456789abcdef") - 4.0).abs() < 1e-9);
    }

    #[test]
    fn ascending_runs_are_detected_only_past_the_threshold() {
        assert!(has_ascending_run(b"xxABCDEFxx"));
        assert!(!has_ascending_run(b"xxABCDExx"));
    }
}
