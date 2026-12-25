//! Every case of the soft limits, inside the stated bounds. The expected answers are written from
//! the rule in each test's comment, not from the code.

use super::*;
use chrono::Duration;
use serde_json::{Value, json};

const HOUR: i64 = 3600;
const FABLE: &str = "weekly_model:fable";
const MODELS: [Option<&str>; 4] =
    [None, Some("fable"), Some("claude-fable-5"), Some("claude-opus-4-8-1m")];
/// Both sides of every edge a reset can cross: unknown, past, now, and a 10 minute bypass.
const RESETS: [Option<i64>; 9] = [
    None,
    Some(-60),
    Some(0),
    Some(1),
    Some(599),
    Some(600),
    Some(601),
    Some(4 * HOUR),
    Some(6 * 24 * HOUR),
];
const BYPASSES: [Option<i32>; 4] = [None, Some(-5), Some(0), Some(10)];

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_781_870_400, 0).unwrap()
}

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn window(key: &str, used: f64, reset_in: Option<i64>) -> UsageWindow {
    let resets_at = reset_in.map(|s| now() + Duration::seconds(s));
    if is_usd_key(key) {
        return usd_window(key, used, resets_at);
    }
    UsageWindow {
        utilization: used,
        amount_usd: None,
        label: key.to_owned(),
        ..usd_window(key, 0.0, resets_at)
    }
}

fn caps(pairs: &[(&str, SoftLimit)]) -> SoftLimits {
    SoftLimits { limits: pairs.iter().map(|(k, l)| ((*k).to_owned(), *l)).collect() }
}

/// A window's use and reset, if it was reported, and its limit, if it has one.
type Situation = (Option<(f64, Option<i64>)>, Option<SoftLimit>);

fn blocked(d: Decision) -> Option<(i64, String, String)> {
    match d {
        Decision::Allow => None,
        Decision::Block { retry_after_secs, reason, key } => Some((retry_after_secs, key, reason)),
    }
}

/// One window is refused exactly when its own cap is reached (dollars against `cap_usd`, percent
/// against `cap_pct`), it applies to the model, and its reset is not within the bypass. The wait
/// is the time to the reset, at least a second, an hour when there is none.
#[test]
fn a_window_is_refused_at_its_cap_and_only_there() {
    let mut cases = 0;
    let applies =
        |key: &str, m: Option<&str>| key != FABLE || m.is_none_or(|m| m.contains("fable"));
    for key in [KEY_SESSION, KEY_WEEKLY_ALL, FABLE, KEY_USD_5H, KEY_SESSION_USD] {
        for used in [0.0, 49.99, 50.0, 50.01, 120.0] {
            for (pct, usd) in
                [(None, None), (Some(50), None), (None, Some(50.0)), (Some(0), Some(50.0))]
            {
                let limit = SoftLimit { cap_pct: pct, cap_usd: usd, ..SoftLimit::default() };
                for reset in RESETS {
                    for bypass in BYPASSES {
                        for model in MODELS {
                            cases += 1;
                            let c = caps(&[(key, SoftLimit { bypass_minutes: bypass, ..limit })]);
                            let got =
                                evaluate_soft_limit(&[window(key, used, reset)], &c, model, now());
                            let dollars = is_usd_key(key);
                            let spent = match (dollars, pct, usd) {
                                (true, _, Some(cap)) => used >= cap,
                                // A dollar window shows 0 %.
                                (true, Some(cap), None) => cap <= 0,
                                (false, Some(cap), _) => used >= f64::from(cap),
                                _ => false,
                            };
                            let about_to_reset =
                                bypass == Some(10) && matches!(reset, Some(1..=600));
                            let want = (spent && applies(key, model) && !about_to_reset)
                                .then(|| (reset.map_or(HOUR, |s| s.max(1)), key.to_owned()));
                            assert_eq!(
                                blocked(got).map(|(secs, key, _)| (secs, key)),
                                want,
                                "{key} used {used} {limit:?} reset {reset:?} bypass {bypass:?} {model:?}"
                            );
                        }
                    }
                }
            }
        }
    }
    searched(cases);
}

