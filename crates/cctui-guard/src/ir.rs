//! Typed, versioned intermediate representation (IR) of a guard workflow.
//!
//! Markdown stays the authoring frontend, but every prompt compiles into this
//! canonical typed model: `Workflow { version, steps }` with enums instead of
//! raw strings. The IR *is* the schema — its JSON Schema (see [`json_schema`])
//! is the published, versioned artifact, and a second frontend can hand-author
//! a `workflow.json` that deserializes straight into [`Workflow`]. Both
//! frontends compile to the same [`Workflow`], which the engine enforces
//! directly: nothing is lowered back to a string and re-parsed at decision time,
//! so a token containing a `,` reaches enforcement intact.

use std::collections::{BTreeMap, HashMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::parser::{
    JudgeQuestion, ParseError, Step, expand_set, parse_prompt_sets, parse_rules_imports,
    parse_steps, parse_transitions, starts_rule, step_heading_numbers,
};

/// The IR schema version. Authored as a `[guard]: v1` header line (or the
/// `version` field of a `workflow.json`); missing ⇒ [`Version::V1`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Version {
    #[default]
    V1,
}

/// Document-level egress default for guarded steps that omit `[network]`.
///
/// Authored as a `[network-default]: allow|deny` header above the first step.
/// Absent ⇒ `deny`: a step-guarded prompt locks egress closed unless a step
/// grants hosts (or `[network]: *`). `allow` restores the legacy open behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NetworkDefault {
    Allow,
    Deny,
}

/// A capability rule (`[allowed]` / `[disallowed]`).
///
/// A wildcard, an explicit keyword/tool-set list, or unrestricted. Matches the
/// markdown semantics exactly — empty is unrestricted, `*` is the wildcard,
/// everything else is a comma-separated list of keywords and tool-set names
/// expanded at check time.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// No restriction — an empty `[allowed]`/`[disallowed]` line.
    #[default]
    Unrestricted,
    /// The `*` wildcard: matches every tool.
    Wildcard,
    /// An explicit list of keywords and/or tool-set names.
    List(Vec<String>),
}

impl Rule {
    /// Compile a raw `[allowed]`/`[disallowed]` value into a typed [`Rule`].
    #[must_use]
    pub fn from_raw(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::Unrestricted;
        }
        if trimmed == "*" {
            return Self::Wildcard;
        }
        Self::List(
            trimmed
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
        )
    }

    /// Render the [`Rule`] as the authored `[allowed]`/`[disallowed]` value, for
    /// display only — enforcement uses [`Rule::expand`].
    #[must_use]
    pub fn to_raw(&self) -> String {
        match self {
            Self::Unrestricted => String::new(),
            Self::Wildcard => "*".to_string(),
            Self::List(items) => items.join(", "),
        }
    }

    /// The concrete keyword list this rule grants/denies, with tool-set names
    /// expanded recursively. Each listed token is expanded whole: a keyword
    /// containing a `,` is never re-split.
    #[must_use]
    #[allow(clippy::implicit_hasher)]
    pub fn expand(&self, tool_sets: &HashMap<String, Vec<String>>) -> Vec<String> {
        match self {
            Self::Unrestricted => Vec::new(),
            Self::Wildcard => vec!["*".to_string()],
            Self::List(items) => {
                let mut out = Vec::new();
                for item in items {
                    let item = item.trim();
                    if item.is_empty() {
                        continue;
                    }
                    let mut seen = HashSet::new();
                    expand_set(item, tool_sets, &mut seen, &mut out);
                }
                out
            }
        }
    }

    /// [`Self::expand`] for an `[allowed]` rule, where no word at all would read
    /// as unrestricted: a list of nothing but empty sets keeps their names, each
    /// with a NUL behind it, which no tool call can match.
    #[must_use]
    #[allow(clippy::implicit_hasher)]
    pub fn expand_allowed(&self, tool_sets: &HashMap<String, Vec<String>>) -> Vec<String> {
        let mut words = self.expand(tool_sets);
        if let Self::List(items) = self
            && words.is_empty()
        {
            words.extend(items.iter().map(|item| format!("{}\0", item.trim())));
        }
        words
    }
}

