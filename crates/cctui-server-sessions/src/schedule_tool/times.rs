//! Times as an agent writes them and a person reads them.

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc};

use crate::presets::cron;

const DAYS: [&str; 7] =
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

const EXAMPLES: &str = "write 5 cron fields (\"17 7 * * *\"), or one of \"every day at 07:17\", \
     \"every weekday 9:00\", \"every monday and friday 18:30\", \"every 2 hours\", \"every 15 minutes\"";
const ONCE_EXAMPLES: &str = "write \"in 2 hours\", \"today 18:30\", \"tomorrow 07:00\", \
     \"2026-12-31 18:30\" or an RFC 3339 time";

fn unclear(raw: &str) -> String {
    format!("the times \"{}\" are not clear: {EXAMPLES}", raw.trim())
}

/// `H:MM` or `HH:MM`, on the 24-hour clock.
fn clock(raw: &str) -> Option<NaiveTime> {
    let (hour, minute) = raw.split_once(':')?;
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if minute.len() != 2 || !(1..=2).contains(&hour.len()) || !digits(hour) || !digits(minute) {
        return None;
    }
    NaiveTime::from_hms_opt(hour.parse().ok()?, minute.parse().ok()?, 0)
}

fn weekday(word: &str) -> Option<usize> {
    let word = word.strip_suffix('s').unwrap_or(word);
    DAYS.iter().position(|day| {
        let day = day.to_ascii_lowercase();
        word == day || word == &day[..3]
    })
}

/// `every N minutes|hours`, only where N divides the hour or the day: cron
/// starts over there, so any other step has a short gap in it.
fn step(n: &str, unit: &str) -> Option<Result<String, String>> {
    let n: u32 = n.parse().ok()?;
    let (whole, cron) = match unit.strip_suffix('s').unwrap_or(unit) {
        "minute" => (60, format!("*/{n} * * * *")),
        "hour" => (24, format!("0 */{n} * * *")),
        _ => return None,
    };
    if n == 0 || n >= whole || whole % n != 0 {
        return Some(Err(format!("every {n} {unit} is not even: {n} has to divide {whole}")));
    }
    Some(Ok(cron))
}

/// The cron expression of `raw`, which is one already or plain English.
pub fn to_cron(raw: &str) -> Result<String, String> {
    let text = raw.trim().to_ascii_lowercase().replace(',', " ");
    if raw.trim().starts_with(|c: char| c.is_ascii_digit() || c == '*') {
        let expr = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        cron::validate(&expr).map_err(|why| format!("{why}: {EXAMPLES}"))?;
        return Ok(expr);
    }
    let words: Vec<&str> = text.split_whitespace().filter(|w| *w != "at" && *w != "and").collect();
    let ["every", rest @ ..] = &words[..] else { return Err(unclear(raw)) };
    match rest {
        ["hour"] => return Ok("0 * * * *".to_owned()),
        ["minute"] => return Ok("* * * * *".to_owned()),
        [n, unit] if n.bytes().all(|b| b.is_ascii_digit()) => {
            return step(n, unit).unwrap_or_else(|| Err(unclear(raw)));
        }
        _ => {}
    }
    let Some((time, days)) = rest.split_last() else { return Err(unclear(raw)) };
    let time = clock(time).ok_or_else(|| unclear(raw))?;
    let days = match days {
        ["day"] => "*".to_owned(),
        ["weekday"] => "1-5".to_owned(),
        ["weekend"] => "0,6".to_owned(),
        [] => return Err(unclear(raw)),
        named => {
            let mut days = named
                .iter()
                .map(|word| weekday(word))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| unclear(raw))?;
            days.sort_unstable();
            days.dedup();
            days.iter().map(ToString::to_string).collect::<Vec<_>>().join(",")
        }
    };
    Ok(format!("{} {} * * {days}", time.format("%-M"), time.format("%-H")))
}

/// `expr` in words, where it has a simple reading.
fn words(expr: &str) -> Option<String> {
    let [minute, hour, day, month, weekday] = expr.split_whitespace().collect::<Vec<_>>()[..]
    else {
        return None;
    };
    if month != "*" {
        return None;
    }
    let every = |field: &str| field.strip_prefix("*/").and_then(|n| n.parse::<u32>().ok());
    if (day, weekday) == ("*", "*") {
        match (minute, hour) {
            ("*", "*") => return Some("every minute".to_owned()),
            ("0", "*") => return Some("every hour".to_owned()),
            (step, "*") if every(step).is_some_and(|n| 60 % n == 0) => {
                return Some(format!("every {} minutes", every(step)?));
            }
            ("0", step) if every(step).is_some_and(|n| 24 % n == 0) => {
                return Some(format!("every {} hours", every(step)?));
            }
            _ => {}
        }
    }
    let at = format!("{:02}:{:02}", hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?);
    let days = match (day, weekday) {
        ("*", "*") => "every day".to_owned(),
        ("*", "1-5") => "every weekday".to_owned(),
        ("*", listed) => {
            let named = listed
                .split(',')
                .map(|n| Some(*DAYS.get(n.parse::<usize>().ok()? % 7)?))
                .collect::<Option<Vec<_>>>()?;
            format!("every {}", named.join(" and "))
        }
        (day, "*") => format!("on day {} of every month", day.parse::<u32>().ok()?),
        _ => return None,
    };
    Some(format!("{days} at {at}"))
}

