//! Every pair of member situations, and every small pool run forward for a week.

use super::*;

/// Ten minute steps in an hour and in the week looked ahead.
const HOUR: i64 = 6;
const WEEK: i64 = 168 * HOUR;

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_788_177_600, 0).unwrap()
}

fn at(step: i64) -> DateTime<Utc> {
    now() + Duration::minutes(10 * step)
}

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn gauge(members: &[MemberWindow]) -> PoolUsageWindow {
    let id = WindowIdentity {
        key: "k".to_owned(),
        kind: "weekly".to_owned(),
        label: "7d".to_owned(),
        model_display_name: Some("m".to_owned()),
    };
    aggregate_window(id, members, now())
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// The level is the use weighted by plan size, the budget is an even spend weighted alike over the
/// members with a reset, the ratio is their use over it, withheld below one point. Every pool of
/// up to 2 members, without the history a projection needs.
#[test]
fn a_gauge_weighs_each_member_by_its_plan() {
    let week = Some(Duration::days(7));
    // Reset, length, and the even spend by now.
    let windows = [
        (None, week, None),
        (Some(at(84 * HOUR)), None, None),
        (Some(at(-HOUR)), week, Some(100.0)),
        (Some(at(84 * HOUR)), week, Some(50.0)),
        (Some(at(WEEK)), week, Some(0.0)),
    ];
    let mut each = Vec::new();
    for (resets_at, duration, even) in windows {
        for utilization in [0.0, 40.0, 110.0] {
            for weight in [1.0, 4.0, 0.02] {
                for previous in [None, Some(Sample { at: now(), utilization: 0.0 })] {
                    let account_id = Uuid::from_u128(each.len() as u128);
                    each.push((
                        MemberWindow {
                            account_id,
                            weight,
                            utilization,
                            resets_at,
                            duration,
                            previous,
                        },
                        even,
                    ));
                }
            }
        }
    }
    let mut pools = vec![Vec::new()];
    pools.extend(each.iter().map(|m| vec![m]));
    pools.extend(each.iter().flat_map(|a| each.iter().map(move |b| vec![a, b])));
    for pool in &pools {
        let members: Vec<_> = pool.iter().map(|(m, _)| m.clone()).collect();
        let got = gauge(&members);
        // Sums over the members: weight, use, and the same of those with a budget, with it.
        let mut sums = [0.0; 5];
        for (m, even) in pool {
            let rated = f64::from(u8::from(even.is_some())) * m.weight;
            let parts = [
                m.weight,
                m.weight * m.utilization,
                rated,
                rated * m.utilization,
                rated * even.unwrap_or(0.0),
            ];
            for (sum, part) in sums.iter_mut().zip(parts) {
                *sum += part;
            }
        }
        let [weight, used, rated_weight, rated_used, budget] = sums;
        assert!(close(got.level_pct * weight, used) && got.level_pct.is_finite(), "{pool:?}");
        assert!(close(got.expected_pct * rated_weight, budget), "{pool:?}");
        assert_eq!(got.ratio.is_some(), budget >= 1.0, "{pool:?}");
        assert!(got.ratio.is_none_or(|r| close(r * budget, rated_used)), "{pool:?}");
        let mut resets: Vec<_> = members.iter().filter_map(|m| m.resets_at).collect();
        resets.sort();
        assert_eq!(got.next_reset_at.as_ref(), resets.first());
        assert_eq!(got.members.len(), pool.len());
        for (view, (m, even)) in got.members.iter().zip(pool) {
            assert_eq!((view.account_id, view.resets_at), (m.account_id, m.resets_at));
            assert_eq!(view.expected_pct, *even);
            assert_eq!(view.ratio, even.map(|e| m.utilization / e.max(1.0)));
        }
        let why = got.projection_unavailable.unwrap();
        let timeless = pool.iter().any(|(_, even)| even.is_none());
        let timed = pool.is_empty() || pool.iter().any(|(_, even)| even.is_some());
        assert!(got.projection.is_none());
        assert!(
            (why == UNAVAILABLE_NO_RESET_TIME && timeless)
                || (why == UNAVAILABLE_INSUFFICIENT_HISTORY && timed),
            "{pool:?}: {why}"
        );
    }
    searched(pools.len());
}

/// A member at `used` percent spending `rate` points a step, measured over `hours`.
fn member(used: f64, rate: f64, hours: i64, reset: i64, length: i64, weight: f64) -> MemberWindow {
    let before = (hours * HOUR) as f64 * rate;
    MemberWindow {
        account_id: Uuid::nil(),
        weight,
        utilization: used,
        resets_at: Some(at(reset)),
        duration: Some(Duration::minutes(10 * length)),
        previous: Some(Sample { at: at(-hours * HOUR), utilization: used - before }),
    }
}

/// When one member runs dry, when it is asked for more than it has, and the least it had left:
/// between two resets the room falls by `rate` a step, and a reset fills it before that step.
fn run(used: f64, rate: f64, reset: i64, length: i64) -> (Option<i64>, Option<i64>, f64) {
    let mut fills: Vec<i64> = (reset..=WEEK).step_by(usize::try_from(length).unwrap()).collect();
    let overdue = fills.iter().filter(|s| **s <= 1).count();
    fills.drain(..overdue.saturating_sub(1));
    let start = (100.0 - used).max(0.0);
    let mut spans = vec![(1, start)];
    spans.extend(fills.iter().map(|s| ((*s).max(1), 100.0)));
    let mut dry = (start <= 0.0).then_some(0);
    let mut least = start;
    for (i, (from, room)) in spans.iter().enumerate() {
        let steps = spans.get(i + 1).map_or(WEEK + 1, |next| next.0) - from;
        if steps == 0 {
            continue;
        }
        if rate > 0.0 {
            let lasts = room / rate;
            if dry.is_none() && lasts.ceil() <= steps as f64 {
                dry = Some(from + lasts.ceil() as i64 - 1);
            }
            if lasts.floor() < steps as f64 {
                return (dry, Some(from + lasts.floor() as i64), 0.0);
            }
        }
        least = least.min((steps as f64).mul_add(-rate, *room));
    }
    (dry, None, least)
}

/// A pool of one, or of equals, is dry when its members' measured spend has used up what is left,
/// counting the resets on the way; a use that fell is no spend. Every use, spend, reset and
/// window length below, over a week in ten minute steps.
#[test]
fn a_pool_of_equals_runs_dry_with_its_members() {
    let mut cases = 0;
    for used in [0.0, 50.0, 99.0, 100.0, 120.0] {
        for rate in [-1.0, 0.0, 0.0625, 0.125, 1.0, 10.0] {
            for reset in [-HOUR, 0, 1, HOUR, 24 * HOUR, 200 * HOUR] {
                for length in [5 * HOUR, WEEK] {
                    let (dry, wall, least) = run(used, f64::max(rate, 0.0), reset, length);
                    let copies = 1 + cases % 2;
                    cases += 1;
                    let one = member(used, rate, 8, reset, length, [1.0, 4.0][cases / 2 % 2]);
                    let got = gauge(&vec![one; copies]).projection.unwrap();
                    let what =
                        format!("{copies} at {used}, {rate} a step, {reset}, {length}: {got:?}");
                    assert_eq!(got.wall_at, wall.map(at), "{what}");
                    assert!(close(got.min_margin_pct, least), "{what}, least {least}");
                    if copies == 1 {
                        assert_eq!(got.first_member_wall_at, dry.map(at), "{what}");
                    }
                    assert!(close(got.slope_hours, 8.0), "{what}");
                    let demand =
                        f64::max(rate, 0.0) * (HOUR * i64::try_from(copies).unwrap()) as f64;
                    assert!(close(got.demand_pct_per_hour, demand), "{what}");
                }
            }
        }
    }
    searched(cases);
}

/// Unequal members without a reset in sight share the spend by plan size, the fullest first: the
/// pool is dry when all is used up, and none is before the last steps.
#[test]
fn unequal_members_are_used_up_together() {
    let mut cases = 0;
    for (used, rate, weight) in [(0.0, 1.0, 1.0), (50.0, 0.0, 4.0), (90.0, 0.125, 4.0)] {
        for (other, spend, size) in [
            (20.0, 1.0, 1.0),
            (99.0, 0.0, 1.0),
            (60.0, 2.0, 2.0),
            (0.0, 0.125, 8.0),
            (100.0, 0.0, 1.0),
        ] {
            cases += 1;
            let room = f64::mul_add(100.0 - other, size, (100.0 - used) * weight);
            let need = f64::mul_add(spend, size, rate * weight);
            let far = 200 * HOUR;
            let got = [
                member(used, rate, 8, far, WEEK, weight),
                member(other, spend, 5, far, WEEK, size),
            ];
            let got = gauge(&got).projection.unwrap();
            let wall =
                (need > 0.0 && room / need < WEEK as f64).then(|| (room / need).floor() as i64 + 1);
            let least = (WEEK as f64).mul_add(-need, room).max(0.0) / (weight + size);
            assert_eq!(got.wall_at, wall.map(at), "{got:?}");
            assert!(close(got.min_margin_pct, least), "{got:?}");
            assert!(close(got.slope_hours, 5.0), "{got:?}");
            assert!(close(got.demand_pct_per_hour, (rate + spend) * HOUR as f64), "{got:?}");
            let dry = got.first_member_wall_at.map(|t| (t - now()).num_minutes() / 10);
            if other >= 100.0 {
                assert_eq!(dry, Some(0), "one is dry already: {got:?}");
                continue;
            }
            assert!(dry.is_some() || wall.is_none(), "{got:?}");
            assert!(dry.is_none_or(|step| step as f64 >= room / need - 1.0), "{got:?}");
        }
    }
    searched(cases);
}