/// A typed `[transition]`: the valid next step numbers and whether `Exit` is an
/// authored target (Exit is always allowed regardless, per the engine).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    /// Numeric next steps, in authored order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<u32>,
    /// Whether `Exit` appears in the authored transition list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exit: bool,
    /// Per-target deterministic gate commands, keyed by target step. Runs only
    /// for that target, after the step-level `[gate]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gates: BTreeMap<u32, String>,
}

impl Transition {
    /// Compile a raw `[transition]` value into a typed [`Transition`].
    #[must_use]
    pub fn from_raw(raw: &str) -> Self {
        let (to, exit) = parse_transitions(raw);
        Self { to, exit, gates: BTreeMap::new() }
    }
}

/// One compiled workflow step: the typed equivalent of a parsed [`Step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStep {
    /// The step number (`# Step N`).
    pub id: u32,
    /// The step title (text after `Step N:`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The authoritative prose body re-injected on transition.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// Tools permitted in this step.
    #[serde(default, skip_serializing_if = "is_unrestricted")]
    pub allowed: Rule,
    /// Tools denied in this step.
    #[serde(default, skip_serializing_if = "is_unrestricted")]
    pub disallowed: Rule,
    /// Network-set names granted for the step's egress policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<String>,
    /// The valid transitions out of the step.
    pub transition: Transition,
    /// Optional deterministic completion `[gate]` shell command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    /// Opt-in `[compact]` directive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact: bool,
    /// Optional `[llmjudge]` acceptance questions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub judge: Vec<JudgeQuestion>,
    /// Optional `max-visits` re-entry bound: the step may be entered at most
    /// this many times before a transition into it is denied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_visits: Option<u32>,
}

const fn is_unrestricted(rule: &Rule) -> bool {
    matches!(rule, Rule::Unrestricted)
}

impl WorkflowStep {
    fn from_step(id: u32, step: &Step) -> Self {
        let gate = step.gate.trim();
        Self {
            id,
            title: step.title.clone(),
            body: step.body.clone(),
            allowed: Rule::from_raw(&step.allowed),
            disallowed: Rule::from_raw(&step.disallowed),
            network: step
                .network
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            transition: Transition {
                gates: step.transition_gates.clone(),
                ..Transition::from_raw(&step.transition)
            },
            gate: if gate.is_empty() { None } else { Some(gate.to_string()) },
            compact: step.compact,
            judge: step.llmjudge.clone(),
            max_visits: step.max_visits,
        }
    }
}

/// A tool-set / network-set definition authored inline in the prompt.
/// `extend` distinguishes `[name]+:` (append) from `[name]:` (replace).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDefinition {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extend: bool,
}

/// The canonical compiled workflow: a version tag plus the ordered steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    /// Where an editor finds this schema; without effect.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The IR schema version.
    #[serde(default)]
    pub version: Version,
    /// Document-level egress default for guarded steps without `[network]`.
    /// Absent ⇒ deny.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_default: Option<NetworkDefault>,
    /// `[rules]: <path>` imports of shared guard-rules files, in authored order,
    /// resolved relative to the prompt file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<String>,
    /// Tool/network sets defined inline in the prompt (highest precedence).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sets: Vec<SetDefinition>,
    /// The workflow steps, ordered by step number.
    pub steps: Vec<WorkflowStep>,
}

impl Workflow {
    /// Compile prompt markdown into the typed IR.
    ///
    /// Reuses the markdown step parser, then reads the optional `[guard]: vN`
    /// header for the version. The step semantics are unchanged; only the shape
    /// (typed enums vs raw strings) differs.
    pub fn compile(markdown: &str) -> Result<Self, ParseError> {
        let steps = parse_steps(markdown)?;
        let version = parse_version_header(markdown)?;
        let network_default = parse_network_default_header(markdown)?;
        let rules = parse_rules_imports(markdown);
        let sets = parse_prompt_sets(markdown)
            .into_iter()
            .map(|(name, members, extend)| SetDefinition { name, members, extend })
            .collect();
        let steps: Vec<WorkflowStep> =
            steps.iter().map(|(id, step)| WorkflowStep::from_step(*id, step)).collect();
        refuse_unguarded(&steps)?;
        Ok(Self { schema: None, version, network_default, rules, sets, steps })
    }

