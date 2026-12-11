//! Claude Code's folder-trust dialog, spotted in a worker's raw PTY stream.
//! Whitespace is dropped along with escape sequences: a differential repaint
//! moves the cursor instead of printing spaces.

use cctui_proto::adapter::{AdapterEvent, PermissionChoice, WORKSPACE_TRUST_TOOL};
use serde_json::json;

const WINDOW: usize = 8192;
const CLEAR_AFTER: usize = 256;

const QUESTIONS: &[&[u8]] =
    &[b"isthisaprojectyoucreatedoroneyoutrust", b"doyoutrustthefilesinthisfolder"];
const CONFIRMS: &[&[u8]] = &[b"1.yes,itrustthisfolder", b"1.yes,proceed"];
const EXIT: &[u8] = b"2.no,exit";

/// The keys that accept the dialog: its first option is preselected.
pub(super) const CONFIRM_KEYS: &[u8] = b"\r";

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
}

impl TrustPromptDetector {
    /// Feeds one PTY chunk and returns the dialog's visibility when it
    /// changed: `Some(true)` once it is drawn, `Some(false)` once output has
    /// moved past it. A fresh detector stays silent until it knows either way.
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Option<bool> {
        let added = self.normalize(bytes);
        let now = if dialog_in(&self.window) {
            self.window.clear();
            self.since_match = 0;
            true
        } else {
            self.since_match = self.since_match.saturating_add(added);
            if self.window.len() > WINDOW {
                self.window.drain(..self.window.len() - WINDOW);
            }
            let settle = if self.visible == Some(true) { CLEAR_AFTER } else { WINDOW };
            if self.since_match < settle {
                return None;
            }
            false
        };
        (self.visible.replace(now) != Some(now)).then_some(now)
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

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn dialog_in(window: &[u8]) -> bool {
    QUESTIONS.iter().any(|q| contains(window, q))
        && CONFIRMS.iter().any(|c| contains(window, c))
        && contains(window, EXIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repaint of the dialog as Claude Code 2.1.341 draws it on attach:
    /// cursor moves for spacing, SGR colours, an OSC title, box borders.
    fn captured_dialog_frame() -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(b"\x1b[?25l\x1b]0;claude\x07\x1b[2J\x1b[H");
        f.extend_from_slice("\x1b[38;2;215;119;87m╭".as_bytes());
        f.extend_from_slice("─".repeat(118).as_bytes());
        f.extend_from_slice("╮\x1b[39m\r\n".as_bytes());
        f.extend_from_slice(
            "│\x1b[1C\x1b[1mQuick safety check:\x1b[22m Is this a project you created or one\x1b[1Cyou trust?\r\n"
                .as_bytes(),
        );
        f.extend_from_slice(b"\x1b[2C\x1b[2m/home/alice/widgets\x1b[22m\r\n\r\n");
        f.extend_from_slice(
            b"\x1b[2CClaude Code'll be able to read, edit, and execute files here.\r\n\r\n",
        );
        f.extend_from_slice(
            "\x1b[2C\x1b[36m❯ 1.\x1b[1CYes, I trust\x1b[1Cthis folder\x1b[39m\r\n".as_bytes(),
        );
        f.extend_from_slice(b"\x1b[4C2. No, exit\r\n\r\n");
        f.extend_from_slice(b"\x1b[2C\x1b[2mEnter to confirm \xc2\xb7 Esc to cancel\x1b[22m\r\n");
        f.extend_from_slice("╰".as_bytes());
        f.extend_from_slice("─".repeat(118).as_bytes());
        f.extend_from_slice("╯\x1b[?25h".as_bytes());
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
        f.extend_from_slice("╭".as_bytes());
        f.extend_from_slice("─".repeat(118).as_bytes());
        f.extend_from_slice("╮\r\n│ > \x1b[7m \x1b[27m".as_bytes());
        f.extend_from_slice(" ".repeat(114).as_bytes());
        f.extend_from_slice("│\r\n╰".as_bytes());
        f.extend_from_slice("─".repeat(118).as_bytes());
        f.extend_from_slice("╯\r\n  ? for shortcuts\r\n".as_bytes());
        f
    }

    #[test]
    fn trust_prompt_matches_captured_dialog_frame() {
        let mut d = TrustPromptDetector::default();
        assert_eq!(d.feed(&captured_dialog_frame()), Some(true));
        assert_eq!(d.feed(&captured_dialog_frame()), None, "a repaint is not a new prompt");
        assert_eq!(d.feed(&ordinary_frame()), Some(false), "the main screen clears it");
    }

    #[test]
    fn trust_prompt_ignores_ordinary_frame() {
        let mut d = TrustPromptDetector::default();
        let mut seen = Vec::new();
        for _ in 0..16 {
            seen.push(d.feed(&ordinary_frame()));
        }
        assert!(!seen.contains(&Some(true)), "{seen:?}");
        assert_eq!(seen.iter().flatten().copied().collect::<Vec<_>>(), vec![false]);
    }

    #[test]
    fn trust_prompt_matches_across_split_chunks() {
        let frame = captured_dialog_frame();
        let needle = b"I trust";
        let mid = frame.windows(needle.len()).position(|w| w == needle).unwrap() + 3;
        let mut d = TrustPromptDetector::default();
        assert_eq!(d.feed(&frame[..mid]), None);
        assert_eq!(d.feed(&frame[mid..]), Some(true));

        let esc = frame.windows(2).position(|w| w == b"\x1b[").unwrap() + 1;
        let mut d = TrustPromptDetector::default();
        assert_eq!(d.feed(&frame[..esc]), None, "a split escape sequence is held over");
        assert_eq!(d.feed(&frame[esc..]), Some(true));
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
    fn trust_prompt_survives_small_output_after_it() {
        let mut d = TrustPromptDetector::default();
        assert_eq!(d.feed(&captured_dialog_frame()), Some(true));
        assert_eq!(d.feed(b"\x1b[?25l\x1b[3;3H\x1b[?25h"), None);
    }
}