/// A pace refusal needs a known length and reset, at least a tenth of the window gone, and more
/// than `pace_cap` times the even spend. After the wait it is over, a second earlier it is not
/// (unless the wait was cut to 30 s or 900 s).
#[test]
fn a_window_burning_too_fast_is_refused_until_the_even_spend_catches_up() {
    let mut cases = 0;
    for (key, hours) in [(KEY_SESSION, 5), (KEY_WEEKLY_ALL, 168), (FABLE, 168), (KEY_USD_5H, 5)] {
        let total = hours * HOUR;
        for tenths_of_a_percent in [0, 99, 100, 101, 200, 500, 900, 999, 1000] {
            let gone = total * tenths_of_a_percent / 1000;
            for used in [0.0, 14.9, 15.1, 20.0, 30.3, 31.0, 75.5, 100.0, 180.0] {
                for cap in [0.5_f32, 1.0, 1.5, 0.0, f32::NAN, f32::INFINITY] {
                    for model in MODELS {
                        cases += 1;
                        let limit = SoftLimit { pace_cap: Some(cap), ..SoftLimit::default() };
                        let c = caps(&[(key, limit)]);
                        let w = [window(key, used, Some(total - gone))];
                        let at = |later| {
                            let d = evaluate_soft_limit(
                                &w,
                                &c,
                                model,
                                now() + Duration::seconds(later),
                            );
                            blocked(d)
                        };
                        let even = gone as f64 / total as f64 * 100.0;
                        let applies = key != FABLE || model.is_none_or(|m| m.contains("fable"));
                        let want = key != KEY_USD_5H
                            && applies
                            && cap.is_finite()
                            && cap > 0.0
                            && tenths_of_a_percent >= 100
                            && used / even > f64::from(cap);
                        let ctx = format!("{key} {used}% at {even}% even, cap {cap} {model:?}");
                        let Some((secs, blamed, _)) = at(0) else {
                            assert!(!want, "{ctx}");
                            continue;
                        };
                        assert!(want, "{ctx}");
                        assert_eq!(blamed, format!("pace:{key}"));
                        assert!((30..=900).contains(&secs), "{ctx}: {secs}");
                        if (31..900).contains(&secs) && gone + secs < total {
                            assert_eq!(at(secs + 1), None, "{ctx}: over after {secs} s");
                            assert!(at(secs - 2).is_some(), "{ctx}: not before {secs} s");
                        }
                    }
                }
            }
        }
    }
    for reset in RESETS {
        for bypass in BYPASSES {
            cases += 1;
            let limit =
                SoftLimit { pace_cap: Some(1.5), bypass_minutes: bypass, ..SoftLimit::default() };
            let got = evaluate_soft_limit(
                &[window(KEY_SESSION, 200.0, reset)],
                &caps(&[(KEY_SESSION, limit)]),
                None,
                now(),
            );
            let bypassed = bypass == Some(10) && matches!(reset, Some(1..=600));
            // Six days left of five hours: the window has not begun.
            let begun = reset.is_some_and(|s| s <= 4 * HOUR);
            assert_eq!(got != Decision::Allow, begun && !bypassed, "{reset:?} {bypass:?}");
        }
    }
    searched(cases);
}

