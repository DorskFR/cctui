use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use cctui_crypto::redact::{is_url_char, sign_in_urls};
use cctui_proto::adapter::AdapterEvent;
use tokio::sync::mpsc;

const TAIL_MAX: usize = 8 * 1024;
const SEEN_MAX: usize = 8;
/// A shorter line is prose, not a URL the TUI wrapped at its width.
const MIN_WRAPPED_LINE: usize = 20;
/// A sign-in page gives up on its code after about this long.
const REPLAY_FOR: Duration = Duration::from_mins(15);

/// Finds sign-in URLs in one terminal stream, across chunks. Two streams of
/// the same terminal each need their own: interleaved they break URLs.
#[derive(Default)]
pub struct Scanner {
    tail: String,
}

impl Scanner {
    pub fn scan(&mut self, chunk: &str) -> Vec<String> {
        self.tail.push_str(&terminal_text(chunk));
        let text = unwrap_lines(&self.tail);
        let cut = self.tail.ceil_char_boundary(self.tail.len().saturating_sub(TAIL_MAX));
        self.tail.drain(..cut);
        complete_sign_in_urls(&text).into_iter().map(str::to_owned).collect()
    }
}

#[derive(Default)]
struct Watch {
    scanner: Scanner,
    seen: VecDeque<String>,
    seen_at: Option<Instant>,
}

fn watches() -> MutexGuard<'static, HashMap<String, Watch>> {
    static W: OnceLock<Mutex<HashMap<String, Watch>>> = OnceLock::new();
    W.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner)
}

fn supported() -> bool {
    crate::servercaps::server_supports(cctui_proto::capability::SIGN_IN_LINKS)
}

/// The event for a URL found in a terminal nobody watches; `None` for one
/// already raised.
#[must_use]
pub fn claim(local_id: &str, url: &str) -> Option<AdapterEvent> {
    if !supported() || watches().get(local_id).is_some_and(|w| w.seen.iter().any(|s| s == url)) {
        return None;
    }
    remember(local_id, url.to_owned());
    Some(AdapterEvent::SignInLink { local_id: local_id.to_owned(), url: url.to_owned() })
}

/// Raise the latest URL again for a viewer who was not there when it was
/// printed.
pub fn replay(adapter_id: &str, local_id: &str, tx: &mpsc::Sender<(String, AdapterEvent)>) {
    let Some(url) = recent(local_id, Instant::now()) else { return };
    let link = AdapterEvent::SignInLink { local_id: local_id.to_owned(), url };
    let _ = tx.try_send((adapter_id.to_owned(), link));
}

fn recent(local_id: &str, now: Instant) -> Option<String> {
    watches()
        .get(local_id)
        .filter(|w| w.seen_at.is_some_and(|at| now.duration_since(at) < REPLAY_FOR))
        .and_then(|w| w.seen.back().cloned())
}

/// Reads the raw chunk; the queued event still goes through the scrub.
pub fn observe(adapter_id: &str, event: &AdapterEvent, tx: &mpsc::Sender<(String, AdapterEvent)>) {
    match event {
        AdapterEvent::PtyChunk { local_id, data } => {
            if !supported() {
                return;
            }
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else { return };
            for url in fresh_urls(local_id, &String::from_utf8_lossy(&bytes)) {
                let link =
                    AdapterEvent::SignInLink { local_id: local_id.clone(), url: url.clone() };
                if tx.try_send((adapter_id.to_owned(), link)).is_ok() {
                    remember(local_id, url);
                }
            }
        }
        AdapterEvent::SessionEnded { local_id, .. } => {
            watches().remove(local_id);
        }
        _ => {}
    }
}

fn fresh_urls(local_id: &str, chunk: &str) -> Vec<String> {
    let mut watches = watches();
    let watch = watches.entry(local_id.to_owned()).or_default();
    let mut urls = watch.scanner.scan(chunk);
    urls.retain(|u| !watch.seen.contains(u));
    drop(watches);
    urls
}

fn remember(local_id: &str, url: String) {
    let mut watches = watches();
    let watch = watches.entry(local_id.to_owned()).or_default();
    watch.seen_at = Some(Instant::now());
    let seen = &mut watch.seen;
    if !seen.contains(&url) {
        seen.push_back(url);
    }
    while seen.len() > SEEN_MAX {
        seen.pop_front();
    }
    drop(watches);
}

/// URLs with text after them: one still streaming in would be cut short.
fn complete_sign_in_urls(text: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for url in sign_in_urls(text) {
        let end = url.as_ptr() as usize - text.as_ptr() as usize + url.len();
        // Punctuation that ends the match so far can still belong to the URL.
        let after =
            text[end..].trim_start_matches(|c: char| u8::try_from(c).is_ok_and(is_url_char));
        if !after.trim_start().is_empty() && !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

fn terminal_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut last = None;
                    for f in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&f) {
                            last = Some(f);
                            break;
                        }
                    }
                    match last {
                        Some('A' | 'B' | 'E' | 'F' | 'H' | 'f' | 'd') => out.push('\n'),
                        Some('C' | 'G') => out.push(' '),
                        _ => {}
                    }
                }
                Some(']') => {
                    let mut body = String::new();
                    while let Some(f) = chars.next() {
                        if f == '\u{7}' || (f == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                        body.push(f);
                    }
                    if let Some(target) = osc8_target(&body) {
                        out.push('\n');
                        out.push_str(target);
                        out.push('\n');
                    }
                }
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                _ => {}
            },
            '\r' => out.push('\n'),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn osc8_target(body: &str) -> Option<&str> {
    let rest = body.strip_prefix("8;")?;
    let (_, target) = rest.split_once(';')?;
    (!target.is_empty()).then_some(target)
}

