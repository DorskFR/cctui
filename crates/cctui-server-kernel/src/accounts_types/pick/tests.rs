//! Every triple of account situations, in every order.

use super::*;
use cctui_proto::api::soft_limit::{
    KEY_SESSION, KEY_USD_5H, KEY_WEEKLY_ALL, SoftLimit, SoftLimits,
};
use chrono::Duration;
use serde_json::json;

const FABLE: &str = "weekly_model:fable";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_788_177_600, 0).unwrap()
}

/// One account's situation, with what the rule says about it: `Err` = out, `Ok(None)` = usable
/// but nothing to measure, `Ok(Some)` = usable at this rate, percent an hour.
struct Case {
    account: Candidate,
    want: Result<Option<f64>, &'static str>,
}

fn case(want: Result<Option<f64>, &'static str>, set: impl FnOnce(&mut Candidate)) -> Case {
    let mut account = Candidate {
        id: uuid::Uuid::nil(),
        name: String::new(),
        windows: Vec::new(),
        limits: SoftLimits::default(),
        usage_known: true,
        in_flight: 0,
        needs_reauth: false,
    };
    set(&mut account);
    Case { account, want }
}

fn used(key: &str, percent: f64, reset_minutes: Option<i64>) -> UsageWindow {
    UsageWindow {
        key: key.to_owned(),
        kind: String::new(),
        label: key.to_owned(),
        utilization: percent,
        amount_usd: None,
        resets_at: reset_minutes.map(|m| now() + Duration::minutes(m)),
        window_seconds: None,
        model_id: None,
        model_display_name: None,
    }
}

fn limit(key: &str, limit: SoftLimit) -> SoftLimits {
    SoftLimits { limits: [(key.to_owned(), limit)].into() }
}

/// Asked for an Opus model, so the Fable window counts for nobody.
fn situations() -> Vec<Case> {
    let hour = Some(60);
    let capped = || limit(KEY_SESSION, SoftLimit { cap_pct: Some(50), ..SoftLimit::default() });
    let paced =
        |cap| limit(KEY_WEEKLY_ALL, SoftLimit { pace_cap: Some(cap), ..SoftLimit::default() });
    vec![
        case(Err(REAUTH_REASON), |a| {
            a.needs_reauth = true;
            a.windows = vec![used(KEY_SESSION, 0.0, hour)];
        }),
        case(Err(REAUTH_REASON), |a| (a.needs_reauth, a.usage_known) = (true, false)),
        case(Ok(None), |a| a.usage_known = false),
        case(Ok(None), |a| (a.usage_known, a.in_flight) = (false, 2)),
        case(Ok(None), |a| a.windows = vec![used(FABLE, 100.0, hour)]),
        case(Ok(None), |a| {
            a.windows = vec![UsageWindow { amount_usd: Some(9.0), ..used(KEY_USD_5H, 0.0, hour) }];
        }),
        case(Err("session at 100%, resets in 30m"), |a| {
            a.windows = vec![used(KEY_SESSION, 100.0, Some(30))];
        }),
        case(Err("session at 100%, resets in 1h"), |a| {
            a.windows = vec![used(KEY_SESSION, 100.0, hour)];
        }),
        case(Err("session at 100%, resets in 59m"), |a| {
            a.windows = vec![used(KEY_SESSION, 100.0, Some(59))];
        }),
        case(Err("session at 100%"), |a| a.windows = vec![used(KEY_SESSION, 100.0, Some(0))]),
        case(Err("session at 100%, resets in 1m"), |a| {
            a.windows = vec![used(KEY_SESSION, 100.0, Some(1))];
        }),
        case(Err("weekly_all at 101%, resets in 2h"), |a| {
            a.windows = vec![used(KEY_SESSION, 1.0, hour), used(KEY_WEEKLY_ALL, 101.0, Some(61))];
        }),
        case(Err("session at 100%"), |a| a.windows = vec![used(KEY_SESSION, 100.0, None)]),
        case(Err("cctui soft limit: session window at 50% (cap 50%), resets in 60m"), |a| {
            (a.windows, a.limits) = (vec![used(KEY_SESSION, 50.0, hour)], capped());
        }),
        case(Ok(Some(51.0)), |a| {
            (a.windows, a.limits) = (vec![used(KEY_SESSION, 49.0, hour)], capped());
        }),
        case(Ok(Some(60.0)), |a| a.windows = vec![used(KEY_SESSION, 40.0, hour)]),
        // The same account with two sessions already on it.
        case(Ok(Some(20.0)), |a| {
            (a.windows, a.in_flight) = (vec![used(KEY_SESSION, 40.0, hour)], 2);
        }),
        // The tightest window decides, not the emptiest.
        case(Ok(Some(0.5)), |a| {
            a.windows = vec![used(KEY_SESSION, 0.0, hour), used(KEY_WEEKLY_ALL, 50.0, Some(6000))];
        }),
        // Half the week gone at 75 %: 1.5 times the even spend, under its own pace cap of 2.
        case(Ok(Some(25.0 / 84.0 / 1.5)), |a| {
            (a.windows, a.limits) = (vec![used(KEY_WEEKLY_ALL, 75.0, Some(84 * 60))], paced(2.0));
        }),
        case(Ok(Some(25.0 / 84.0)), |a| {
            a.windows = vec![used(KEY_WEEKLY_ALL, 75.0, Some(84 * 60))];
        }),
        // A reset that is due counts as a quarter of an hour, one that is unknown leaves the margin.
        case(Ok(Some(40.0)), |a| a.windows = vec![used(KEY_SESSION, 90.0, Some(-5))]),
        case(Ok(Some(10.0)), |a| a.windows = vec![used(KEY_SESSION, 90.0, None)]),
    ]
}