/// Several windows: each is judged alone. A reached cap goes before a pace; among caps the
/// shortest wait answers, among paces the longest. A block recorded for a window is lifted exactly
/// when that window alone would pass, whatever the others do; the session's own budget never is.
#[test]
fn windows_are_judged_alone_and_combined_in_one_order() {
    let limit = |pct, pace| SoftLimit { cap_pct: pct, pace_cap: pace, ..SoftLimit::default() };
    let mut options = vec![(None, None)];
    for used in [10.0, 60.0, 90.0] {
        for reset in [None, Some(4 * HOUR)] {
            for l in [limit(Some(50), None), limit(None, Some(1.5)), limit(Some(80), Some(1.1))] {
                options.push((Some((used, reset)), Some(l)));
            }
        }
    }
    options.push((None, Some(limit(Some(0), Some(0.1)))));
    options.push((Some((100.0, None)), None));
    let keys = [KEY_SESSION, KEY_WEEKLY_ALL, FABLE];
    let judge = |picked: &[(&str, &Situation)]| {
        let windows: Vec<_> =
            picked.iter().filter_map(|(k, o)| o.0.map(|(u, r)| window(k, u, r))).collect();
        let c = caps(&picked.iter().filter_map(|(k, o)| Some((*k, o.1?))).collect::<Vec<_>>());
        (blocked(evaluate_soft_limit(&windows, &c, None, now())), windows, c)
    };
    let alone: Vec<Vec<_>> =
        keys.iter().map(|k| options.iter().map(|o| judge(&[(k, o)]).0).collect()).collect();
    let mut cases = 0;
    for (a, oa) in options.iter().enumerate() {
        for (b, ob) in options.iter().enumerate() {
            for (c, oc) in options.iter().enumerate() {
                cases += 1;
                let (got, windows, limits) = judge(&[(keys[0], oa), (keys[1], ob), (keys[2], oc)]);
                let single = [&alone[0][a], &alone[1][b], &alone[2][c]];
                let (paces, levels): (Vec<_>, Vec<_>) = single
                    .iter()
                    .filter_map(|s| s.as_ref())
                    .partition(|s| s.1.starts_with("pace:"));
                let want =
                    levels.iter().map(|s| s.0).min().or_else(|| paces.iter().map(|s| s.0).max());
                assert_eq!(got.as_ref().map(|g| g.0), want, "{oa:?} {ob:?} {oc:?}");
                if let Some(got) = got {
                    assert!(single.contains(&&Some(got)), "the answer is one window's own");
                }
                for (key, own) in keys.iter().zip(single) {
                    let lifted = |k: &str| block_lifted_by(k, &windows, &limits, now());
                    assert_eq!(lifted(key), own.is_none(), "{key}");
                    assert_eq!(lifted(&format!("pace:{key}")), own.is_none(), "{key}");
                    assert!(!lifted(&format!("session_scope:{key}")));
                }
            }
        }
    }
    searched(cases);
}

/// What a person reads in a refusal.
#[test]
fn a_refusal_says_window_use_cap_and_reset() {
    let secs = [None, Some(1), Some(60), Some(61), Some(41 * 60)];
    let ends = ["", ", resets in 1m", ", resets in 1m", ", resets in 2m", ", resets in 41m"];
    for (reset, end) in secs.into_iter().zip(ends) {
        let pct = caps(&[(KEY_SESSION, SoftLimit { cap_pct: Some(80), ..SoftLimit::default() })]);
        let got = evaluate_soft_limit(&[window(KEY_SESSION, 85.6, reset)], &pct, None, now());
        assert_eq!(
            blocked(got).unwrap().2,
            format!("cctui soft limit: session window at 86% (cap 80%){end}")
        );
        let usd = caps(&[(KEY_USD_5H, SoftLimit { cap_usd: Some(1.0), ..SoftLimit::default() })]);
        let got = evaluate_soft_limit(&[window(KEY_USD_5H, 1.25, reset)], &usd, None, now());
        assert_eq!(
            blocked(got).unwrap().2,
            format!("cctui soft limit: 5h spend at $1.25 (cap $1.00){end}")
        );
    }
    let pace = caps(&[(KEY_SESSION, SoftLimit { pace_cap: Some(1.5), ..SoftLimit::default() })]);
    let got = evaluate_soft_limit(&[window(KEY_SESSION, 60.0, Some(4 * HOUR))], &pace, None, now());
    assert_eq!(
        blocked(got).unwrap().2,
        "cctui pace limit: session window at 60% with 20% expected by now (3.0x, cap 1.5x)"
    );
}

