//! Session outcomes: the structured end of a session's work.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use ts_rs::TS;
use uuid::Uuid;

pub const OUTCOME_HEADLINE_MAX: usize = 200;
pub const OUTCOME_BODY_MAX: usize = 16_384;
pub const OUTCOME_EVIDENCE_MAX: usize = 20;
pub const OUTCOME_EVIDENCE_ITEM_MAX: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    Result,
    NeedsInput,
    Failed,
    EndedWithoutOutcome,
}

impl OutcomeStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Result => "result",
            Self::NeedsInput => "needs_input",
            Self::Failed => "failed",
            Self::EndedWithoutOutcome => "ended_without_outcome",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "result" => Some(Self::Result),
            "needs_input" => Some(Self::NeedsInput),
            "failed" => Some(Self::Failed),
            "ended_without_outcome" => Some(Self::EndedWithoutOutcome),
            _ => None,
        }
    }

    /// The `status` the dispatch callback has always carried, so a flow that
    /// switches on `success` / `failed` keeps working.
    #[must_use]
    pub const fn callback_status(self) -> &'static str {
        match self {
            Self::Result => "success",
            Self::NeedsInput => "needs_input",
            Self::Failed | Self::EndedWithoutOutcome => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum OutcomeSource {
    #[default]
    Tool,
    ResultFile,
    Text,
    Inferred,
}

impl OutcomeSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::ResultFile => "result_file",
            Self::Text => "text",
            Self::Inferred => "inferred",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "tool" => Some(Self::Tool),
            "result_file" => Some(Self::ResultFile),
            "text" => Some(Self::Text),
            "inferred" => Some(Self::Inferred),
            _ => None,
        }
    }

    /// Only declared outcomes reach the dispatch callback.
    #[must_use]
    pub const fn is_declared(self) -> bool {
        !matches!(self, Self::Inferred)
    }
}

/// Body for `POST /api/v1/daemon/sessions/{id}/outcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DeclareOutcomeRequest {
    pub status: OutcomeStatus,
    pub headline: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub source: OutcomeSource,
}

impl DeclareOutcomeRequest {
    /// A headline that is cut, or has more lines than the one kept, also opens the body.
    ///
    /// # Errors
    /// An empty headline, or `ended_without_outcome` from anything but the
    /// server's inference.
    pub fn normalized(self) -> Result<Self, String> {
        let said = self.headline.trim();
        let headline = cap_headline(said.lines().next().unwrap_or_default().trim());
        if headline.is_empty() {
            return Err("headline is required and was empty".to_owned());
        }
        let inferred = self.source == OutcomeSource::Inferred;
        if self.status == OutcomeStatus::EndedWithoutOutcome && !inferred {
            return Err("status must be \"result\", \"needs_input\" or \"failed\"".to_owned());
        }
        let body = self
            .body
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(|b| b.chars().take(OUTCOME_BODY_MAX).collect::<String>());
        let body = if headline == said { body } else { Some(opened_with(said, body)) };
        let mut evidence: Vec<String> = Vec::new();
        for item in &self.evidence {
            let item: String = item.trim().chars().take(OUTCOME_EVIDENCE_ITEM_MAX).collect();
            let room = evidence.len() < OUTCOME_EVIDENCE_MAX;
            if room && !item.is_empty() && !evidence.contains(&item) {
                evidence.push(item);
            }
        }
        Ok(Self { status: self.status, headline, body, evidence, source: self.source })
    }

