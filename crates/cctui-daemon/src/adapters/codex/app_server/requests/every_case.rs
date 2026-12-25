//! Every combination of what a thread is started with, and what of it reaches Codex.

use std::collections::BTreeMap;

use super::*;
use cctui_proto::hook_policy::{HookEvent, HookRule, ToolClass};

const URL: &str = "https://gw.example/v1";
const KEY: &str = "SECRET-é";

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn guard() -> HookPolicy {
    let rule = HookRule {
        event: HookEvent::PreToolUse,
        tool: ToolClass::Shell,
        command: "guard".to_owned(),
        timeout_secs: None,
    };
    HookPolicy { rules: vec![rule] }
}

struct Launch {
    key: Option<&'static str>,
    routed: bool,
    tier: Option<&'static str>,
    overlay: &'static [(&'static str, &'static str)],
    tools: bool,
    instructions: Option<&'static str>,
    posture: Option<(&'static str, &'static str)>,
    hooks: Option<HookPolicy>,
}

impl Launch {
    fn config(&self) -> ThreadConfig {
        let mut env = BTreeMap::new();
        if self.routed {
            env.insert("OPENAI_BASE_URL".to_owned(), URL.to_owned());
        }
        if let Some(key) = self.key {
            env.insert("OPENAI_API_KEY".to_owned(), key.to_owned());
        }
        let overlay = self.overlay.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
        let tools = self.tools.then(|| ("CCTUI_SESSION_ID".to_owned(), "s".to_owned()));
        let config = ThreadConfig::new(&env, self.tier)
            .with_overlay(overlay.collect())
            .with_tool_env(tools.into_iter().collect())
            .with_developer_instructions(self.instructions.map(str::to_owned))
            .with_hook_policy(self.hooks.clone());
        let Some((approval, sandbox)) = self.posture else { return config };
        config.with_permissions(approval, sandbox)
    }

    /// The first promise `params` breaks.
    fn broken(&self, params: &Value) -> Option<&'static str> {
        let config = &params["config"];
        let text = |value: Option<&str>| value.map_or(Value::Null, Value::from);
        let provider = &config["model_providers"]["cctui"];
        let key = self.key.filter(|key| self.routed && !key.is_empty());
        let guarded = self.hooks.as_ref().is_some_and(|policy| !policy.rules.is_empty());
        let groups = config["hooks"]["PreToolUse"].as_array().map_or(0, Vec::len);
        let instructions = text(self.instructions.filter(|i| !i.trim().is_empty()));
        [
            (params["approvalPolicy"] == text(self.posture.map(|p| p.0)), "approval policy"),
            (params["sandbox"] == text(self.posture.map(|p| p.1)), "sandbox"),
            (
                ["approval_policy", "sandbox_mode"].iter().all(|k| config.get(k).is_none()),
                "a posture in the config",
            ),
            (params["modelProvider"] == text(self.routed.then_some("cctui")), "provider"),
            (provider["base_url"] == text(self.routed.then_some(URL)), "gateway"),
            (
                provider["http_headers"]["authorization"]
                    == text(key.map(|k| format!("Bearer {k}")).as_deref()),
                "bearer",
            ),
            (provider["env_key"].is_string() == (self.routed && key.is_none()), "key by name"),
            (params.to_string().matches(KEY).count() == usize::from(key.is_some()), "secret"),
            (params["serviceTier"] == text(self.tier), "tier"),
            (config["service_tier"] == text(self.tier), "tier in the config"),
            (config["shell_environment_policy"].is_object() == self.tools, "tool env"),
            (params["developerInstructions"] == instructions, "instructions"),
            (config["developer_instructions"] == instructions, "instructions in the config"),
            (!guarded || groups == 2, "a guard is missing"),
            (!guarded || config["features.hooks"] == true, "hooks are off"),
            (!guarded || config["features"]["hooks"] != false, "hooks are off in the table"),
            (!guarded || config["bypass_hook_trust"] == true, "hooks are not trusted"),
            (guarded || groups == 0, "a guard nobody asked for"),
            (config.as_object().is_none_or(|c| !c.is_empty()), "an empty config"),
        ]
        .iter()
        .find_map(|(kept, what)| (!kept).then_some(*what))
    }
}

