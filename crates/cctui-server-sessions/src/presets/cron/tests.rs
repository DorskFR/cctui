//! Cron expressions: every field form against the numbers it stands for, and the next fire
//! against a search day by day.

use super::*;

/// Each form, the values it stands for between `min` and `max`, or `None` when it is no field.
fn forms(min: u32, max: u32) -> Vec<(String, Option<Vec<u32>>)> {
    let steps = |from: u32, to: u32, by: u32| (from..=to).step_by(by as usize).collect::<Vec<_>>();
    let mut out = vec![
        ("*".to_owned(), Some(steps(min, max, 1))),
        (format!("{min},{max}"), Some(vec![min, max])),
        (format!("{min}-{max}"), Some(steps(min, max, 1))),
        (format!("{},{}-{max}/2", min + 2, max - 3), Some(vec![min + 2, max - 3, max - 1])),
        (format!("{max}-{min}"), None),
        (format!("{}", max + 1), None),
        (format!("*/{}", max + 1), None),
        (format!("{min}-{}", max + 1), None),
    ];
    for bad in ["", "a", "-1", "1,,2", "*/0", "*/", "/2", "1-", "1/2/3", "1-2-3", "@daily", "1.5"] {
        out.push((bad.to_owned(), None));
    }
    if min > 0 {
        out.push(("0".to_owned(), None));
    }
    for n in min..=max {
        out.push((n.to_string(), Some(vec![n])));
        out.push((format!("*/{}", n.max(1)), Some(steps(min, max, n.max(1)))));
        out.push((format!("{n}/7"), Some(steps(n, max, 7))));
        out.push((format!("{n}-{max}/3"), Some(steps(n, max, 3))));
    }
    out
}

#[test]
fn a_field_stands_for_its_numbers() {
    let mut cases = 0;
    // crontab(5); 0 and 7 are both Sunday.
    let bounds = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
    for (slot, (min, max)) in bounds.into_iter().enumerate() {
        for (form, want) in forms(min, max) {
            cases += 1;
            let mut parts = ["*"; 5];
            parts[slot] = &form;
            let got = parse(&parts.join(" ")).ok().filter(|_| !form.is_empty());
            let bits = got.map(|s| [s.minutes, s.hours, s.days, s.months, s.weekdays][slot]);
            let want = want.map(|v| {
                // Sunday is 0 and 7.
                v.into_iter().fold(0_u64, |b, n| b | 1 << if slot == 4 { n % 7 } else { n })
            });
            assert_eq!(bits, want, "{form:?} as {}", FIELDS[slot].0);
        }
    }
    for count in [0, 1, 4, 6] {
        assert!(parse(&vec!["*"; count].join(" ")).unwrap_err().contains(&format!("got {count}")));
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A day of month and a day of week that both start with a number match either, else both.
fn day_fits(date: NaiveDate, day: &[u32], either: bool, weekday: &[u32]) -> bool {
    let d = day.contains(&date.day());
    let w = weekday.contains(&date.weekday().num_days_from_sunday());
    if either { d || w } else { d && w }
}

#[test]
fn the_next_fire_is_the_first_minute_that_fits() {
    let all: Vec<u32> = (0..60).collect();
    let days = [
        ("* * *", &all[..], None, false, &all[..]),
        ("31 * *", &[31], None, false, &all),
        ("29 2 *", &[29], Some(2), false, &all),
        ("* 1 *", &all, Some(1), false, &all),
        ("* * 1-5", &all, None, false, &[1, 2, 3, 4, 5]),
        ("13 * 5", &[13], None, true, &[5]),
        ("*/10 * 1", &[1, 11, 21, 31], None, false, &[1]),
    ];
    let times: [(&str, &[u32], &[u32]); 4] = [
        ("* *", &all, &all),
        ("0 9", &[0], &[9]),
        ("10/20 6,18", &[10, 30, 50], &[6, 18]),
        ("59 23", &[59], &[23]),
    ];
    let mut cases = 0;
    for start in ["2026-02-28", "2026-11-16", "2026-12-31", "2028-02-28"] {
        let start: NaiveDate = start.parse().unwrap();
        for clock in [(0, 0, 0), (6, 30, 0), (8, 59, 59), (9, 0, 0), (18, 50, 1), (23, 59, 0)] {
            let after = start.and_hms_opt(clock.0, clock.1, clock.2).unwrap();
            for (day_text, day, month, either, weekday) in days {
                for (time_text, minutes, hours) in times {
                    cases += 1;
                    let mut date = start;
                    let want = loop {
                        let fits = month.is_none_or(|m| m == date.month());
                        if fits && day_fits(date, day, either, weekday) {
                            let first = (0..24 * 60)
                                .map(|m| date.and_hms_opt(m / 60, m % 60, 0).unwrap())
                                .filter(|t| {
                                    hours.contains(&t.hour()) && minutes.contains(&t.minute())
                                })
                                .find(|t| *t > after);
                            if let Some(first) = first {
                                break first;
                            }
                        }
                        date = date.succ_opt().unwrap();
                    };
                    let expr = format!("{time_text} {day_text}");
                    let got = parse(&expr).unwrap().next_after_naive(after);
                    assert_eq!(got, Some(want), "{expr} after {after}");
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[test]
fn an_expression_that_never_fires_is_refused() {
    assert_eq!(validate("0 0 30 2 *").unwrap_err(), "cron '0 0 30 2 *' never fires");
    assert_eq!(validate("0 0 29 2 *"), Ok(()));
    assert_eq!(parse("0 0 31 4,6,9,11 *").unwrap().next_after(Utc::now()), None);
    assert!(parse("* */1 * * *").unwrap().any_hour() && !parse("* 1-23 * * *").unwrap().any_hour());
}
