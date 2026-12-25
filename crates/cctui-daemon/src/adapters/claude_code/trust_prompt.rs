//! Claude Code's folder-trust dialog, spotted in a worker's raw PTY stream.
//! Whitespace is dropped along with escape sequences: a differential repaint
//! moves the cursor instead of printing spaces.

use cctui_proto::adapter::{AdapterEvent, PermissionChoice, WORKSPACE_TRUST_TOOL};
use serde_json::json;

const WINDOW: usize = 8192;
const CLEAR_AFTER: usize = 256;

const QUESTIONS: &[&[u8]] = &[
    b"trustthisfolder?",
    b"isthisaprojectyoucreatedoroneyoutrust",
    b"doyoutrustthefilesinthisfolder",
];
const ACCEPTS: &[&[u8]] = &[b"yes,itrustthisfolder", b"yes,proceed"];
const EXIT: &[u8] = b"no,exit";
const CURSOR: &[u8] = "\u{276f}".as_bytes();
/// The key hint Claude Code draws under the dialog's options, the only text
/// allowed after them on a confirming repaint.
const FOOTER: &[u8] = b"enterto";
const FOOTER_MAX: usize = 64;

/// Keystroke chunks that accept the dialog, sent one at a time.
pub(super) type Keys = &'static [&'static [u8]];
const ENTER: &[u8] = b"\r";
const ACCEPT_SELECTED: Keys = &[ENTER];
const ACCEPT_BELOW: Keys = &[b"\x1b[B", ENTER];
const ACCEPT_ABOVE: Keys = &[b"\x1b[A", ENTER];
/// Claude Code 2.1.345 lists "No, exit" first and preselects it.
pub(super) const DEFAULT_ACCEPT: Keys = ACCEPT_BELOW;

/// `PendingPerm::needs` prefix of a pending trust prompt, followed by the cwd.
pub(super) const NEEDS_PREFIX: &str = "trust ";

pub(super) const DECLINED: &str = "Folder trust declined";

