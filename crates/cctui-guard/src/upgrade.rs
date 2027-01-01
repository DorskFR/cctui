//! Which steps of a context pack behave differently since 0.37.0, told without
//! any text of the prompts: `cctui-guard upgrade-check`.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::ir::{Workflow, WorkflowStep};
use crate::rules::{begins_in_tool_name, names_only_tools};

const COMMANDS: [&str; 28] = [
    "awk", "bash", "cargo", "cat", "cp", "curl", "docker", "echo", "find", "gh", "git", "grep",
    "jq", "ls", "make", "mkdir", "mv", "node", "npm", "npx", "pnpm", "python", "python3", "rg",
    "rm", "sed", "sh", "tee",
];

const NEEDS_ROOT: [&str; 9] =
    ["apt", "apt-get", "apk", "chown", "iptables", "mount", "sudo", "systemctl", "useradd"];

/// One line per change of `step`. It names no word of the prompt but the number of the step.
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn changes(step: &WorkflowStep, sets: &HashMap<String, Vec<String>>) -> Vec<String> {
    let allowed = step.allowed.expand_allowed(sets);
    let disallowed = step.disallowed.expand(sets);
    let mut found = Vec::new();
    let had_shell = !disallowed.iter().any(|word| word == "*" || word.eq_ignore_ascii_case("bash"));
    if names_only_tools(&allowed) && had_shell {
        let shown =
            if shows_a_command(&step.body) { "its text shows one" } else { "if it runs any" };
        found.push(format!(
            "[allowed] names only tools, so it can no longer run shell commands ({shown}): name \
             the commands it needs, or Bash"
        ));
    }
    if !allowed.is_empty() && !allowed.iter().any(|word| word == "*") {
        let unnamed = |tool: &String| {
            let call = format!("mcp {tool} {{}}");
            let name = |word: &String| word.split(" {").next().unwrap_or_default().to_owned();
            !allowed.iter().any(|word| begins_in_tool_name(&call, &name(word)))
        };
        if mcp_tools(&step.body).iter().any(unnamed) {
            found.push(
                "its text names an MCP tool that [allowed] does not: a word in the text of the \
                 call no longer allows it, so name the tool or its server"
                    .to_owned(),
            );
        }
        if allowed.iter().any(|word| only_in_an_input(word)) {
            found.push(
                "[allowed] holds a word that can only stand in the text of an MCP call: it no \
                 longer allows the call, so put the tool's name before it"
                    .to_owned(),
            );
        }
    }
    if allowed.iter().any(|word| tool_with_a_path(word)) {
        found.push(
            "[allowed] holds a file tool with a path behind it: that allows nothing any more, so \
             name the tool alone"
                .to_owned(),
        );
    }
    let gates: Vec<&String> = step.gate.iter().chain(step.transition.gates.values()).collect();
    if !gates.is_empty() || !step.judge.is_empty() {
        let root = gates.iter().any(|gate| words(gate).any(|word| NEEDS_ROOT.contains(&word)));
        let root =
            if root { "it looks as if it needs root" } else { "check that it needs no root" };
        found.push(format!(
            "its [gate] or [llmjudge] runs as the agent, no longer as root ({root}): it reaches \
             only the agent's files and the hosts of the step"
        ));
    }
    found
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || ";|&()".contains(c)).filter(|word| !word.is_empty())
}

/// Whether the text shows a command, in a shell block or between backticks. A call to the guard
/// is none: it always works.
fn shows_a_command(body: &str) -> bool {
    let runs = |line: &str| {
        let line = line.trim().trim_start_matches("$ ");
        words(line).next().is_some_and(|word| COMMANDS.contains(&word))
            && words(line).nth(1).is_some()
            && !line.contains("/transition")
            && !line.contains("CCTUI_GUARD_URL")
    };
    let mut fenced = false;
    body.lines().any(|line| {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            return false;
        }
        if fenced { runs(line) } else { line.split('`').skip(1).step_by(2).any(runs) }
    })
}

fn mcp_tools(body: &str) -> BTreeSet<String> {
    body.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .filter(|word| word.strip_prefix("mcp__").is_some_and(|rest| rest.contains("__")))
        .map(str::to_owned)
        .collect()
}

/// `Edit /src/a.rs`, which used to allow that one file.
fn tool_with_a_path(word: &str) -> bool {
    word.split_once(' ').is_some_and(|(tool, path)| {
        ["read", "edit", "write", "notebookedit"].contains(&tool.to_ascii_lowercase().as_str())
            && path.contains('/')
    })
}

