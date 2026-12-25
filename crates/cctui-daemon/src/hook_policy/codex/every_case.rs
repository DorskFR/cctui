use super::*;

/// A rule and what Codex should be told: its matcher and the command, with the daemon at hand and
/// without it.
struct Case {
    rule: HookRule,
    matcher: Option<&'static str>,
    with: String,
    without: String,
}

const EXE: &str = "/opt/it's here/daemon";
const QUOTED: &str = r"'/opt/it'\''s here/daemon'";
const UNRESOLVED: &str =
    "echo 'cctui: the cctui-daemon binary is unresolved, this hook blocks' >&2; exit 2";
const UNRESOLVED_STOP: &str =
    "echo 'cctui: the cctui-daemon binary is unresolved, this hook did not run' >&2; exit 1";
const NO_SHIM: &str = "echo 'cctui: hook shim unavailable' >&2; exit 2";

/// Every tool on every event, a guard of the user's and one of the daemon's own. On a tool event a
/// file rule, and one for any tool, runs through the shim; without the daemon it blocks. Before a
/// call the rules on shells and subagents do so too, or Codex would take their `ask` for a yes.
fn rules() -> Vec<Case> {
    let tools = [
        (ToolClass::Shell, "Bash", Some("any")),
        (ToolClass::FileEdit, "apply_patch", Some("edit")),
        (ToolClass::FileWrite, "apply_patch", Some("write")),
        (ToolClass::Subagent, "spawn_agent", Some("any")),
        (ToolClass::Any, "*", Some("any")),
    ];
    let events = [
        (HookEvent::SessionStart, false),
        (HookEvent::UserPromptSubmit, false),
        (HookEvent::PreToolUse, true),
        (HookEvent::PostToolUse, true),
        (HookEvent::Stop, false),
    ];
    let mut out = Vec::new();
    for (event, of_a_tool) in events {
        for (tool, matcher, shim) in tools {
            let after = matches!(tool, ToolClass::Shell | ToolClass::Subagent);
            for own in [false, true] {
                let command = if own { "cctui-daemon x || exit 2" } else { "guard 'x'" };
                let (plain, quoted) = if own {
                    let inner = r"'\''/opt/it'\''\'\'''\''s here/daemon'\'' x || exit 2";
                    (format!("{QUOTED} x || exit 2"), format!("'{inner}'"))
                } else {
                    (command.to_owned(), r"'guard '\''x'\'''".to_owned())
                };
                let blocked = if event == HookEvent::Stop { UNRESOLVED_STOP } else { UNRESOLVED };
                let (with, without) = shim
                    .filter(|_| of_a_tool && (event == HookEvent::PreToolUse || !after))
                    .map_or_else(
                        || (plain.clone(), if own { blocked.to_owned() } else { plain.clone() }),
                        |tools| {
                            let shim = format!("{QUOTED} hook-shim apply-patch --tools {tools}");
                            (format!("{shim} --run {quoted}"), NO_SHIM.to_owned())
                        },
                    );
                let timeout_secs = own.then_some(7);
                out.push(Case {
                    rule: HookRule { event, tool, command: command.to_owned(), timeout_secs },
                    matcher: of_a_tool.then_some(matcher),
                    with,
                    without,
                });
            }
        }
    }
    // The refusal in a wrong place or with a shorter timeout is no stand-in for it.
    let stop = HookRule { event: HookEvent::Stop, tool: ToolClass::Any, ..refusal().rule };
    out.push(Case { rule: stop, matcher: None, without: UNRESOLVED_STOP.to_owned(), ..refusal() });
    out.push(Case { rule: HookRule { timeout_secs: Some(1), ..refusal().rule }, ..refusal() });
    out.push(refusal());
    out
}

/// What refuses an interactive shell session.
fn refusal() -> Case {
    Case {
        rule: HookRule {
            event: HookEvent::PreToolUse,
            tool: ToolClass::Shell,
            command: "cctui-daemon hook-shim no-interactive-shell || exit 2".to_owned(),
            timeout_secs: Some(10),
        },
        matcher: Some("Bash"),
        with: format!("{QUOTED} hook-shim no-interactive-shell || exit 2"),
        without: UNRESOLVED.to_owned(),
    }
}

/// Thread configs, and what of them stays beside the hooks.
fn starts() -> Vec<(Value, Value)> {
    let mine = json!([{ "hooks": [] }]);
    let same = |v: Value| (v.clone(), v);
    vec![
        (Value::Null, json!({})),
        (json!("x"), json!({})),
        same(json!({})),
        same(json!({ "service_tier": "fast", "hooks": { "PreToolUse": mine, "Other": 1 } })),
        same(json!({ "hooks": { "Stop": mine, "PostToolUse": {} } })),
        (json!({ "hooks": "x", "features": "x" }), json!({ "features": "x" })),
        (
            json!({ "features": { "web_search": true }, "features.hooks": false }),
            json!({ "features": { "web_search": true, "hooks": true } }),
        ),
        (
            json!({ "features": { "hooks": false }, "bypass_hook_trust": false }),
            json!({ "features": { "hooks": true } }),
        ),
    ]
}

/// Every rule becomes one group at the end of its event's list, with a matcher on tool events only.
/// A guard on shell calls brings the refusal of interactive sessions once, as the last rule. Hooks
/// are switched on and trusted, all else stays; no rules change nothing. Every list of up to two of
/// 53 rules, with and without the daemon, over eight configs for one rule and one for two.
#[test]
fn every_rule_becomes_a_hook_codex_obeys() {
    let (rules, starts, refusal) = (rules(), starts(), refusal());
    let n = rules.len();
    let one = (0..n).map(|a| vec![a]);
    let two = (0..n * n).map(|i| vec![i / n, i % n]);
    let mut cases = 0;
    for picked in std::iter::once(vec![]).chain(one).chain(two) {
        let policy = HookPolicy { rules: picked.iter().map(|i| rules[*i].rule.clone()).collect() };
        let mut told: Vec<&Case> = picked.iter().map(|i| &rules[*i]).collect();
        let guards = ["Bash", "*"].map(Some);
        let on_shell =
            |c: &&Case| c.rule.event == HookEvent::PreToolUse && guards.contains(&c.matcher);
        if told.iter().any(on_shell) && !picked.contains(&(n - 1)) {
            told.push(&refusal);
        }
        let over = if picked.len() == 2 { &starts[3..4] } else { &starts[..] };
        for (start, kept) in over {
            for exe in [Some(EXE.to_owned()), None] {
                cases += 1;
                let mut want = if picked.is_empty() { start.clone() } else { kept.clone() };
                if !picked.is_empty() {
                    want["features.hooks"] = json!(true);
                    want["bypass_hook_trust"] = json!(true);
                }
                for case in &told {
                    let command = if exe.is_some() { &case.with } else { &case.without };
                    let mut hook = json!({ "type": "command", "command": command });
                    if let Some(timeout) = case.rule.timeout_secs {
                        hook["timeout"] = json!(timeout);
                    }
                    let mut group = json!({ "hooks": [hook] });
                    if let Some(matcher) = case.matcher {
                        group["matcher"] = json!(matcher);
                    }
                    let list = &mut want["hooks"][format!("{:?}", case.rule.event)];
                    let before = list.as_array().cloned().unwrap_or_default();
                    *list = before.into_iter().chain([group]).collect();
                }
                let mut got = start.clone();
                assert_eq!(Codex { exe }.apply(&policy, &mut got), Ok(()));
                assert_eq!(got, want, "{policy:?} over {start}");
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
