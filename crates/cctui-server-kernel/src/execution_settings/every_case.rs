//! Every stored spelling of the settings that cost money or hide secrets, right and wrong.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The session's own tier counts, else the account's, else the standard one, never codex's dearer
/// default: only `default` and `fast` are tiers, in any case and padding. Every pair of the two.
#[test]
fn the_fast_tier_is_only_used_when_asked_for() {
    let tiers = [
        (None, None),
        (Some(""), None),
        (Some("priority"), None),
        (Some("fast er"), None),
        (Some("fast"), Some("fast")),
        (Some(" FAST\n"), Some("fast")),
        (Some("default"), Some("default")),
        (Some("Default "), Some("default")),
    ];
    let mut cases = 0;
    for (raw, tier) in tiers {
        assert_eq!(normalize_service_tier(raw).as_deref(), tier);
        for (stored, account) in tiers {
            cases += 1;
            let settings = stored.map(|s| json!({"other": 1, "service_tier": s}));
            assert_eq!(service_tier_from_settings(settings.as_ref()).as_deref(), account);
            let want = tier.or(account).unwrap_or("default");
            assert_eq!(resolve_service_tier(raw, settings.as_ref()), want);
            let mut served = settings.clone().unwrap_or_else(|| json!({}));
            served["service_tier"] = json!(account.unwrap_or("default"));
            assert_eq!(overlay_service_tier(settings), Some(served));
        }
    }
    for wrong in [json!(null), json!({}), json!({"service_tier": 1}), json!(["fast"])] {
        cases += 1;
        assert_eq!(resolve_service_tier(None, Some(&wrong)), "default", "{wrong}");
    }
    for (adapter, takes) in [
        ("codex", true),
        ("codex-app-server", true),
        ("claude-code", false),
        ("opencode", false),
        ("codexx", false),
        ("", false),
    ] {
        assert_eq!(adapter_takes_service_tier(adapter), takes, "{adapter:?}");
    }
    for (mode, token) in [
        (None, "claude-daemon"),
        (Some("bg"), "claude-daemon"),
        (Some("sdk"), "sdk"),
        (Some("oneshot"), "oneshot"),
        (Some(""), "claude-daemon"),
        (Some("SDK"), "claude-daemon"),
    ] {
        assert_eq!(harness_mode_to_adapter_token(mode), token, "{mode:?}");
    }
    searched(cases + 12);
}

/// Secrets are scrubbed unless that is switched off; the other two places only when switched on,
/// and never without the first. Anything but a boolean is the default, and cleaning the stored
/// settings writes that down without changing what they mean. Every mix of the three.
#[test]
fn scrubbing_is_on_until_switched_off() {
    let values =
        [None, Some(json!(null)), Some(json!(true)), Some(json!(false)), Some(json!("no"))];
    let keys = ["secretScrubEnabled", "secretScrubOutbound", "secretScrubLocalTranscripts"];
    let mut cases = 0;
    for code in 0..125 {
        cases += 1;
        let chosen = [code % 5, code / 5 % 5, code / 25].map(|i: usize| values[i].clone());
        let mut stored = json!({"other": "kept"});
        let mut cleaned = stored.clone();
        for ((key, value), default) in keys.iter().zip(&chosen).zip([true, false, false]) {
            if let Some(value) = value {
                stored[key] = value.clone();
                cleaned[key] = json!(value.as_bool().unwrap_or(default));
            }
        }
        let [on, outbound, local] = chosen;
        let on = on != Some(json!(false));
        for round in 0..2 {
            let got = secret_scrub_of(&stored);
            assert_eq!(got.enabled, on, "{round}: {stored}");
            assert_eq!(got.local_transcripts, on && local == Some(json!(true)), "{stored}");
            assert_eq!(secret_scrub_outbound_of(&stored), on && outbound == Some(json!(true)));
            clamp_secret_scrub(&mut stored).unwrap();
            assert_eq!(stored, cleaned);
        }
    }
    for mut odd in [json!(null), json!([1])] {
        clamp_secret_scrub(&mut odd).unwrap();
        assert!(secret_scrub_of(&odd).enabled && !secret_scrub_outbound_of(&odd));
    }
    searched(cases + 2);
}