    /// The outcome a worker's `RESULT_FILE` verdict stands for.
    ///
    /// `status` `success` is a result and `needs_input` / `needs_human` asks
    /// for input; any other value is a failure. The first line of `message` is the headline
    /// and the rest its body; a failure's `error` is its headline.
    #[must_use]
    pub fn from_result_file(verdict: &Value) -> Self {
        let text = |key: &str| {
            verdict.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        };
        let status = match text("status") {
            Some("success" | "result") => OutcomeStatus::Result,
            Some("needs_input" | "needs-input" | "needs_human") => OutcomeStatus::NeedsInput,
            _ => OutcomeStatus::Failed,
        };
        let (first, rest) = text("message").map_or((None, None), split_message);
        let (headline, body) = match (status, text("error")) {
            (OutcomeStatus::Failed, Some(error)) => {
                (error.to_owned(), text("message").map(str::to_owned))
            }
            (OutcomeStatus::Failed, None) => {
                (first.unwrap_or_else(|| "the worker reported a failure".to_owned()), rest)
            }
            _ => (first.unwrap_or_else(|| "the worker wrote its result".to_owned()), rest),
        };
        let evidence = verdict
            .get("evidence")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(evidence_line).collect())
            .unwrap_or_default();
        Self { status, headline, body, evidence, source: OutcomeSource::ResultFile }
    }
}

/// `body` behind all that was `said` in a shortened headline. It gets the room `body` leaves:
/// a long error log must not push out the message.
fn opened_with(said: &str, body: Option<String>) -> String {
    let body = body.unwrap_or_default();
    let room = OUTCOME_BODY_MAX.saturating_sub(body.chars().count() + 2);
    if room == 0 || body.starts_with(said) {
        return body;
    }
    let said: String = said.chars().take(room).collect();
    format!("{said}\n\n{body}").trim_end().to_owned()
}

/// Cuts an over-long headline at the last word boundary that leaves room for
/// "…"; a word that alone would cost half of it (a long URL, a language written
/// without spaces) is cut where it must be.
fn cap_headline(line: &str) -> String {
    if line.chars().count() <= OUTCOME_HEADLINE_MAX {
        return line.to_owned();
    }
    let keep = OUTCOME_HEADLINE_MAX - 1;
    let mut chars = line.char_indices().skip(keep);
    let (end, next) = chars.next().unwrap_or((line.len(), ' '));
    let prefix = &line[..end];
    let cut = if next.is_whitespace() {
        prefix
    } else {
        let word = prefix.rfind(char::is_whitespace).map_or(prefix, |i| &prefix[..i]);
        if word.chars().count() * 2 > keep { word } else { prefix }
    };
    let cut = cut.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
    let cut = if cut.is_empty() { prefix } else { cut };
    format!("{cut}…")
}

/// A string entry as written; a structured `{ kind, summary, … }` entry by its
/// summary, else as JSON.
fn evidence_line(item: &Value) -> Option<String> {
    match item {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => {
            let summary = o.get("summary").and_then(Value::as_str);
            Some(summary.map_or_else(|| item.to_string(), str::to_owned))
        }
        _ => None,
    }
}

fn split_message(message: &str) -> (Option<String>, Option<String>) {
    let message = message.trim();
    let (head, rest) = message.split_once('\n').unwrap_or((message, ""));
    let head = head.trim();
    let rest = rest.trim();
    ((!head.is_empty()).then(|| head.to_owned()), (!rest.is_empty()).then(|| rest.to_owned()))
}

/// The marker and its length when `line` opens a code fence: three or more backticks
/// or tildes, and after backticks no other one, which would be inline code.
fn opened_fence(line: &str) -> Option<(char, usize)> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = line.chars().take_while(|c| *c == mark).count();
    (run >= 3 && !(mark == '`' && line[run..].contains('`'))).then_some((mark, run))
}

/// `text` without the emphasis that wraps it: `marks`, opened before the prefix, or a
/// `**` around all of it. Stars inside the text stay.
fn unwrap_emphasis<'a>(rest: &'a str, marks: &str) -> &'a str {
    let text = rest.trim();
    if text.trim_matches('*').trim().is_empty() {
        return "";
    }
    let text = rest
        .strip_prefix(marks)
        .or_else(|| text.strip_prefix(marks).filter(|t| t.starts_with(char::is_whitespace)))
        .or_else(|| text.strip_suffix(marks))
        .or_else(|| text.strip_prefix(marks))
        .unwrap_or(text)
        .trim();
    text.strip_prefix("**")
        .and_then(|t| t.strip_suffix("**"))
        .filter(|t| !t.contains("**"))
        .unwrap_or(text)
        .trim()
}

