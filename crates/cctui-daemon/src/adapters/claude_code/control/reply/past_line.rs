//! Newer versions of Claude Code take a message past the input line: what somebody has begun to
//! write there stays. Clearing the line would erase it, and an Enter would send it.

use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use serde_json::Value;

use super::super::super::fork_slice::user_text;
use super::{ReplyJob, transcript};
use crate::adapters::version_gate::compare_versions;

/// The first version seen to do so, with a draft standing there.
const SINCE: &str = "2.1.358";

/// A message was seen glued to what stood there: this claude types into the line again.
static GLUES: AtomicBool = AtomicBool::new(false);

pub(super) fn holds_for(version: Option<&str>) -> bool {
    !GLUES.load(Relaxed) && is_since(version)
}

fn is_since(version: Option<&str>) -> bool {
    version.and_then(|v| compare_versions(v, SINCE)).is_some_and(Ordering::is_ge)
}

/// Looks for a message in the transcript, to compare it with what was sent.
pub(super) struct Watch {
    path: PathBuf,
    from: u64,
    text: String,
    short: String,
    glues: &'static AtomicBool,
}

impl Watch {
    /// Before the message goes out. `None` without a transcript.
    pub(super) fn begin(job: &ReplyJob) -> Option<Self> {
        let path = job.pinned_transcript.clone().or_else(|| {
            transcript::newest_transcript_for_session(&job.launcher.projects_root, &job.local_id)
        })?;
        let from = std::fs::metadata(&path).map_or(0, |m| m.len());
        Some(Self {
            path,
            from,
            text: job.text.trim().to_owned(),
            short: job.short.clone(),
            glues: &GLUES,
        })
    }

    /// Returns whether the message was seen.
    pub(super) async fn compare(self) -> bool {
        const LOOKS: u32 = 60;
        const EVERY: Duration = Duration::from_millis(if cfg!(test) { 2 } else { 1000 });
        for _ in 0..LOOKS {
            tokio::time::sleep(EVERY).await;
            let Some(glued) = self.look() else { continue };
            if glued && !self.glues.swap(true, Relaxed) {
                tracing::warn!(
                    short = %self.short,
                    "a message was glued to what stood in the input line; it is cleared before \
                     every message from now on"
                );
            }
            return true;
        }
        // A command of claude's own leaves no turn.
        if !self.text.starts_with('/') {
            tracing::warn!(
                short = %self.short,
                "a message was neither a turn nor in the queue a minute after it was sent"
            );
        }
        false
    }

    /// Whether something stands in front of the message, `None` while it is not there.
    fn look(&self) -> Option<bool> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(&self.path).ok()?;
        file.seek(SeekFrom::Start(self.from)).ok()?;
        let mut added = Vec::new();
        file.read_to_end(&mut added).ok()?;
        String::from_utf8_lossy(&added).lines().find_map(|line| {
            let line = serde_json::from_str::<Value>(line).ok()?;
            is_glued(&message_of(&line)?, &self.text)
        })
    }
}

/// The text of a line that holds a message: a turn, or an entry of the queue.
fn message_of(line: &Value) -> Option<String> {
    match line["type"].as_str()? {
        "user" => Some(user_text(line)),
        "queue-operation" if line["operation"] == "enqueue" => {
            line["content"].as_str().map(str::to_owned)
        }
        _ => None,
    }
}

/// Messages of a queue may be put together, each on lines of its own: only what stands on the same
/// line was typed there. A short text can be part of any other line, so it has to stand alone.
fn is_glued(arrived: &str, sent: &str) -> Option<bool> {
    const TELLING: usize = 12;
    if sent.chars().count() < TELLING {
        return arrived.lines().any(|line| line.trim() == sent).then_some(false);
    }
    let at = arrived.find(sent)?;
    let before = arrived[..at].rsplit('\n').next().unwrap_or_default();
    Some(!before.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_versions_proven_to_do_so_take_a_message_past_the_line() {
        for (version, past) in [
            (Some("2.1.358"), true),
            (Some("2.1.359"), true),
            (Some("2.2.0"), true),
            (Some("2.1.357"), false),
            (Some("2.0.999"), false),
            (Some("nonsense"), false),
            (None, false),
        ] {
            assert_eq!(is_since(version), past, "{version:?}");
        }
    }

    #[test]
    fn what_stands_in_front_of_a_message_on_its_line_was_typed_there() {
        for (arrived, glued) in [
            ("hello out\nthere", Some(false)),
            ("  hello out\nthere", Some(false)),
            ("another message\nhello out\nthere", Some(false)),
            ("half a thoughthello out\nthere", Some(true)),
            ("first\nhalf a thought hello out\nthere and on", Some(true)),
            ("hello out", None),
        ] {
            assert_eq!(is_glued(arrived, "hello out\nthere"), glued, "{arrived:?}");
        }
        for (arrived, seen) in [
            ("ok", Some(false)),
            ("another\n ok ", Some(false)),
            ("is that ok", None),
            ("okay", None),
        ] {
            assert_eq!(is_glued(arrived, "ok"), seen, "{arrived:?}");
        }
        assert_eq!(is_glued("anything", ""), None);
    }

    #[tokio::test]
    async fn the_message_is_found_as_a_turn_and_in_the_queue() {
        static SEEN: AtomicBool = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let old = "{\"type\":\"user\",\"message\":{\"content\":\"draft hello out there\"}}\n";
        for (line, glued) in [
            (serde_json::json!({"type":"user","message":{"content":"hello out there"}}), false),
            (
                serde_json::json!({"type":"user","message":{"content":[{"type":"text","text":"xhello out there"}]}}),
                true,
            ),
            (
                serde_json::json!({"type":"queue-operation","operation":"enqueue","content":"x hello out there"}),
                true,
            ),
        ] {
            std::fs::write(&path, old).unwrap();
            let from = std::fs::metadata(&path).unwrap().len();
            SEEN.store(false, Relaxed);
            let watch = Watch {
                path: path.clone(),
                from,
                text: "hello out there".into(),
                short: "s".into(),
                glues: &SEEN,
            };
            assert_eq!(watch.look(), None, "what was there before doesn't count");
            std::fs::write(&path, format!("{old}{line}\n")).unwrap();
            assert_eq!(watch.look(), Some(glued), "{line}");
            assert!(watch.compare().await);
            assert_eq!(SEEN.load(Relaxed), glued, "{line}");
        }
        let watch = Watch {
            path: path.clone(),
            from: 0,
            text: "never arrived at all".into(),
            short: "s".into(),
            glues: &SEEN,
        };
        SEEN.store(false, Relaxed);
        assert!(!watch.compare().await && !SEEN.load(Relaxed), "unseen is not glued");
    }
}