/// Of a user's patterns the ones with a regex stay, trimmed and once each, in order, on unless
/// `enabled` is false, and on if a second one with its regex is; one that does not compile or is too
/// long refuses the list. Stored already, it is skipped and the others still scrub. Every list of
/// up to 3 of these.
#[test]
fn a_scrub_pattern_is_kept_whole_or_refused() {
    // What is written, and what stays: name, regex, on. `Err` refuses.
    let long = "x".repeat(401);
    let entries = [
        (json!({"name": " n ", "regex": " a+ ", "enabled": true}), Ok(Some(("n", "a+", true)))),
        (json!({"name": "off", "regex": "a+", "enabled": false}), Ok(Some(("off", "a+", false)))),
        (json!({"regex": "a+"}), Ok(Some(("custom", "a+", true)))),
        (json!({"name": " ", "regex": "b", "enabled": false}), Ok(Some(("custom", "b", false)))),
        (json!({"name": 7, "regex": "c", "enabled": "no"}), Ok(Some(("custom", "c", true)))),
        (json!({"name": "blank", "regex": " "}), Ok(None)),
        (json!({"name": "none"}), Ok(None)),
        (json!("d"), Ok(None)),
        (json!({"name": "bad", "regex": "("}), Err("(")),
        (json!({"name": "long", "regex": long}), Err(long.as_str())),
    ];
    let mut cases = 0;
    let n = entries.len();
    for (length, codes) in [(0, 1), (1, n), (2, n * n), (3, n * n * n)] {
        for code in 0..codes {
            cases += 1;
            let list: Vec<_> = [code % n, code / n % n, code / n / n][..length]
                .iter()
                .map(|i| &entries[*i])
                .collect();
            let raw = Value::Array(list.iter().map(|(entry, _)| entry.clone()).collect());
            let mut data = json!({"secretScrubPatterns": raw});
            let got = normalize_scrub_patterns(Some(&raw));
            let mut kept: Vec<_> =
                list.iter().filter_map(|(_, kept)| kept.ok().flatten()).collect();
            for i in (1..kept.len()).rev() {
                if let Some(first) = kept[..i].iter().position(|k| k.1 == kept[i].1) {
                    kept[first].2 |= kept[i].2;
                    kept.remove(i);
                }
            }
            let used: Vec<_> =
                secret_scrub_of(&data).patterns.into_iter().map(|p| (p.name, p.regex)).collect();
            let on = kept.iter().filter(|k| k.2).map(|k| (k.0.to_owned(), k.1.to_owned()));
            assert_eq!(used, on.collect::<Vec<_>>(), "{raw}");
            if let Some(bad) = list.iter().find_map(|(_, kept)| kept.err()) {
                assert!(got.unwrap_err().contains(bad), "the message names it: {raw}");
                assert!(clamp_secret_scrub(&mut data).is_err(), "{raw}");
                continue;
            }
            let want: Vec<_> = kept
                .iter()
                .map(|(name, regex, on)| json!({"name": name, "regex": regex, "enabled": on}))
                .collect();
            assert_eq!(got.unwrap(), want, "{raw}");
            clamp_secret_scrub(&mut data).unwrap();
            assert_eq!(
                data.get("secretScrubPatterns"),
                (!want.is_empty()).then(|| json!(want)).as_ref()
            );
        }
    }
    for no_list in [None, Some(json!(null)), Some(json!({"regex": "a"}))] {
        assert_eq!(normalize_scrub_patterns(no_list.as_ref()), Ok(vec![]));
    }
    searched(cases + 3);
}

/// At most 100 patterns, names of 60 characters; a regex over 400 is refused, never cut. A
/// settings write is seen by whoever loaded that user's settings before it, by nobody else.
#[test]
fn limits_and_reloads() {
    let size = |raw: &Value| normalize_scrub_patterns(Some(raw)).unwrap();
    for n in [99, 100, 101] {
        let many = (0..n).map(|i| json!({"regex": format!("r{i}")})).collect();
        assert_eq!(size(&Value::Array(many)).len(), n.min(100));
        let long = json!([{"name": "é".repeat(n - 40), "regex": "é".repeat(n + 300)}]);
        assert_eq!(normalize_scrub_patterns(Some(&long)).is_ok(), n <= 100);
        if n > 100 {
            continue;
        }
        let kept = size(&long);
        assert_eq!(kept[0]["name"], json!("é".repeat((n - 40).min(60))));
        assert_eq!(kept[0]["regex"], json!("é".repeat(n + 300)));
    }
    let [user, other] = [1, 2].map(uuid::Uuid::from_u128);
    let before = scrub_settings_clock();
    assert!(!scrub_settings_written_since(user, before));
    note_scrub_settings_written(user);
    let after = scrub_settings_clock();
    assert!(scrub_settings_written_since(user, before));
    assert!(!scrub_settings_written_since(user, after));
    assert!(!scrub_settings_written_since(other, before));
    note_scrub_settings_written(user);
    assert!(scrub_settings_written_since(user, after));
    searched(11);
}

fn used(patterns: &Value) -> Vec<String> {
    let data = json!({"secretScrubPatterns": patterns});
    secret_scrub_of(&data).patterns.into_iter().map(|p| p.regex).collect()
}

/// A stored pattern that no longer compiles leaves the others working.
#[test]
fn one_broken_pattern_stops_no_other() {
    assert_eq!(used(&json!([{"regex": "a"}, {"regex": "("}, {"regex": "b"}])), ["a", "b"]);
}

/// The same pattern off and on is on, in either order.
#[test]
fn on_wins_over_off() {
    let (off, on) = (json!({"regex": "a", "enabled": false}), json!({"regex": "a"}));
    assert_eq!(used(&json!([off, on])), ["a"]);
    assert_eq!(used(&json!([on, off])), ["a"]);
}
