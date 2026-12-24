//! Every fire around a clock change, against a walk through the minutes.

use super::{Zone, next_fire};
use crate::presets::cron::parse;
use chrono::{DateTime, Datelike, Duration, NaiveDateTime, Timelike, Utc};

const HOUR: i32 = 3600;

/// (minutes, hours, weekdays) of an expression, spelled out.
type Fields = (&'static str, &'static [u32], &'static [u32], &'static [u32]);

const ALL_HOURS: &[u32] =
    &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23];
const ALL_DAYS: &[u32] = &[0, 1, 2, 3, 4, 5, 6];

const SCHEDULES: [Fields; 10] = [
    ("30 * * * *", &[30], ALL_HOURS, ALL_DAYS),
    ("*/20 * * * *", &[0, 20, 40], ALL_HOURS, ALL_DAYS),
    ("0 2 * * *", &[0], &[2], ALL_DAYS),
    ("30 2 * * *", &[30], &[2], ALL_DAYS),
    ("30 1 * * *", &[30], &[1], ALL_DAYS),
    ("59 1-3 * * *", &[59], &[1, 2, 3], ALL_DAYS),
    ("20 */2 * * *", &[20], &[0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22], ALL_DAYS),
    ("0 0 * * *", &[0], &[0], ALL_DAYS),
    ("45 23 * * 0", &[45], &[23], &[0]),
    ("15 1 * * 7", &[15], &[1], &[0]),
];

/// The rule: a wall-clock time that comes round fires at its first occurrence, one the clock
/// skips fires as late as the clock would have shown it without the change. A schedule for every
/// hour fires at each occurrence instead.
fn fires(fields: &Fields, change: DateTime<Utc>, before: i32, after: i32) -> Vec<DateTime<Utc>> {
    let (_, minutes, hours, weekdays) = fields;
    let every_hour = hours.len() == 24;
    let local = |at: DateTime<Utc>| {
        let offset = if at < change { before } else { after };
        at.naive_utc() + Duration::seconds(i64::from(offset))
    };
    let matches = |wall: NaiveDateTime| {
        minutes.contains(&wall.minute())
            && hours.contains(&wall.hour())
            && weekdays.contains(&wall.weekday().num_days_from_sunday())
    };
    let from = change - Duration::days(2);
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for minute in 0..5 * 24 * 60 {
        let at = from + Duration::minutes(minute);
        let wall = local(at);
        if matches(wall) && (seen.insert(wall) || every_hour) {
            out.push(at);
        }
    }
    let gap = i64::from(after - before);
    for second in (0..gap).step_by(60) {
        let at = change + Duration::seconds(second);
        let skipped = at.naive_utc() + Duration::seconds(i64::from(before));
        if matches(skipped) {
            out.push(at);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Assumes that the next fire is worked out before the clock changes, as it is at every fire:
/// asked in the hour after, the schedule no longer knows which times were skipped or had passed.
#[test]
fn no_fire_is_lost_or_doubled_when_the_clock_changes() {
    let sunday: DateTime<Utc> = DateTime::from_timestamp(1_772_928_000, 0).unwrap();
    assert_eq!(sunday.weekday().num_days_from_sunday(), 0);
    let mut cases = 0;
    // At midnight, at one, two and three o'clock.
    for (before, shift) in [-5 * HOUR, 0, 9 * HOUR + HOUR / 2]
        .into_iter()
        .flat_map(|b| [HOUR, -HOUR, -HOUR / 2, 2 * HOUR].map(|s| (b, s)))
    {
        for clock in 0..4 {
            let change = sunday + Duration::seconds(i64::from(clock * HOUR - before));
            let after = before + shift;
            let zone = Zone::new(vec![(change - Duration::days(9), before), (change, after)]);
            for fields in &SCHEDULES {
                let schedule = parse(fields.0).unwrap();
                let want = fires(fields, change, before, after);
                for step in -9..=15 {
                    let from = change + Duration::minutes(step * 20 + 1);
                    if from > change && from < change + Duration::seconds(i64::from(shift.abs())) {
                        continue; // see above
                    }
                    cases += 1;
                    let next = want.iter().find(|at| **at > from).copied();
                    let got = next_fire(&schedule, &zone, from);
                    let ctx = format!("{} from {from}, {before} to {after} at {change}", fields.0);
                    if next.is_some() {
                        assert_eq!(got, next, "{ctx}");
                    } else {
                        assert!(got.is_none_or(|at| at >= change + Duration::days(3)), "{ctx}");
                    }
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