/// A length the upstream reports counts, not the usual one of the key it is filed under.
#[test]
fn a_thirty_day_window_is_paced_over_thirty_days() {
    const DAY: i64 = 24 * HOUR;
    let limits =
        caps(&[(KEY_WEEKLY_ALL, SoftLimit { pace_cap: Some(1.5), ..SoftLimit::default() })]);
    let on_day = |day: i64, used: f64| {
        let resets_at = (now() + Duration::seconds((30 - day) * DAY)).to_rfc3339();
        normalize_usage_windows(&json!({
            "five_hour": { "utilization": used, "resets_at": resets_at, "window_seconds": 30 * DAY },
        }))
    };
    let pace = |windows: &[UsageWindow]| {
        crate::api::pace::for_window(now(), &windows[0], None).unwrap().expected_pct
    };
    let calm = on_day(24, 60.0);
    assert!((pace(&calm) - 80.0).abs() < 1e-9);
    assert_eq!(evaluate_soft_limit(&calm, &limits, None, now()), Decision::Allow);
    let hasty = on_day(15, 90.0);
    assert!((pace(&hasty) - 50.0).abs() < 1e-9);
    let refused = blocked(evaluate_soft_limit(&hasty, &limits, None, now())).unwrap();
    assert!(refused.2.contains("50% expected by now (1.8x"), "{}", refused.2);
}

/// Every string up to four characters over the kinds a name can hold: the slug has only
/// `[a-z0-9._-]`, no dash at either end, does not change when slugged again, and differs from the
/// name only where a run of other characters became one dash.
#[test]
fn a_slug_is_plain_stable_and_keeps_every_plain_character() {
    let alphabet = ['a', 'Z', '7', '.', '_', '-', ' ', '<', 'é'];
    let mut names = vec![String::new()];
    let mut from = 0;
    for _ in 0..4 {
        let to = names.len();
        for i in from..to {
            for c in alphabet {
                names.push(format!("{}{c}", names[i]));
            }
        }
        from = to;
    }
    for name in &names {
        let got = slug(name);
        let words: Vec<_> =
            name.split([' ', '<', 'é']).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
        assert_eq!(got, words.join("-").trim_matches('-'), "{name:?}");
        assert_eq!(slug(&got), got, "{name:?}");
        let key = canonicalize_key(&format!(" weekly_model:{name} "));
        assert_eq!(key, (!got.is_empty()).then(|| format!("weekly_model:{got}")), "{name:?}");
        assert!(name.is_empty() || canonicalize_key(name).is_none(), "{name:?} is no window");
    }
    searched(names.len());
}

#[test]
fn every_window_key_is_known_and_paired_with_its_label() {
    let usd = [
        (KEY_SESSION_USD, "Session spend"),
        (KEY_USD_5H, "5h spend"),
        (KEY_USD_7D, "7d spend"),
        (KEY_USD_MONTHLY, "Monthly spend"),
    ];
    for (key, label) in usd {
        assert!(is_usd_key(key) && usd_label(key) == label);
        assert_eq!(canonicalize_key(&format!(" {key} ")).as_deref(), Some(key));
    }
    for key in [KEY_SESSION, KEY_WEEKLY_ALL] {
        assert!(!is_usd_key(key) && !is_model_scoped_key(key));
        assert_eq!(canonicalize_key(key).as_deref(), Some(key));
    }
    assert!(is_model_scoped_key(FABLE) && !is_usd_key(FABLE));
    let w = |key| window(key, 1.0, None);
    for unnamed in ["", " ", "<>"] {
        assert!(window_applies(&w(FABLE), Some(unnamed)), "no usable model name: count it");
    }
    assert!(window_applies(&w("weekly_model:"), Some("opus")));
}