/// The times of a schedule, for a person and with the cron they come from.
#[must_use]
pub fn in_words(expr: Option<&str>, timezone: &str) -> String {
    let Some(expr) = expr else { return "no times: runs only when started".to_owned() };
    words(expr).map_or_else(
        || format!("cron `{expr}`, {timezone}"),
        |words| format!("{words}, {timezone} (`{expr}`)"),
    )
}

#[derive(Debug, PartialEq, Eq)]
pub enum Once {
    At(DateTime<Utc>),
    /// A reading of the clock in the schedule's time zone.
    Local(NaiveDateTime),
}

/// When a session is to start once. `today` is the day it is in its time zone.
pub fn once(raw: &str, now: DateTime<Utc>, today: NaiveDate) -> Result<Once, String> {
    let raw = raw.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(raw) {
        return Ok(Once::At(at.with_timezone(&Utc)));
    }
    let text = raw.to_ascii_lowercase();
    let words: Vec<&str> = text.split_whitespace().filter(|w| *w != "at").collect();
    let read = match words[..] {
        ["in", n, unit] => n.parse::<u32>().ok().and_then(|n| {
            let n = i64::from(n);
            let wait = match unit.strip_suffix('s').unwrap_or(unit) {
                "minute" => Duration::minutes(n),
                "hour" => Duration::hours(n),
                "day" => Duration::days(n),
                _ => return None,
            };
            now.checked_add_signed(wait).map(Once::At)
        }),
        [day, time] => {
            let day = match day {
                "today" => Some(today),
                "tomorrow" => today.succ_opt(),
                date => NaiveDate::parse_from_str(date, "%Y-%m-%d").ok(),
            };
            day.zip(clock(time)).map(|(day, time)| Once::Local(day.and_time(time)))
        }
        _ => None,
    };
    read.ok_or_else(|| format!("the time \"{raw}\" is not clear: {ONCE_EXAMPLES}"))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn plain_english_and_cron_become_the_same_cron() {
        for (said, cron) in [
            ("every day at 07:17", "17 7 * * *"),
            ("Every weekday 9:00", "0 9 * * 1-5"),
            ("every weekend at 10:05", "5 10 * * 0,6"),
            ("every monday 18:30", "30 18 * * 1"),
            ("every Friday, Monday and wed 0:00", "0 0 * * 1,3,5"),
            ("every 2 hours", "0 */2 * * *"),
            ("every 15 minutes", "*/15 * * * *"),
            ("every hour", "0 * * * *"),
            (" 17  7 * * * ", "17 7 * * *"),
        ] {
            assert_eq!(to_cron(said).as_deref(), Ok(cron), "{said}");
        }
    }

    #[test]
    fn what_is_unclear_is_refused_with_an_example() {
        for said in [
            "",
            "every",
            "daily",
            "every day",
            "every day at 9",
            "every day at 9:00 pm",
            "every day at 25:00",
            "every other day at 9:00",
            "every monday",
            "monday 9:00",
            "every 5 hours",
            "every 7 minutes",
            "every 0 hours",
            "every 2 weeks",
            "every morning at 9:00",
            "61 7 * * *",
            "0 7 * *",
            "0 0 30 2 *",
        ] {
            let why = to_cron(said).unwrap_err();
            assert!(why.contains("every") || why.contains("divide"), "{said}: {why}");
        }
    }

    #[test]
    fn a_cron_is_read_out_in_words_when_it_has_simple_ones() {
        for (cron, said) in [
            ("17 7 * * *", "every day at 07:17"),
            ("0 9 * * 1-5", "every weekday at 09:00"),
            ("30 18 * * 1,7", "every Monday and Sunday at 18:30"),
            ("0 */2 * * *", "every 2 hours"),
            ("*/15 * * * *", "every 15 minutes"),
            ("5 6 1 * *", "on day 1 of every month at 06:05"),
        ] {
            assert_eq!(
                in_words(Some(cron), "Asia/Tokyo"),
                format!("{said}, Asia/Tokyo (`{cron}`)")
            );
        }
        for cron in ["0 9 1 * 1", "0 9 * 2 *", "0 9,10 * * *", "0 */5 * * *", "0 9 * * 1-3"] {
            assert_eq!(in_words(Some(cron), "UTC"), format!("cron `{cron}`, UTC"));
        }
        assert!(in_words(None, "UTC").starts_with("no times"));
    }

    #[test]
    fn a_single_start_takes_an_instant_a_delay_or_a_local_time() {
        let now = Utc.with_ymd_and_hms(2026, 12, 26, 20, 0, 0).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 27).unwrap();
        let local = |d: u32, h, m| {
            NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(h, m, 0).map(Once::Local)
        };
        let read = |raw: &str| once(raw, now, today).ok();
        assert_eq!(read("in 2 hours"), Some(Once::At(now + Duration::hours(2))));
        assert_eq!(read("2026-12-27T07:00:00+09:00"), Some(Once::At(now + Duration::hours(2))));
        assert_eq!(read("tomorrow at 7:05"), local(28, 7, 5));
        assert_eq!(read("today 18:30"), local(27, 18, 30));
        assert_eq!(read("2026-12-31 18:30"), local(31, 18, 30));
        for raw in
            ["", "soon", "7:00", "in two hours", "tomorrow", "tomorrow 7", "in 4000000000 days"]
        {
            assert!(once(raw, now, today).unwrap_err().contains("tomorrow 07:00"), "{raw}");
        }
    }
}