/// Whether the text after `failed:` counts zero failures, as the summary of a
/// test run does: `0`, `none`, `0/41`, `0 of 41 tests`, `0, passed: 41`.
///
/// Any word it does not know makes it a real failure: `0 tests ran`, `0/41 passed`,
/// `0, errors: 3`.
fn counts_no_failure(headline: &str) -> bool {
    const COUNTED: [&str; 9] =
        ["of", "out", "total", "test", "tests", "check", "checks", "case", "cases"];
    const OTHER_COUNTS: [&str; 4] = ["passed", "skipped", "ignored", "succeeded"];
    let lower = headline.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase();
    if lower == "none" {
        return true;
    }
    let mut clauses = lower.split([',', ';', '|']).map(|clause| {
        clause
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | '(' | ')' | ':' | '*'))
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
    });
    let known = |word: &str| COUNTED.contains(&word) || word.parse::<u64>().is_ok();
    let first = clauses.next().unwrap_or_default();
    first.first() == Some(&"0")
        && first.iter().all(|word| known(word))
        && clauses.all(|words| words.iter().all(|w| known(w) || OTHER_COUNTS.contains(w)))
}

/// The outcome a `result:` / `needs input:` / `failed:` line in a turn's final
/// text declares. The last such line outside a code fence wins; the prefix is
/// case-insensitive and may be wrapped in `**`.
///
/// A `failed:` line that counts zero failures declares nothing.
#[must_use]
pub fn parse_text_outcome(text: &str) -> Option<DeclareOutcomeRequest> {
    const PREFIXES: [(&str, OutcomeStatus); 4] = [
        ("result:", OutcomeStatus::Result),
        ("needs input:", OutcomeStatus::NeedsInput),
        ("needs_input:", OutcomeStatus::NeedsInput),
        ("failed:", OutcomeStatus::Failed),
    ];
    let mut fence: Option<(char, usize)> = None;
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some((mark, run)) = fence {
            if line.len() >= run && line.chars().all(|c| c == mark) {
                fence = None;
            }
            continue;
        }
        fence = opened_fence(line);
        if fence.is_some() {
            continue;
        }
        let bare = line.trim_start_matches('*');
        // The star of a list opens no emphasis.
        let marks = if line.starts_with("* ") { "" } else { &line[..line.len() - bare.len()] };
        let bare = bare.trim_start();
        let lower = bare.to_ascii_lowercase();
        for (prefix, status) in PREFIXES {
            if lower.starts_with(prefix)
                && let Some(rest) = bare.get(prefix.len()..)
            {
                let headline = unwrap_emphasis(rest, marks);
                let no_failure = status == OutcomeStatus::Failed && counts_no_failure(headline);
                if !headline.is_empty() && !no_failure {
                    found = Some((status, headline.to_owned()));
                }
                break;
            }
        }
    }
    found.map(|(status, headline)| DeclareOutcomeRequest {
        status,
        headline,
        body: None,
        evidence: Vec::new(),
        source: OutcomeSource::Text,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionOutcome {
    pub id: Uuid,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_seq: Option<i64>,
    pub status: OutcomeStatus,
    pub headline: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    pub source: OutcomeSource,
    pub created_at: DateTime<Utc>,
}

impl From<&SessionOutcome> for DeclareOutcomeRequest {
    fn from(o: &SessionOutcome) -> Self {
        Self {
            status: o.status,
            headline: o.headline.clone(),
            body: o.body.clone(),
            evidence: o.evidence.clone(),
            source: o.source,
        }
    }
}

/// A rejection is a tool-level result the model reads, not an HTTP error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DeclareOutcomeResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SessionOutcome>,
    #[serde(default)]
    pub callback_queued: bool,
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(raw: &str) -> Option<(OutcomeStatus, String)> {
        parse_text_outcome(raw).map(|o| (o.status, o.headline))
    }

    #[test]
    fn each_text_prefix_maps_to_its_status() {
        assert_eq!(text("result: PR opened"), Some((OutcomeStatus::Result, "PR opened".into())));
        assert_eq!(
            text("Needs input: which branch?"),
            Some((OutcomeStatus::NeedsInput, "which branch?".into()))
        );
        assert_eq!(text("FAILED: no repo"), Some((OutcomeStatus::Failed, "no repo".into())));
        assert_eq!(
            text("**result:** shipped 0.3"),
            Some((OutcomeStatus::Result, "shipped 0.3".into()))
        );
    }

    #[test]
    fn the_last_line_outside_a_fence_wins_and_prose_is_ignored() {
        let raw = "Done.\nresult: first\n\n```\nfailed: example inside a fence\n```\n\
                   needs input: the token";
        assert_eq!(text(raw), Some((OutcomeStatus::NeedsInput, "the token".into())));
        assert_eq!(text("The result: was fine, mid-sentence"), None);
        assert_eq!(text("no declaration here"), None);
        assert_eq!(text("result:   "), None);
        assert_eq!(parse_text_outcome("result: x").unwrap().source, OutcomeSource::Text);
    }

    #[test]
    fn a_count_of_zero_failures_declares_nothing() {
        for zero in [
            "Failed: 0",
            "**Failed:** 0",
            "**Failed: 0**",
            "failed: none.",
            "Failed: 0/41",
            "Failed: 0 of 41 tests",
            "Failed: 0 (total 41)",
            "Failed: 0, Passed: 41, Skipped: 2",
            "Failed: 0 | Passed: 41",
        ] {
            assert_eq!(text(zero), None, "{zero}");
            assert_eq!(
                text(&format!("result: PR opened\n\nPassed: 41\n{zero}")),
                Some((OutcomeStatus::Result, "PR opened".into())),
                "{zero}"
            );
        }
    }

    #[test]
    fn a_real_failure_that_starts_with_a_number_still_counts() {
        for failure in [
            "3",
            "3 of 41 tests",
            "05",
            "0.5% of the rows are missing",
            "0 tests ran",
            "0/41 passed",
            "0, but the deploy broke",
            "0, Errors: 3",
            "0 (3 errors)",
            "0 | 3 errors",
            "none of the tests ran",
            "no repo",
        ] {
            assert_eq!(
                text(&format!("failed: {failure}")),
                Some((OutcomeStatus::Failed, failure.into())),
                "{failure}"
            );
        }
        assert_eq!(text("result: 0"), Some((OutcomeStatus::Result, "0".into())));
    }

    #[test]
    fn normalizing_keeps_one_capped_line_and_distinct_evidence() {
        let req = DeclareOutcomeRequest {
            status: OutcomeStatus::Result,
            headline: format!("\n  {}\nsecond line", "h".repeat(OUTCOME_HEADLINE_MAX + 5)),
            body: Some("   ".into()),
            evidence: vec![" a ".into(), "a".into(), String::new(), "b".into()],
            source: OutcomeSource::Tool,
        }
        .normalized()
        .unwrap();
        assert_eq!(req.headline.chars().count(), OUTCOME_HEADLINE_MAX);
        assert!(req.headline.ends_with("h…"));
        let whole = format!("{}\nsecond line", "h".repeat(OUTCOME_HEADLINE_MAX + 5));
        assert_eq!(req.body, Some(whole), "what the headline drops is in the body");
        assert_eq!(req.evidence, ["a", "b"]);
    }

    #[test]
    fn a_long_headline_ends_on_a_word_and_an_ellipsis() {
        let words = "The real issue is that the 4 passkey email templates are still placeholders, ";
        let long = words.repeat(4);
        let capped = cap_headline(&long);
        assert!(capped.chars().count() <= OUTCOME_HEADLINE_MAX);
        let kept = capped.strip_suffix('…').unwrap();
        assert!(long.starts_with(kept));
        let after = long[kept.len()..].chars().next().unwrap();
        assert!(after.is_whitespace() || after == ',', "cut mid-word: {capped}");
        assert!(!kept.ends_with(char::is_whitespace));

        let exact = "é".repeat(OUTCOME_HEADLINE_MAX);
        assert_eq!(cap_headline(&exact), exact);
        let boundary = format!("{} tail", "a".repeat(OUTCOME_HEADLINE_MAX - 1));
        assert_eq!(cap_headline(&boundary), format!("{}…", "a".repeat(OUTCOME_HEADLINE_MAX - 1)));
    }

    #[test]
    fn normalizing_refuses_an_empty_headline_and_a_declared_ended_without_outcome() {
        let mut req = DeclareOutcomeRequest {
            status: OutcomeStatus::Result,
            headline: "  \n ".into(),
            body: None,
            evidence: Vec::new(),
            source: OutcomeSource::Tool,
        };
        assert!(req.clone().normalized().is_err());
        req.headline = "x".into();
        req.status = OutcomeStatus::EndedWithoutOutcome;
        assert!(req.clone().normalized().is_err());
        req.source = OutcomeSource::Inferred;
        assert!(req.normalized().is_ok());
    }

    #[test]
    fn a_result_file_verdict_converts_to_the_outcome_a_tool_would_declare() {
        let file = DeclareOutcomeRequest::from_result_file(&json!({
            "task_id": "T-1", "flow": "codex-dispatch", "status": "success", "error": null,
            "message": "Opened PR 12\n\nAll checks pass.",
            "evidence": ["https://example.test/pr/12"],
        }));
        assert_eq!(file.status, OutcomeStatus::Result);
        assert_eq!(file.headline, "Opened PR 12");
        assert_eq!(file.body.as_deref(), Some("All checks pass."));
        assert_eq!(file.evidence, ["https://example.test/pr/12"]);
        assert_eq!(file.source, OutcomeSource::ResultFile);

        let failed = DeclareOutcomeRequest::from_result_file(&json!({
            "status": "failed", "error": "boom", "message": "partial work",
        }));
        assert_eq!(failed.status, OutcomeStatus::Failed);
        assert_eq!(failed.headline, "boom");
        assert_eq!(failed.body.as_deref(), Some("partial work"));

        let human = DeclareOutcomeRequest::from_result_file(&json!({
            "status": "needs_human", "message": "approve the deploy",
            "evidence": [{ "kind": "test-run", "summary": "14 tests pass" }, 3],
        }));
        assert_eq!(human.status, OutcomeStatus::NeedsInput);
        assert_eq!(human.evidence, ["14 tests pass"]);

        let bare = DeclareOutcomeRequest::from_result_file(&json!({ "status": "weird" }));
        assert_eq!(bare.status, OutcomeStatus::Failed);
        assert!(bare.normalized().is_ok(), "a verdict with no text still has a headline");
    }

    #[test]
    fn statuses_and_sources_round_trip_their_wire_names() {
        for s in [
            OutcomeStatus::Result,
            OutcomeStatus::NeedsInput,
            OutcomeStatus::Failed,
            OutcomeStatus::EndedWithoutOutcome,
        ] {
            assert_eq!(OutcomeStatus::parse(s.as_str()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), json!(s.as_str()));
        }
        for s in [
            OutcomeSource::Tool,
            OutcomeSource::ResultFile,
            OutcomeSource::Text,
            OutcomeSource::Inferred,
        ] {
            assert_eq!(OutcomeSource::parse(s.as_str()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), json!(s.as_str()));
        }
        assert_eq!(OutcomeStatus::Result.callback_status(), "success");
        assert!(!OutcomeSource::Inferred.is_declared());
    }
}