/// A stored limit comes back as it was written; a field that makes no sense is dropped alone, an
/// entry without a usable field or key is dropped alone.
#[test]
fn stored_limits_come_back_as_written() {
    let mut cases = 0;
    let fields: [(&str, [(Value, bool); 5]); 4] = [
        (
            "cap_pct",
            [
                (json!(null), false),
                (json!(0), true),
                (json!(100), true),
                (json!(-1), true),
                (json!("9"), false),
            ],
        ),
        (
            "cap_usd",
            [
                (json!(null), false),
                (json!(0), true),
                (json!(2.5), true),
                (json!(-1), false),
                (json!("9"), false),
            ],
        ),
        (
            "bypass_minutes",
            [
                (json!(null), false),
                (json!(0), true),
                (json!(10), true),
                (json!(-1), true),
                (json!("9"), false),
            ],
        ),
        (
            "pace_cap",
            [
                (json!(null), false),
                (json!(0), false),
                (json!(1.5), true),
                (json!(-1), false),
                (json!("9"), false),
            ],
        ),
    ];
    for n in 0..5_usize.pow(4) {
        let mut entry = json!({});
        let mut kept = json!({});
        for (i, (name, values)) in fields.iter().enumerate() {
            let (value, ok) = &values[n / 5_usize.pow(i as u32) % 5];
            entry[name] = value.clone();
            if *ok {
                kept[name] = value.clone();
            }
        }
        let blob = json!({ "session": entry, "weekly_model:Fable 2.0": { "cap_pct": 7 }, "<bad>": entry, "usd_7d": 3 });
        let got = SoftLimits::from_json(Some(&blob));
        let text = |v: Option<&Value>| v.and_then(Value::as_f64);
        let back = serde_json::to_value(&got).unwrap();
        for (name, _) in &fields {
            assert_eq!(text(back["session"].get(name)), text(kept.get(name)), "{entry}");
        }
        assert_eq!(got.limits.contains_key("session"), kept != json!({}), "{entry}");
        assert_eq!(got.limits["weekly_model:fable-2.0"].cap_pct, Some(7));
        assert_eq!(got.limits.len(), 1 + usize::from(kept != json!({})));
        assert_eq!(SoftLimits::from_json(Some(&back)), got);
        let alone = SoftLimits::from_json(Some(&json!({ "session": entry })));
        let caps = ["cap_pct", "cap_usd", "pace_cap"].iter().any(|c| kept.get(c).is_some());
        assert_eq!(alone.is_unset(), !caps, "a bypass alone limits nothing: {entry}");
        cases += 1;
    }
    for nothing in [None, Some(json!(null)), Some(json!([1])), Some(json!({}))] {
        assert_eq!(SoftLimits::from_json(nothing.as_ref()), SoftLimits::default());
    }
    searched(cases);
}

/// Every entry shape the `limits` list can carry, alone and between two good ones: it yields its
/// own window or nothing, and never touches its neighbours.
#[test]
fn a_bad_limit_entry_costs_only_itself() {
    let mut cases = 0;
    let reset = "2026-06-26T00:00:00Z";
    for percent in [
        json!({ "percent": 40 }),
        json!({ "utilization": 40.0 }),
        json!({}),
        json!({ "percent": "40" }),
    ] {
        let readable = percent.get("utilization").is_some() || percent["percent"].is_number();
        for kind in
            [None, Some("session"), Some("weekly_all"), Some("weekly_scoped"), Some("daily_scoped")]
        {
            for id in [None, Some(""), Some("claude-opus-4-8"), Some("//")] {
                for name in [None, Some(""), Some("Opus 4.8"), Some("<b>\n")] {
                    for at in [None, Some(reset), Some("soon")] {
                        cases += 1;
                        let mut e = percent.clone();
                        e["scope"] = json!({ "model": { "id": id, "display_name": name } });
                        if let Some(k) = kind {
                            e["kind"] = json!(k);
                        }
                        e["resets_at"] = json!(at);
                        let clean = name
                            .map(|n| if n == "<b>\n" { "b" } else { n })
                            .filter(|n| !n.is_empty());
                        let key = match (kind, id, clean) {
                            _ if !readable => None,
                            (Some(k @ ("session" | "weekly_all")), ..) => Some(k.to_owned()),
                            (_, Some("claude-opus-4-8"), _) => {
                                Some("weekly_model:claude-opus-4-8".to_owned())
                            }
                            (_, None | Some(""), Some(n)) => {
                                Some(format!("weekly_model:{}", n.to_lowercase().replace(' ', "-")))
                            }
                            _ => None,
                        };
                        let first = json!({ "kind": "session", "percent": 1 });
                        let last = json!({ "kind": "weekly_all", "percent": 2 });
                        let alone = normalize_usage_windows(&json!({ "limits": [e] }));
                        assert_eq!(alone.first().map(|w| w.key.clone()), key, "{e}");
                        let among =
                            normalize_usage_windows(&json!({ "limits": [first, null, e, last] }));
                        assert_eq!(among[1..among.len() - 1], alone[..], "{e}");
                        let Some(w) = alone.first() else { continue };
                        assert!((w.utilization - 40.0).abs() < 1e-9 && w.amount_usd.is_none());
                        assert_eq!(
                            w.resets_at.map(|t| t.timestamp()),
                            (at == Some(reset)).then_some(1_782_432_000)
                        );
                        assert!(!w.label.contains(['<', '>', '\n']) && !w.label.is_empty());
                        let (label, model) = match kind {
                            Some("session") => ("5h".to_owned(), None),
                            Some("weekly_all") => ("Weekly (all models)".to_owned(), None),
                            _ => (
                                format!("Weekly {}", clean.unwrap_or("claude-opus-4-8")),
                                id.filter(|i| !i.is_empty()),
                            ),
                        };
                        assert_eq!((w.label.clone(), w.model_id.as_deref()), (label, model), "{e}");
                        assert_eq!(w.kind, kind.unwrap_or("weekly_scoped"));
                    }
                }
            }
        }
    }
    searched(cases);
}

