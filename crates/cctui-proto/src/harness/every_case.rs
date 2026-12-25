use serde_json::json;

use super::*;

const MAX: u32 = u32::MAX;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn policies() -> Vec<HarnessUpdatePolicy> {
    let ids = ["claude-code", "codex", "opencode", ""];
    let mut lists: Vec<Vec<&str>> = vec![vec![]];
    for length in 1..=3 {
        let longer: Vec<_> = lists.iter().filter(|l| l.len() == length - 1).cloned().collect();
        lists.extend(
            longer.iter().flat_map(|l| ids.map(|id| l.iter().copied().chain([id]).collect())),
        );
    }
    let every = lists.iter().flat_map(|l| [0, 1, 2, 24, MAX].map(|hours| (l, hours)));
    every
        .flat_map(|(l, interval_hours)| {
            [false, true].map(|enabled| HarnessUpdatePolicy {
                enabled,
                interval_hours,
                harnesses: l.iter().map(|h| (*h).to_owned()).collect(),
            })
        })
        .collect()
}

/// A tidied policy waits at least an hour and names each known harness once, in the order given.
/// Tidying twice changes nothing. A policy covers a harness when it is on and names it. Bound:
/// lists of up to three harnesses out of two known, one unknown and an empty name.
#[test]
fn a_policy_is_tidied_and_covers_what_it_names() {
    let mut cases = 0;
    for policy in policies() {
        let tidy = policy.clone().normalized();
        assert_eq!(
            (tidy.enabled, tidy.interval_hours),
            (policy.enabled, if policy.interval_hours == 0 { 1 } else { policy.interval_hours })
        );
        let at =
            |h: &str| policy.harnesses.iter().position(|x| x == h).map(|at| (at, h.to_owned()));
        let mut want: Vec<_> = KNOWN_HARNESSES.iter().filter_map(|h| at(h)).collect();
        want.sort();
        assert_eq!(tidy.harnesses, want.into_iter().map(|(_, h)| h).collect::<Vec<_>>());
        assert_eq!(tidy.clone().normalized(), tidy);
        for harness in ["claude-code", "codex", "opencode"] {
            cases += 1;
            let named = at(harness).is_some();
            assert_eq!(policy.covers(harness), policy.enabled && named, "{policy:?}");
        }
    }
    searched(cases);
}

/// The machine's own policy wins whole over the instance's; with neither, updates are off. The
/// server sends a policy exactly when the one a daemon holds, tidied, is another; a daemon that
/// holds none counts as off. So a daemon that got the policy is never sent it again. Bound: every
/// pair out of none and policies that differ in one field each.
#[test]
fn the_machine_wins_and_a_policy_is_sent_only_when_it_differs() {
    let policy = |enabled, interval_hours, names: &[&str]| HarnessUpdatePolicy {
        enabled,
        interval_hours,
        harnesses: names.iter().map(|h| (*h).to_owned()).collect(),
    };
    let both = ["claude-code", "codex"];
    let off = HarnessUpdatePolicy::default();
    assert_eq!(off, policy(false, 24, &both));
    let some = [
        None,
        Some(off),
        Some(policy(true, 24, &both)),
        Some(policy(true, 0, &both)),
        Some(policy(true, 1, &both)),
        Some(policy(true, 24, &["codex"])),
        Some(policy(true, 24, &["codex", "opencode", "codex"])),
        Some(policy(false, 24, &["codex"])),
    ];
    // Which of them come to the same once tidied.
    let tidied: [usize; 8] = [0, 0, 1, 2, 2, 3, 3, 4];
    let mut cases = 0;
    for (i, instance) in some.iter().enumerate() {
        for (m, machine) in some.iter().enumerate() {
            let got = HarnessUpdatePolicy::resolve(instance.as_ref(), machine.as_ref());
            let winner = if m == 0 { i } else { m };
            assert_eq!(got, some[winner].clone().unwrap_or_default().normalized());
            for (h, held) in some.iter().enumerate() {
                cases += 1;
                let report = HarnessReport { policy: held.clone(), ..HarnessReport::default() };
                assert_eq!(
                    report.needs_policy(&got),
                    tidied[h] != tidied[winner],
                    "{held:?} {got:?}"
                );
            }
            let told = HarnessReport { policy: Some(got.clone()), ..HarnessReport::default() };
            assert!(!told.needs_policy(&got));
        }
    }
    searched(cases);
}