fn is_url_run(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(is_url_char)
}

/// The TUI hard-wraps a long URL at its width.
fn unwrap_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_url = false;
    for line in text.split('\n') {
        let trimmed = line.trim_matches(|c: char| c.is_whitespace() || c == '│');
        if in_url && is_url_run(trimmed) {
            out.push_str(trimmed);
            in_url = trimmed.len() >= MIN_WRAPPED_LINE;
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        let last = trimmed.rsplit(char::is_whitespace).next().unwrap_or("");
        in_url = last.contains("https://") && is_url_run(last) && trimmed.len() >= MIN_WRAPPED_LINE;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&code_challenge=Xk3vQ9pLm2RtYw8ZbNc4HdFg7JsKe1UaVo6IqTxyPz0&code_challenge_method=S256&state=Qm8vT2xRk9LpWn3ZcYb7HdFs4JgKe1UaVo6IqTxyPzA";

    fn detect(chunks: &[&str]) -> Vec<String> {
        let id = format!("test-{}", uuid::Uuid::new_v4());
        let mut all = Vec::new();
        for chunk in chunks {
            for url in fresh_urls(&id, chunk) {
                remember(&id, url.clone());
                all.push(url);
            }
        }
        watches().remove(&id);
        all
    }

    #[test]
    fn a_printed_sign_in_url_is_found_once() {
        let screen = format!(
            "Browser didn't open? Use the URL below to sign in:\r\n\r\n{URL}\r\n\r\nPaste code here if prompted > "
        );
        assert_eq!(detect(&[&screen, &screen]), vec![URL.to_owned()]);
    }

    #[test]
    fn a_url_split_across_chunks_waits_for_its_end() {
        let (head, tail) = URL.split_at(90);
        let got = detect(&["sign in: ", head, &format!("{tail}\r\nPaste code here")]);
        assert_eq!(got, vec![URL.to_owned()]);
    }

    #[test]
    fn a_url_with_nothing_after_it_yet_is_not_raised() {
        assert!(detect(&[&format!("sign in:\r\n{URL}\r\n")]).is_empty());
    }

    #[test]
    fn colour_codes_and_cursor_moves_do_not_break_the_url() {
        let (a, rest) = URL.split_at(80);
        let (b, c) = rest.split_at(80);
        let screen = format!(
            "\u{1b}[2K\u{1b}[1A\u{1b}[38;5;246m{a}\u{1b}[39m\u{1b}[3;1H{b}\u{1b}[4;1H{c}\u{1b}[0m\r\n\u{1b}[6;1HPaste code here if prompted >"
        );
        assert_eq!(detect(&[&screen]), vec![URL.to_owned()]);
    }

    #[test]
    fn an_osc8_hyperlink_target_is_used() {
        let screen = format!("\u{1b}]8;;{URL}\u{7}Sign in\u{1b}]8;;\u{7} then paste the code");
        assert_eq!(detect(&[&screen]), vec![URL.to_owned()]);
    }

    #[test]
    fn other_urls_are_ignored() {
        let screen =
            "see https://example.com/oauth/authorize?state=abc and https://github.com/x\r\n";
        assert!(detect(&[screen]).is_empty());
    }

    #[test]
    fn a_wrapped_url_is_not_glued_to_following_prose() {
        let screen = format!("{URL}\r\nPaste code here if prompted >");
        assert_eq!(detect(&[&screen]), vec![URL.to_owned()]);
    }

    #[test]
    fn a_link_raised_unwatched_is_shown_to_who_opens_the_terminal_later() {
        let id = format!("test-{}", uuid::Uuid::new_v4());
        let screen = format!("{URL}\r\nPaste code here if prompted >");
        assert_eq!(Scanner::default().scan(&screen), vec![URL.to_owned()]);
        remember(&id, URL.to_owned());
        assert!(fresh_urls(&id, &screen).is_empty(), "one URL, one card");
        assert_eq!(recent(&id, Instant::now()).as_deref(), Some(URL));
        assert_eq!(recent(&id, Instant::now() + REPLAY_FOR), None, "its code has expired");
        watches().remove(&id);
        assert_eq!(recent(&id, Instant::now()), None);
    }

    #[test]
    fn a_session_end_forgets_the_session() {
        let id = format!("test-{}", uuid::Uuid::new_v4());
        let _ = fresh_urls(&id, "partial https://claude.com");
        let (tx, _rx) = mpsc::channel(1);
        observe(
            "a",
            &AdapterEvent::SessionEnded {
                local_id: id.clone(),
                reason: cctui_proto::adapter::EndReason::Completed,
            },
            &tx,
        );
        assert!(!watches().contains_key(&id));
    }
}