/// A ticket number such as `DOC-12` or `DOC-`, or a piece of JSON.
fn only_in_an_input(word: &str) -> bool {
    if word.starts_with(['{', '"']) {
        return true;
    }
    word.split_once('-').is_some_and(|(project, number)| {
        project.len() > 1
            && project.starts_with(|c: char| c.is_ascii_uppercase())
            && project.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && number.chars().all(|c| c.is_ascii_digit())
    })
}

/// The prompt files of `pack`, with rules or without, sorted.
///
/// # Errors
/// When a folder can't be read.
pub fn prompts(pack: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = vec![pack.join("prompts")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|ext| ext == "md" || ext == "json") {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// The rules file a worker would use: the pack's own, else that of the pack it is laid over.
#[must_use]
pub fn rules_file(pack: &Path) -> Option<PathBuf> {
    let base = std::fs::read_to_string(pack.join("pack.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| table.get("base")?.as_str().map(|base| pack.join(base)))
        .unwrap_or_else(|| pack.join("../_base"));
    [pack.join("guard-rules.md"), base.join("guard-rules.md")].into_iter().find(|p| p.is_file())
}

/// The changes of every step of `workflow`, each with the step's number.
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn of_workflow(workflow: &Workflow, sets: &HashMap<String, Vec<String>>) -> Vec<(u32, String)> {
    let of = |step: &WorkflowStep| {
        let id = step.id;
        changes(step, sets).into_iter().map(move |change| (id, change)).collect::<Vec<_>>()
    };
    workflow.steps.iter().flat_map(of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(step: &str) -> Vec<String> {
        let workflow = Workflow::compile(&format!("# Step 1: Secret name\n{step}\n")).unwrap();
        let sets = HashMap::from([("code-read".to_owned(), vec!["Read".to_owned()])]);
        of_workflow(&workflow, &sets).into_iter().map(|(_, change)| change).collect()
    }

    #[test]
    fn a_step_of_tool_names_alone_loses_the_shell() {
        let shell = |step: &str| {
            let told = told(step);
            assert!(told.len() < 2, "{told:?}");
            told.first().map(|line| line.contains("its text shows one"))
        };
        assert_eq!(shell("[allowed]: code-read, Write"), Some(false));
        assert_eq!(shell("[allowed]: Read\nRun `git log -3`."), Some(true));
        assert_eq!(shell("[allowed]: Read\n```bash\n$ make test\n```"), Some(true));
        let transition = "[allowed]: Read\n```bash\ncurl -s \"$CCTUI_GUARD_URL/transition\"\n```";
        assert_eq!(shell(transition), Some(false), "a call to the guard always works");
        for same in [
            "Do it.",
            "[allowed]: *",
            "[allowed]: Read, Bash",
            "[allowed]: Read, git log",
            "[allowed]: Read\n[disallowed]: *",
            "[allowed]: Read\n[disallowed]: git push, Bash",
            "[allowed]: Read, Bash\n[disallowed]: Bash",
        ] {
            assert_eq!(shell(same), None, "{same}");
        }
    }

    #[test]
    fn a_file_tool_with_a_path_is_told() {
        for step in ["[allowed]: Bash, Edit /src/a.rs", "[allowed]: Bash, write docs/x.md"] {
            assert_eq!(told(step).len(), 1, "{step}");
        }
        for step in ["[allowed]: Bash, Edit", "[allowed]: Bash, cat /src/a.rs"] {
            assert!(told(step).is_empty(), "{step}");
        }
    }

    #[test]
    fn an_mcp_tool_allowed_by_a_word_of_its_text_is_told() {
        for step in [
            "[allowed]: Bash, DOC-12\n",
            "[allowed]: Bash, DOC-\n",
            "[allowed]: Bash, {\"id\"\n",
            "[allowed]: Bash, issue\nCall mcp__hub__merge.",
        ] {
            assert_eq!(told(step).len(), 1, "{step}");
        }
        for step in [
            "[allowed]: Bash, mcp__hub\nCall mcp__hub__merge.",
            "[allowed]: Bash, merge {\"id\":\"DOC-\nCall mcp__hub__merge.",
            "[allowed]: *\nCall mcp__hub__merge.",
            "Call mcp__hub__merge.",
            "[allowed]: Bash, git-lfs, X-1y",
        ] {
            assert!(told(step).is_empty(), "{step}");
        }
    }

    #[test]
    fn a_gate_and_a_judge_are_told() {
        let root = told("[allowed]: Bash\n[gate]: cd /x && apt-get install -y jq");
        assert!(root.len() == 1 && root[0].contains("looks as if it needs root"), "{root:?}");
        let plain = told("[allowed]: Bash\n[gate]: make test");
        assert!(plain.len() == 1 && plain[0].contains("check that"), "{plain:?}");
        assert_eq!(told("[allowed]: Bash\n[llmjudge]\n- Is it done?\n").len(), 1);
    }
}
