//! Workflow guard — markdown-driven step engine for Claude worker sessions.
//!
//! Rust port of the Python `workflow-guard/daemon.py` reference implementation.
//! Parses `[allowed]`/`[disallowed]`/`[transition]`/`[network]` blocks from a
//! prompt markdown file and enforces them through a localhost HTTP server that
//! Claude Code's `PreToolUse` hook calls before every tool invocation.
//!
//! See the crate README for the canonical prompt-step and guard-rules format.

pub mod capability;
pub mod decision_log;
pub mod dialect;
pub mod engine;
pub mod exec;
pub mod ir;
pub mod lint;
pub mod parser;
pub mod proxy_sync;
pub mod resolve;
pub mod rules;
pub mod server;
pub mod tally;
pub mod upgrade;

pub use capability::{ExecTable, Grants, Registry, ResolveError};
pub use decision_log::{Decision, DecisionLog, Kind, Source, build_report};
pub use dialect::{DIALECT_HEADER, Dialect};
pub use engine::{Verdict, WorkflowEngine};
pub use ir::{Rule, Transition, Version, Workflow, WorkflowStep, json_schema};
pub use lint::{Diagnostic, LintReport, ResolvedStep, Severity, lint};
pub use parser::{
    JudgeQuestion, MAX_JUDGE_QUESTIONS, ParseError, Step, parse_guard_rules,
    parse_guard_rules_files, parse_guard_rules_into, parse_guard_rules_str, parse_keywords,
    parse_prompt_sets, parse_rules_imports, parse_steps, parse_transitions, rules_definitions,
    step_heading_numbers,
};
pub use resolve::{ResolvedSets, resolve_sets};
pub use rules::{check_rules, split_bash_segments};