pub(super) fn permission_request(local_id: &str, request_id: String, cwd: &str) -> AdapterEvent {
    let choice = |id: &str, name: &str, kind: &str| PermissionChoice {
        option_id: id.to_owned(),
        name: name.to_owned(),
        kind: kind.to_owned(),
    };
    AdapterEvent::PermissionRequest {
        local_id: local_id.to_owned(),
        request_id,
        tool: WORKSPACE_TRUST_TOOL.to_owned(),
        input: json!({ "cwd": cwd }),
        options: vec![
            choice("trust", "Trust", "allow_once"),
            choice("cancel", "Cancel", "reject_once"),
        ],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Parse {
    #[default]
    Ground,
    Esc,
    Intermediate,
    Csi,
    String,
    StringEsc,
}

#[derive(Debug, Default)]
pub(super) struct TrustPromptDetector {
    esc: Parse,
    window: Vec<u8>,
    since_match: usize,
    visible: Option<bool>,
    accept: Keys,
    done: bool,
}

impl TrustPromptDetector {
    /// Feeds one PTY chunk and returns the dialog's visibility when it
    /// changed: `Some(true)` once it is drawn, `Some(false)` once output has
    /// moved past it. A fresh detector stays silent until it knows either way.
    /// The dialog only ever opens a session, so after `Some(false)` the
    /// detector is spent and ignores everything else.
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Option<bool> {
        if self.done {
            return None;
        }
        let added = self.normalize(bytes);
        let mut settle = if self.visible == Some(true) { CLEAR_AFTER } else { WINDOW };
        let mut now = false;
        if let Some((accept, _, end)) = locate(&self.window) {
            self.accept = accept;
            self.window.drain(..end);
            self.since_match = self.window.len();
            settle = CLEAR_AFTER;
            now = true;
        } else if self.visible == Some(true) && options_in(&self.window) {
            self.window.clear();
            self.since_match = 0;
        } else {
            self.since_match = self.since_match.saturating_add(added);
        }
        let mut redraw = 0;
        if settle == CLEAR_AFTER {
            redraw = first_rule(&self.window);
            if QUESTIONS.iter().any(|q| last(&self.window, q).is_some()) {
                settle = WINDOW;
            }
        }
        if self.since_match.saturating_sub(redraw) >= settle {
            self.done = true;
            self.window = Vec::new();
            now = false;
        } else if !now {
            if self.window.len() > WINDOW {
                self.window.drain(..self.window.len() - WINDOW);
            }
            return None;
        }
        (self.visible.replace(now) != Some(now)).then_some(now)
    }

    /// The keys that accept the dialog last seen.
    pub(super) const fn accept_keys(&self) -> Keys {
        if self.accept.is_empty() { DEFAULT_ACCEPT } else { self.accept }
    }

    fn normalize(&mut self, bytes: &[u8]) -> usize {
        let before = self.window.len();
        for &b in bytes {
            self.esc = match (self.esc, b) {
                (_, 0x1b) if self.esc != Parse::String => Parse::Esc,
                (Parse::Ground, _) => {
                    if b > 0x20 && b != 0x7f {
                        self.window.push(b.to_ascii_lowercase());
                    }
                    Parse::Ground
                }
                (Parse::Esc, b'[') => Parse::Csi,
                (Parse::Esc, b']' | b'P' | b'X' | b'^' | b'_') => Parse::String,
                (Parse::Esc | Parse::Intermediate, 0x20..=0x2f) => Parse::Intermediate,
                (Parse::Csi, 0x40..=0x7e)
                | (Parse::String, 0x07)
                | (Parse::StringEsc, b'\\')
                | (Parse::Esc | Parse::Intermediate, _) => Parse::Ground,
                (Parse::String, 0x1b) => Parse::StringEsc,
                (Parse::StringEsc, _) => Parse::String,
                (state, _) => state,
            };
        }
        self.window.len() - before
    }
}

/// Bytes of the first horizontal line in `window`. A redraw of the dialog begins
/// with one as wide as the terminal, which is no output past the dialog.
fn first_rule(window: &[u8]) -> usize {
    let dash = "\u{2500}".as_bytes();
    let Some(from) = window.windows(dash.len()).position(|w| w == dash) else { return 0 };
    window[from..].chunks_exact(dash.len()).take_while(|c| *c == dash).count() * dash.len()
}

fn last(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

/// The keys that accept the dialog when a fresh full-screen repaint shows it
/// as the last thing drawn: the question above both options and nothing
/// after them but the key hint. Dialog text quoted inside a tool-permission
/// prompt or a transcript is always followed by more of the screen.
pub(super) fn accept_keys_on_screen(frame: &[u8]) -> Option<Keys> {
    let mut d = TrustPromptDetector::default();
    d.normalize(frame);
    let (keys, question_first, end) = locate(&d.window)?;
    let tail = &d.window[end..];
    let footer_only = tail.is_empty() || (tail.starts_with(FOOTER) && tail.len() <= FOOTER_MAX);
    (question_first && footer_only).then_some(keys)
}

/// Whether `window` holds both options and the cursor: what an arrow key makes
/// the dialog repaint, without the question.
fn options_in(window: &[u8]) -> bool {
    ACCEPTS.iter().any(|a| last(window, a).is_some())
        && last(window, EXIT).is_some()
        && last(window, CURSOR).is_some()
}

/// The accept keys, whether the question sits above both options, and where
/// the dialog ends: what follows may belong to the next one.
fn locate(window: &[u8]) -> Option<(Keys, bool, usize)> {
    let question = QUESTIONS.iter().find_map(|q| last(window, q))?;
    let (yes, yes_len) = ACCEPTS.iter().find_map(|a| last(window, a).map(|at| (at, a.len())))?;
    let no = last(window, EXIT)?;
    let marks = |option: usize| {
        last(&window[..option], CURSOR).is_some_and(|c| {
            window[c + CURSOR.len()..option].iter().all(|b| b.is_ascii_digit() || *b == b'.')
        })
    };
    let yes_below = yes > no;
    let keys = match (marks(yes), marks(no), yes_below) {
        (true, _, _) | (false, false, false) => ACCEPT_SELECTED,
        (false, _, true) => ACCEPT_BELOW,
        (false, true, false) => ACCEPT_ABOVE,
    };
    let end = (yes + yes_len).max(no + EXIT.len());
    // Between the options the question may begin a redraw whose rest is still to come.
    let end = if (yes < question) == (no < question) { end } else { question };
    Some((keys, question < yes.min(no), end))
}

/// Claude Code's Bash permission prompt for a command that quotes the
/// dialog's text.
#[cfg(test)]
pub(super) fn spoofed_permission_frame() -> Vec<u8> {
    let mut f = Vec::new();
    f.extend_from_slice(b"\x1b[2J\x1b[H Bash command\r\n\r\n");
    f.extend_from_slice(
        "   echo 'Is this a project you created or one you trust? \u{276f} Yes, proceed  No, exit'\r\n"
            .as_bytes(),
    );
    f.extend_from_slice(b"   Print text\r\n\r\n Do you want to proceed?\r\n");
    f.extend_from_slice("\x1b[36m \u{276f} 1. Yes\x1b[39m\r\n".as_bytes());
    f.extend_from_slice(b"   2. Yes, and don't ask again for echo commands\r\n");
    f.extend_from_slice(b"   3. No, and tell Claude what to do differently (esc)\r\n");
    f
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code 2.1.345's first paint of the dialog in a 120x40 PTY, the
    /// folder path replaced with `/home/user/project`.
    const RECORDED: &[u8] = include_bytes!("fixtures/trust_dialog_2.1.345.bin");
    /// Its repaint after one Down arrow: the cursor moves onto "Yes".
    const RECORDED_DOWN: &[u8] = include_bytes!("fixtures/trust_dialog_2.1.345_down.bin");

    /// The first paint in 2.1.358, which words the question anew.
    const RECORDED_358: &[u8] = include_bytes!("fixtures/trust_dialog_2.1.358.bin");

    /// A layout with numbered options and "Yes" preselected.
    fn numbered_dialog_frame() -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(b"\x1b[2J\x1b[H");
        f.extend_from_slice(
            b"\x1b[1mQuick safety check:\x1b[22m Is this a project you created or one\x1b[1Cyou trust?\r\n",
        );
        f.extend_from_slice(
            "\x1b[36m\u{276f} 1.\x1b[1CYes, I trust\x1b[1Cthis folder\x1b[39m\r\n".as_bytes(),
        );
        f.extend_from_slice(b"\x1b[4C2. No, exit\r\n");
        f
    }

    fn ordinary_frame() -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(b"\x1b[2J\x1b[H\x1b[1m* Welcome to Claude Code!\x1b[22m\r\n\r\n");
        f.extend_from_slice(b"  /help for help, /status for your current setup\r\n\r\n");
        f.extend_from_slice(b"  cwd: /home/alice/widgets\r\n\r\n");
        f.extend_from_slice(
            b"> Do you trust the plan? Yes, I think the folder layout is fine.\r\n",
        );
        f.extend_from_slice("\u{256d}".as_bytes());
        f.extend_from_slice("\u{2500}".repeat(118).as_bytes());
        f.extend_from_slice("\u{256e}\r\n\u{2502} > \x1b[7m \x1b[27m".as_bytes());
        f.extend_from_slice(" ".repeat(114).as_bytes());
        f.extend_from_slice("\u{2502}\r\n\u{2570}".as_bytes());
        f.extend_from_slice("\u{2500}".repeat(118).as_bytes());
        f.extend_from_slice("\u{256f}\r\n  ? for shortcuts\r\n".as_bytes());
        f
    }

    #[test]
    fn trust_prompt_matches_recorded_dialog() {
        let mut d = TrustPromptDetector::default();
        assert_eq!(d.feed(RECORDED), Some(true));
        assert_eq!(d.accept_keys(), [b"\x1b[B".as_slice(), b"\r"], "No is preselected");
        assert_eq!(d.feed(RECORDED_DOWN), None, "moving the cursor keeps the dialog up");
        assert_eq!(d.feed(RECORDED), None, "a repaint is not a new prompt");
        assert_eq!(d.feed(&ordinary_frame()), Some(false), "the main screen clears it");
    }

    #[test]
    fn trust_prompt_matches_recorded_dialog_split_anywhere() {
        let long = String::from_utf8(RECORDED_358.to_vec())
            .unwrap()
            .replace("/home/alice/cctui-test", &"/a-long-folder-name".repeat(30));
        for recorded in [RECORDED, RECORDED_358, long.as_bytes()] {
            for mid in 1..recorded.len() {
                let mut d = TrustPromptDetector::default();
                let seen = [d.feed(&recorded[..mid]), d.feed(&recorded[mid..])];
                assert_eq!(seen.iter().flatten().collect::<Vec<_>>(), [&true], "split at {mid}");
                assert_eq!(d.accept_keys(), DEFAULT_ACCEPT, "split at {mid}");
            }
        }
    }

    #[test]
    fn trust_permission_request_carries_cwd_and_choices() {
        let AdapterEvent::PermissionRequest { tool, input, options, .. } =
            permission_request("s1", "s1#perm1".to_owned(), "/home/alice/widgets")
        else {
            panic!("expected a PermissionRequest");
        };
        assert_eq!(tool, WORKSPACE_TRUST_TOOL);
        assert_eq!(input, json!({ "cwd": "/home/alice/widgets" }));
        let kinds: Vec<_> =
            options.iter().map(|o| (o.option_id.as_str(), o.kind.as_str())).collect();
        assert_eq!(kinds, [("trust", "allow_once"), ("cancel", "reject_once")]);
    }

    #[test]
    fn real_startup_trust_dialog_is_still_detected() {
        for recorded in [RECORDED, RECORDED_358] {
            let mut d = TrustPromptDetector::default();
            assert_eq!(d.feed(recorded), Some(true));
            assert_eq!(d.accept_keys(), ACCEPT_BELOW);
            assert_eq!(accept_keys_on_screen(recorded), Some(ACCEPT_BELOW));
        }
        assert_eq!(accept_keys_on_screen(&numbered_dialog_frame()), Some(ACCEPT_SELECTED));
    }

    #[test]
    fn screen_check_refuses_dialog_text_quoted_in_a_permission_prompt() {
        let frame = spoofed_permission_frame();
        let mut d = TrustPromptDetector::default();
        assert_eq!(d.feed(&frame), Some(true), "the stream alone matches it");
        assert_eq!(accept_keys_on_screen(&frame), None);
    }

    #[test]
    fn screen_check_refuses_a_dialog_something_was_drawn_after() {
        let mut frame = RECORDED.to_vec();
        frame.extend_from_slice(&ordinary_frame());
        assert_eq!(accept_keys_on_screen(&frame), None);
        assert_eq!(accept_keys_on_screen(&ordinary_frame()), None);
        assert_eq!(accept_keys_on_screen(b""), None);
    }
}
