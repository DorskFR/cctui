//! The tool calls of one transcript that have not begun: they wait for a hook,
//! a rule or a person.

use std::collections::VecDeque;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::{Instant, SystemTime};

use serde_json::Value;

/// A question is the last thing a transcript was written for, so its end is
/// enough when the daemon first sees it.
const FIRST_READ: u64 = 512 * 1024;
const READ_MAX: u64 = 4 * 1024 * 1024;
const SETTLED_KEPT: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Call {
    pub(super) id: String,
    pub(super) tool: String,
    pub(super) input: Value,
    pub(super) seen: Instant,
}

/// A call that began, ended or was given up, by the transcript's own clock.
#[derive(Debug)]
pub(super) struct Settled {
    pub(super) tool: String,
    pub(super) input: Value,
    pub(super) at: SystemTime,
}

#[derive(Debug, Default)]
pub(super) struct OpenCalls {
    offset: Option<u64>,
    pub(super) waiting: Vec<Call>,
    pub(super) settled: VecDeque<Settled>,
}

impl OpenCalls {
    /// Read the whole lines `path` has grown by.
    pub(super) fn scan(&mut self, path: &Path) {
        let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else { return };
        if self.offset.is_some_and(|offset| len < offset) {
            *self = Self::default();
        }
        let from = self.offset.unwrap_or_else(|| len.saturating_sub(FIRST_READ));
        if len == from {
            self.offset = Some(from);
            return;
        }
        let mut read = Vec::new();
        let whole = std::fs::File::open(path).and_then(|mut file| {
            file.seek(SeekFrom::Start(from))?;
            file.take(READ_MAX).read_to_end(&mut read)
        });
        if whole.is_err() {
            return;
        }
        let Some(end) = read.iter().rposition(|b| *b == b'\n') else {
            // One line longer than a read holds no question anybody waits on.
            if read.len() as u64 == READ_MAX {
                self.offset = Some(from + READ_MAX);
            }
            return;
        };
        for line in read[..end].split(|b| *b == b'\n') {
            self.feed(&String::from_utf8_lossy(line));
        }
        self.offset = Some(from + end as u64 + 1);
    }

    fn feed(&mut self, line: &str) {
        const TOLD: [&str; 3] = ["\"tool_use\"", "\"call-started\"", "\"user\""];
        if !TOLD.iter().any(|told| line.contains(told)) {
            return;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else { return };
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
        let at = text(&row, "timestamp")
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
            .map_or_else(SystemTime::now, SystemTime::from);
        let content = row.pointer("/message/content");
        let blocks = || content.and_then(Value::as_array).into_iter().flatten();
        let of_type = |v: &Value, kind: &str| v.get("type").and_then(Value::as_str) == Some(kind);
        match row.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                for block in blocks().filter(|b| of_type(b, "tool_use")) {
                    let (Some(id), Some(tool)) = (text(block, "id"), text(block, "name")) else {
                        continue;
                    };
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    self.waiting.push(Call { id, tool, input, seen: Instant::now() });
                }
            }
            Some("call-started") => {
                if let Some(id) = text(&row, "toolUseId") {
                    self.settle(at, |call| call.id == id);
                }
            }
            Some("user") => {
                let results: Vec<String> = blocks()
                    .filter(|b| of_type(b, "tool_result"))
                    .filter_map(|b| text(b, "tool_use_id"))
                    .collect();
                // Words of a person: no question of an earlier call is open any more.
                let prompt = results.is_empty() && row.get("isMeta") != Some(&Value::Bool(true));
                self.settle(at, |call| prompt || results.contains(&call.id));
            }
            _ => {}
        }
    }

    fn settle(&mut self, at: SystemTime, over: impl Fn(&Call) -> bool) {
        let (over, waiting) = std::mem::take(&mut self.waiting).into_iter().partition(over);
        self.waiting = waiting;
        self.settled.extend(over.into_iter().map(|Call { tool, input, .. }| Settled {
            tool,
            input,
            at,
        }));
        self.settled.drain(..self.settled.len().saturating_sub(SETTLED_KEPT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn call(id: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"mcp__zz__other","input":{{"say":"{id}"}}}}]}}}}"#
        )
    }

    fn fed(lines: &[&str]) -> Vec<String> {
        let mut calls = OpenCalls::default();
        for line in lines {
            calls.feed(line);
        }
        calls.waiting.into_iter().map(|c| c.id).collect()
    }

    #[test]
    fn a_call_waits_until_it_begins_ends_or_a_person_writes() {
        let (a, b) = (call("a"), call("b"));
        let started =
            r#"{"type":"call-started","toolUseId":"a","timestamp":"2026-12-26T09:17:53.561Z"}"#;
        let result =
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}"#;
        let prompt = r#"{"type":"user","message":{"content":"go on"}}"#;
        let meta = r#"{"type":"user","isMeta":true,"message":{"content":"a reminder"}}"#;
        assert_eq!(fed(&[&a, &b]), ["a", "b"]);
        assert_eq!(fed(&[&a, &b, started]), ["b"]);
        assert_eq!(fed(&[&a, &b, result]), ["b"]);
        assert_eq!(fed(&[&a, &b, meta]), ["a", "b"]);
        assert!(fed(&[&a, &b, prompt]).is_empty());
        let quoted =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"\"tool_use\""}]}}"#;
        assert!(fed(&[quoted]).is_empty());
    }

    #[test]
    fn a_transcript_is_read_once_in_whole_lines_and_from_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let old = call("old") + "\n" + &format!("{{\"x\":\"{}\"}}\n", "y".repeat(600 * 1024));
        let (head, tail) = (call("new"), "\n");
        std::fs::write(&path, old + &head).unwrap();
        let ids = |c: &OpenCalls| c.waiting.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        let mut calls = OpenCalls::default();
        calls.scan(&path);
        assert!(ids(&calls).is_empty(), "half a line");
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(tail.as_bytes()).unwrap();
        calls.scan(&path);
        calls.scan(&path);
        assert_eq!(ids(&calls), ["new"]);
        std::fs::write(&path, "").unwrap();
        calls.scan(&path);
        assert!(ids(&calls).is_empty(), "a new file");
    }
}