/// Versions are read under the adapter's id, a null one is no version, and the old key
/// `claude_code` stands for `claude-code` unless that is given too. A harness is skewed when both
/// its versions are known and differ. Bound: every pair of versions out of none, 1 and 2, for
/// three harnesses. Not covered: both keys at once with a null under the new one, which no daemon
/// sends.
#[test]
fn versions_are_read_by_adapter_and_compared() {
    let some = [None, Some("1"), Some("2")];
    let pairs: Vec<_> = some.iter().flat_map(|c| some.map(|d| (*c, d))).collect();
    let version = |(cli, daemon): (Option<&str>, Option<&str>)| HarnessVersion {
        cli: cli.map(Into::into),
        daemon: daemon.map(Into::into),
    };
    let null = serde_json::Value::Null;
    let mut cases = 0;
    for (key, claude) in ["claude-code", "claude_code"]
        .iter()
        .flat_map(|k| pairs.iter().map(move |p| (*k, Some(*p))).chain([(*k, None)]))
    {
        for codex in &pairs {
            cases += 1;
            let mut sent = json!({ "codex": version(*codex), "gemini": null });
            sent[key] = claude.map_or_else(|| null.clone(), |c| json!(version(c)));
            let read: HarnessVersions = serde_json::from_value(sent.clone()).unwrap();
            let mut want = HarnessVersions::default();
            assert!(want.is_empty());
            want.insert("codex", version(*codex));
            if let Some(claude) = claude {
                want.insert("claude-code", version(claude));
            }
            assert_eq!(read, want, "{sent}");
            assert!(!read.is_empty());
            assert_eq!(read.get("claude-code"), claude.map(version).as_ref());
            let skewed = |v: (Option<&'static str>, Option<&'static str>)| match v {
                (Some("1"), Some("2")) => Some(("1", "2")),
                (Some("2"), Some("1")) => Some(("2", "1")),
                _ => None,
            };
            let claude = claude.and_then(skewed).map(|(c, d)| ("claude-code", c, d));
            let codex = skewed(*codex).map(|(c, d)| ("codex", c, d));
            assert_eq!(version_skew(&read), claude.into_iter().chain(codex).collect::<Vec<_>>());
        }
    }
    let both = json!({ "claude_code": { "cli": "1" }, "claude-code": { "cli": "2" } });
    let read: HarnessVersions = serde_json::from_value(both).unwrap();
    assert_eq!(read.iter().collect::<Vec<_>>(), [("claude-code", &version((Some("2"), None)))]);
    searched(cases + 1);
}

/// Only a denial, or a program that was not found, refuses a spawn, and the refusal names the
/// machine, the detail and the way out. Bound: every verdict there is.
#[test]
fn a_verdict_refuses_only_when_something_is_missing() {
    let detail = || "why".to_owned();
    for (verdict, ok) in [
        (CodexSandbox::Ok, true),
        (CodexSandbox::UsernsDenied { detail: detail() }, false),
        (CodexSandbox::Unknown { detail: detail() }, false),
    ] {
        assert_eq!((verdict.is_ok(), verdict.detail()), (ok, (!ok).then_some("why")));
    }
    for (verdict, ok) in [
        (MachineHealth::Ok, true),
        (MachineHealth::FolderDenied { detail: detail() }, false),
        (MachineHealth::NetworkDenied { detail: detail() }, false),
    ] {
        assert_eq!((verdict.is_ok(), verdict.detail()), (ok, (!ok).then_some("why")));
        let says = verdict.refusal("mac").unwrap_or_default();
        assert_eq!(says, if ok { String::new() } else { machine_health_fix("mac") + "\nwhy" });
        assert!(ok || says.contains("on mac:") && says.contains("`cctui-daemon doctor --grant`"));
    }
    for path in [None, Some("/bin/codex".to_owned())] {
        let found = path.is_some();
        let binary = AdapterBinary { bin: "codex".into(), config_key: "codex_bin".into(), path };
        assert_eq!(binary.installed(), found);
        let says = binary.refusal("the-id");
        assert_eq!(says.is_none(), found);
        let names = ["the-id is not", "`codex` was not found", "`codex_bin` key"];
        assert!(says.is_none_or(|s| names.iter().all(|n| s.contains(n))));
    }
    searched(3 + 3 + 2);
}