    /// Load the IR from a machine-authored `workflow.json` document.
    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        let workflow: Self = serde_json::from_str(json)?;
        refuse_unguarded(&workflow.steps)
            .map_err(<serde_json::Error as serde::de::Error>::custom)?;
        Ok(workflow)
    }

    /// The steps keyed by step number — the map the engine enforces. A repeated
    /// step id collapses, exactly as the markdown parser's map does.
    #[must_use]
    pub fn into_steps(self) -> BTreeMap<u32, WorkflowStep> {
        self.steps.into_iter().map(|s| (s.id, s)).collect()
    }
}

/// Refuse a step the engine would leave open: step 0, which it reads as "no
/// guard", and an `[allowed]` that is written but names nothing.
fn refuse_unguarded(steps: &[WorkflowStep]) -> Result<(), ParseError> {
    for step in steps {
        let message = if step.id == 0 {
            "step 0 is never guarded — number the steps from 1"
        } else if matches!(&step.allowed, Rule::List(words) if words.iter().all(|w| w.trim().is_empty()))
        {
            "[allowed] names nothing — leave it out to allow every tool"
        } else {
            continue;
        };
        return Err(ParseError { step: step.id, message: message.to_string() });
    }
    Ok(())
}

/// The trimmed lines above the first step heading, without code blocks.
fn above_steps(markdown: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for line in markdown.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        let info = line.trim_start_matches(if line.starts_with('~') { '~' } else { '`' });
        let marks = &line[..line.len() - info.len()];
        if let Some(open) = fence {
            if info.is_empty() && marks.starts_with(open) {
                fence = None;
            }
        } else if marks.len() >= 3 && !(marks.starts_with('`') && info.contains('`')) {
            fence = Some(marks);
        } else if step_heading_numbers(line).is_empty() {
            out.push(line);
        } else {
            break;
        }
    }
    out
}

/// Read the `[guard]: vN` header line (case-insensitive, `v` optional) that sits
/// above the first `# Step` heading. Missing ⇒ [`Version::V1`]. An unknown
/// version is a parse error.
fn parse_version_header(markdown: &str) -> Result<Version, ParseError> {
    for stripped in above_steps(markdown) {
        let lower = stripped.to_ascii_lowercase();
        if starts_rule(&lower, "[guard]") {
            let value = stripped.split_once(':').map_or("", |(_, v)| v.trim());
            let digits = value.trim_start_matches(['v', 'V']).trim();
            return match digits {
                "1" => Ok(Version::V1),
                other => Err(ParseError {
                    step: 0,
                    message: format!(
                        "[guard] header declares unsupported IR version '{other}' (supported: v1)"
                    ),
                }),
            };
        }
    }
    Ok(Version::V1)
}

/// Read the optional `[network-default]: allow|deny` header above the first step
/// heading. Missing ⇒ `None` (engine treats it as deny). An unknown value is a
/// parse error.
fn parse_network_default_header(markdown: &str) -> Result<Option<NetworkDefault>, ParseError> {
    for stripped in above_steps(markdown) {
        let lower = stripped.to_ascii_lowercase();
        if starts_rule(&lower, "[network-default]") {
            let value = stripped.split_once(':').map_or("", |(_, v)| v.trim()).to_ascii_lowercase();
            return match value.as_str() {
                "allow" => Ok(Some(NetworkDefault::Allow)),
                "deny" => Ok(Some(NetworkDefault::Deny)),
                other => Err(ParseError {
                    step: 0,
                    message: format!(
                        "[network-default] header must be 'allow' or 'deny', got '{other}'"
                    ),
                }),
            };
        }
    }
    Ok(None)
}

/// The published JSON Schema for the versioned [`Workflow`] IR.
#[must_use]
pub fn json_schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(Workflow))
        .expect("Workflow schema serializes to JSON")
}

#[cfg(test)]
mod every_case;