/// The most room an hour wins; without any measured account the least loaded one. Equals go by
/// name. Only when every account is out is the answer a refusal, and it names each. In order, the
/// first account that is not out wins. The order of the list changes nothing else.
#[test]
fn the_account_with_the_most_room_is_picked_from_any_three() {
    let model = Some("claude-opus-4-8");
    let names = ["a", "b", "c"];
    let n = situations().len();
    let mut cases = 0;
    for i in 0..n * n * n {
        let picked = [i % n, i / n % n, i / n / n];
        if !picked.is_sorted() {
            continue; // the orders below cover it
        }
        let mut list: Vec<Case> = Vec::new();
        for (name, at) in names.iter().zip(picked) {
            let mut one = situations().swap_remove(at);
            one.account.name = (*name).to_owned();
            list.push(one);
        }
        let best = list
            .iter()
            .filter_map(|c| Some((c.want.ok()??, c)))
            .reduce(|a, b| if b.0 > a.0 + 1e-9 { b } else { a });
        let idle = list.iter().filter(|c| c.want == Ok(None)).min_by_key(|c| c.account.in_flight);
        let reasons: Vec<_> =
            list.iter().filter_map(|c| Some((c.account.name.as_str(), c.want.err()?))).collect();

        let check = |got: &Pick, want: Option<(Option<f64>, &Case)>| match (got, want) {
            (Pick::Chosen { name, score, headroom_pct, .. }, Some((rate, case))) => {
                assert_eq!(*name, case.account.name);
                assert_eq!(score.is_some(), rate.is_some());
                let off = score.unwrap_or(0.0) - rate.unwrap_or(0.0);
                assert!(off.abs() < 1e-9, "{name}: {score:?} for {rate:?}");
                assert_eq!(headroom_pct.is_some(), rate.is_some());
            }
            (Pick::Exhausted(out), None) => {
                let mut out: Vec<_> =
                    out.iter().map(|b| (b.name.as_str(), b.reason.as_str())).collect();
                out.sort_unstable();
                assert_eq!(out, reasons);
            }
            (got, want) => panic!("{got:?} for {:?}", want.map(|(_, c)| &c.account.name)),
        };
        let accounts: Vec<_> = list.iter().map(|c| c.account.clone()).collect();
        let want = best.map(|(rate, c)| (Some(rate), c)).or_else(|| idle.map(|c| (None, c)));
        for turn in 0..3 {
            for back in [false, true] {
                cases += 1;
                let mut order = accounts.clone();
                order.rotate_left(turn);
                if back {
                    order.reverse();
                }
                check(&pick_account(&order, model, now()), want);
                let own = |a: &Candidate| list.iter().find(|c| c.account.name == a.name).unwrap();
                let first = order.iter().map(own).find(|c| c.want.is_ok());
                check(&pick_in_order(&order, model, now()), first.map(|c| (c.want.unwrap(), c)));
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[test]
fn the_window_that_decided_is_the_one_reported() {
    let mut a = situations().swap_remove(17).account;
    a.name = "a".into();
    let Pick::Chosen { headroom_pct, resets_at, .. } = pick_account(&[a.clone()], None, now())
    else {
        panic!("one usable account")
    };
    assert_eq!((headroom_pct, resets_at), (Some(50.0), Some(now() + Duration::minutes(6000))));
    a.windows.push(used(FABLE, 100.0, None));
    assert!(matches!(pick_account(&[a.clone()], None, now()), Pick::Exhausted(_)), "model unknown");
    assert!(matches!(pick_account(&[a], Some("claude-fable-5"), now()), Pick::Exhausted(_)));
    assert_eq!(pick_account(&[], None, now()), Pick::None);
    assert_eq!(pick_in_order(&[], None, now()), Pick::None);
}

/// Sixteen spawns before any usage moves, as in the incident the load rule was written for.
#[test]
fn a_wave_of_spawns_spreads_over_equal_accounts() {
    let mut pool: Vec<Candidate> = ["a", "b", "c", "d"]
        .map(|name| {
            let mut a = situations().swap_remove(15).account;
            a.name = name.to_owned();
            a
        })
        .into();
    for _ in 0..16 {
        let Pick::Chosen { name, .. } = pick_account(&pool, None, now()) else { panic!("room") };
        pool.iter_mut().find(|a| a.name == name).unwrap().in_flight += 1;
    }
    assert!(pool.iter().all(|a| a.in_flight == 4), "{pool:?}");
}

/// An account with a catalog serves what the catalog lists, by id or label, directly or through
/// its alias map, and nothing when no model is named. One without a catalog, or billed by use,
/// serves everything.
#[test]
fn a_catalog_closes_an_account_to_other_models() {
    use crate::accounts_types::Family;
    let catalog =
        json!([{ "model": "qwen-3", "label": "Qwen" }, { "model": "glm" }, { "label": 7 }]);
    let aliases = json!({ "opus": " qwen-3 ", "sonnet": "gone", "haiku": " ", "glm": 3 });
    let served = ["qwen-3", " Qwen ", "glm", "opus"];
    let models = [
        None,
        Some(""),
        Some(" "),
        Some("qwen-3"),
        Some(" Qwen "),
        Some("glm"),
        Some("opus"),
        Some("sonnet"),
        Some("haiku"),
        Some("qwen"),
        Some("7"),
    ];
    for family in [Family::Anthropic, Family::Openai, Family::Fireworks, Family::Google] {
        for list in
            [None, Some(json!(null)), Some(json!([])), Some(json!({})), Some(catalog.clone())]
        {
            let closed = !family.is_metered() && list.as_ref() == Some(&catalog);
            for alias in [None, Some(&aliases)] {
                for model in models {
                    let listed = model
                        .is_some_and(|m| served.contains(&m) && (m != "opus" || alias.is_some()));
                    let got = serves_model(family, list.as_ref(), alias, model);
                    assert_eq!(got, !closed || listed, "{family:?} {list:?} {model:?}");
                }
            }
        }
    }
}