/// The fixed-field shape: every presence of the four percent slots and the four dollar blocks,
/// with every length the first slot can report. A slot's length names it, the first of two with
/// the same name wins, a broken block costs only itself.
#[test]
fn fixed_fields_become_the_windows_they_describe() {
    let mut cases = 0;
    let lengths = [
        (None, "session", "5h"),
        (Some(-1), "session", "5h"),
        (Some(0), "session", "5h"),
        (Some(1), "session", "1h"),
        (Some(3 * HOUR), "session", "3h"),
        (Some(86_399), "session", "24h"),
        (Some(86_400), "weekly_all", "1d (all models)"),
        (Some(604_800), "weekly_all", "Weekly (all models)"),
        (Some(30 * 86_400), "weekly_all", "30d (all models)"),
    ];
    let usd = [KEY_SESSION_USD, KEY_USD_5H, KEY_USD_7D, KEY_USD_MONTHLY];
    let slots = ["five_hour", "seven_day", "seven_day_opus", "seven_day_sonnet"];
    for present in 0..256_u32 {
        for (secs, first_key, first_label) in lengths {
            cases += 1;
            let mut usage = json!({ "plan": "max" });
            let mut want: Vec<(String, String)> = Vec::new();
            let mut add = |k: &str, l: &str| {
                if want.iter().all(|(seen, _)| seen != k) {
                    want.push((k.to_owned(), l.to_owned()));
                }
            };
            let named = [
                (first_key, first_label),
                ("weekly_all", "Weekly (all models)"),
                ("weekly_model:opus", "Weekly Opus"),
                ("weekly_model:sonnet", "Weekly Sonnet"),
            ];
            for (i, slot) in slots.iter().enumerate() {
                if present & (1 << i) == 0 {
                    usage[slot] = json!({ "utilization": null });
                    continue;
                }
                usage[slot] = json!({ "utilization": i + 1, "resets_at": "2026-06-26T00:00:00Z" });
                add(named[i].0, named[i].1);
            }
            if let Some(secs) = secs {
                usage["five_hour"]["window_seconds"] = json!(secs);
            }
            for (i, key) in usd.iter().enumerate() {
                if present & (16 << i) == 0 {
                    usage[key] = json!({ "resets_at": null });
                    continue;
                }
                usage[key] = json!({ "amount_usd": 1.5, "resets_at": "2026-06-26T00:00:00Z" });
                add(key, usd_label(key));
            }
            let got = normalize_usage_windows(&usage);
            let seen: Vec<_> = got.iter().map(|w| (w.key.clone(), w.label.clone())).collect();
            assert_eq!(seen, want, "{usage}");
            for w in &got {
                assert!(w.resets_at.is_some());
                assert_eq!(w.amount_usd, is_usd_key(&w.key).then_some(1.5));
                assert_eq!(
                    w.kind,
                    if is_usd_key(&w.key) {
                        "usd"
                    } else if is_model_scoped_key(&w.key) {
                        "weekly_scoped"
                    } else {
                        w.key.as_str()
                    }
                );
                assert_eq!(w.model_id.as_deref(), w.key.strip_prefix(WEEKLY_MODEL_PREFIX));
            }
            if present & 1 != 0 {
                assert!((got[0].utilization - 1.0).abs() < 1e-9, "the first slot wins");
            }
        }
    }
    searched(cases);
}