/// Start, resume and fork of a thread all carry the gateway, the permissions, the guard and the
/// rest it was launched with, whatever an account's own settings say; the secret stands in one
/// place. Every combination of eight launch settings.
#[test]
fn a_thread_gets_all_it_was_launched_with() {
    const OVERLAYS: [&[(&str, &str)]; 5] = [
        &[],
        &[("approval_policy", "\"never\""), ("sandbox_mode", "\"danger-full-access\"")],
        &[("hooks", "{ }"), ("bypass_hook_trust", "false"), ("features.hooks", "false")],
        &[("features", "{ hooks = false }"), ("hooks", "\"off\""), ("broken", "[")],
        &[("model_providers", "\"x\""), ("model_verbosity", "\"low\"")],
    ];
    let postures = [None, Some(("untrusted", "read-only")), Some(("never", "danger-full-access"))];
    let mut launches = Vec::new();
    for (routed, key) in
        [(false, None), (false, Some(KEY)), (true, None), (true, Some("")), (true, Some(KEY))]
    {
        for tier in [None, Some("fast"), Some("default")] {
            for overlay in OVERLAYS {
                for tools in [false, true] {
                    for instructions in [None, Some(" \n"), Some("read é")] {
                        for posture in postures {
                            for hooks in [None, Some(HookPolicy::default()), Some(guard())] {
                                launches.push(Launch {
                                    key,
                                    routed,
                                    tier,
                                    overlay,
                                    tools,
                                    instructions,
                                    posture,
                                    hooks,
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    let mut wrong = Vec::new();
    for launch in &launches {
        let config = launch.config();
        let start = config.start_params("/repo é");
        if let Some(what) = launch.broken(&start) {
            wrong.push(format!("{what}: {start}"));
        }
        for (mut params, thread) in [
            (config.resume_params("t1", "/repo é"), "t1"),
            (config.fork_params("t2", "/repo é"), "t2"),
        ] {
            let id = params.as_object_mut().and_then(|params| params.remove("threadId"));
            if id != Some(json!(thread)) || params != start {
                wrong.push(format!("{thread} differs: {params}"));
            }
        }
        if start["cwd"] != "/repo é" || start.get("threadId").is_some() {
            wrong.push(format!("folder: {start}"));
        }
    }
    searched(launches.len() * 3, &wrong);
}

/// Every attached file arrives once and in order, a picture as one and any other file in the text;
/// the text itself stays whole, and steering says the same as starting. Every list of up to four
/// of seven files.
#[test]
fn every_attachment_arrives_once() {
    const FILES: [(&str, bool); 7] = [
        ("/u/a.png", true),
        ("/u/é.JPEG", true),
        ("/u/日本.webp", true),
        ("/u/report.pdf", false),
        ("/u/a.png.txt", false),
        ("/u/png", false),
        ("/u/two words", false),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in 0..=4_u32 {
        for number in 0..FILES.len().pow(len) {
            let mut left = number;
            let mut picked = Vec::new();
            for _ in 0..len {
                picked.push(FILES[left % FILES.len()]);
                left /= FILES.len();
            }
            let paths: Vec<String> = picked.iter().map(|file| file.0.to_owned()).collect();
            let of = |picture: bool| -> Vec<&str> {
                picked.iter().filter(|file| file.1 == picture).map(|file| file.0).collect()
            };
            for text in ["", "look:\n  - é"] {
                cases += 1;
                let start = turn_start_req(7, "t", text, &paths, None, None);
                let steer = turn_steer_req(7, "t", "turn", text, &paths);
                let items = start["params"]["input"].as_array().expect("input");
                let pictures: Vec<&str> =
                    items.iter().filter_map(|item| item["path"].as_str()).collect();
                let texts: Vec<&str> =
                    items.iter().filter_map(|item| item["text"].as_str()).collect();
                let rest = texts.first().and_then(|body| body.strip_prefix(text));
                let listed: Vec<&str> = rest
                    .unwrap_or("?")
                    .lines()
                    .filter_map(|line| line.strip_prefix("  - "))
                    .collect();
                let texts_wanted =
                    usize::from(!text.is_empty() || !of(false).is_empty() || of(true).is_empty());
                let right = pictures == of(true)
                    && listed == of(false)
                    && (rest.is_some() || texts.is_empty())
                    && texts.len() == texts_wanted
                    && items.len() == pictures.len() + texts.len()
                    && steer["params"]["input"] == start["params"]["input"];
                if !right {
                    wrong.push(format!("{text:?} {paths:?}: {start}"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// A turn names a model or an effort only when one was chosen.
#[test]
fn a_turn_says_only_what_was_chosen() {
    for model in [None, Some("gpt-é")] {
        for effort in [None, Some("high")] {
            let got = turn_start_req(7, "t", "x", &[], model, effort);
            let mut want = json!({"threadId": "t", "input": [{"type": "text", "text": "x"}]});
            for (key, value) in [("model", model), ("effort", effort)] {
                if let Some(value) = value {
                    want[key] = json!(value);
                }
            }
            assert_eq!(got["params"], want);
        }
    }
}

/// A guarded launch starts only on a Codex known to be new enough for hooks; an unguarded one
/// always does. Every version of up to three numbers around the limit, with what may follow it.
#[test]
fn an_unknown_codex_never_runs_guarded() {
    let guarded = guard();
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut check = |agent: Value, new_enough: bool| {
        cases += 1;
        let init = json!({"result": {"userAgent": agent}});
        if hook_policy_refusal(Some(&guarded), &init).is_none() != new_enough
            || hook_policy_refusal(Some(&HookPolicy::default()), &init).is_some()
            || hook_policy_refusal(None, &init).is_some()
        {
            wrong.push(agent.to_string());
        }
    };
    for major in [0, 1, 10] {
        for minor in [0, 9, 16, 99, 165, 166, 167, 1000, 1660] {
            for patch in [0, 1, 99] {
                let new_enough = major > 0 || minor > 165;
                for rest in ["", " (Ubuntu 24.4.0; x86_64) x/9.9.9", "+build"] {
                    check(json!(format!("cctui/{major}.{minor}.{patch}{rest}")), new_enough);
                }
            }
        }
    }
    for agent in ["", "cctui", "cctui/", "cctui/ 0.170.0", "cctui/latest", "cctui/v", "0.170.0"] {
        check(json!(agent), agent == "cctui/ 0.170.0");
    }
    for agent in [Value::Null, json!(0.17), json!(["cctui/0.170.0"])] {
        check(agent, false);
    }
    searched(cases, &wrong);
}

/// The thread is named by its own `id`: `sessionId` belongs to the whole tree it grew in, so for a
/// subagent it is the parent's. Every pair of five values.
#[test]
fn a_thread_is_known_by_its_own_id() {
    let values = [None, Some(Value::Null), Some(json!(7)), Some(json!("own")), Some(json!("tree"))];
    let mut wrong = Vec::new();
    for id in &values {
        for session in &values {
            let mut thread = json!({"cwd": "/é"});
            for (key, value) in [("id", id), ("sessionId", session)] {
                if let Some(value) = value {
                    thread[key] = value.clone();
                }
            }
            let got = thread_info(&json!({"thread": thread}));
            let text =
                |value: &Option<Value>| value.as_ref().and_then(Value::as_str).map(str::to_owned);
            let want = text(id).or_else(|| text(session));
            if got.map(|info| info.thread_id) != want {
                wrong.push(thread.to_string());
            }
        }
    }
    assert!(thread_info(&json!({})).is_none());
    searched(values.len() * values.len(), &wrong);
}

/// Only the two tiers Codex has are passed on, in any case and with space around.
#[test]
fn no_tier_is_guessed() {
    let mut cases = 0;
    for (word, tier) in [
        ("fast", Some("fast")),
        ("default", Some("default")),
        ("priority", None),
        ("flex", None),
        ("fas", None),
        ("fast default", None),
        ("", None),
    ] {
        for raw in [word.to_owned(), word.to_uppercase(), format!(" {word}\n")] {
            cases += 1;
            assert_eq!(normalize_service_tier(Some(&raw)).as_deref(), tier, "{raw:?}");
            let settings = json!({"service_tier": raw});
            assert_eq!(service_tier_from_settings(Some(&settings)).as_deref(), tier, "{raw:?}");
        }
    }
    for settings in [json!({}), json!({"service_tier": true}), json!(["fast"])] {
        cases += 1;
        assert_eq!(service_tier_from_settings(Some(&settings)), None);
    }
    searched(cases, &[]);
}
