use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};

const FIELDS: [(&str, u32, u32); 5] = [
    ("minute", 0, 59),
    ("hour", 0, 23),
    ("day of month", 1, 31),
    ("month", 1, 12),
    ("day of week", 0, 7),
];

/// Long enough to reach the next Feb 29 from any date.
const HORIZON_DAYS: i64 = 4 * 366 + 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    any_day: bool,
    any_weekday: bool,
}

fn number(raw: &str, field: &str, min: u32, max: u32) -> Result<u32, String> {
    let n: u32 = raw.parse().map_err(|_| format!("cron {field}: '{raw}' is not a number"))?;
    if (min..=max).contains(&n) {
        Ok(n)
    } else {
        Err(format!("cron {field}: {n} is outside {min}-{max}"))
    }
}

fn item(raw: &str, field: &str, min: u32, max: u32) -> Result<u64, String> {
    let (range, step) = raw.split_once('/').map_or((raw, None), |(r, s)| (r, Some(s)));
    let step = match step {
        None => 1,
        Some(step) => {
            let step: u32 =
                step.parse().map_err(|_| format!("cron {field}: bad step in '{raw}'"))?;
            if step == 0 || step > max {
                return Err(format!("cron {field}: step {step} is outside 1-{max}"));
            }
            step
        }
    };
    let (lo, hi) = if range == "*" {
        (min, max)
    } else if let Some((lo, hi)) = range.split_once('-') {
        let (lo, hi) = (number(lo, field, min, max)?, number(hi, field, min, max)?);
        if lo > hi {
            return Err(format!("cron {field}: range {lo}-{hi} runs backwards"));
        }
        (lo, hi)
    } else {
        let n = number(range, field, min, max)?;
        (n, if step > 1 { max } else { n })
    };
    Ok((lo..=hi).filter(|n| (n - lo) % step == 0).fold(0, |bits, n| bits | (1u64 << n)))
}

fn field(part: &str, field: &str, min: u32, max: u32) -> Result<u64, String> {
    part.split(',').try_fold(0, |bits, raw| {
        if raw.is_empty() {
            return Err(format!("cron {field}: empty list item in '{part}'"));
        }
        Ok(bits | item(raw, field, min, max)?)
    })
}

/// Day of week 0 and 7 are Sunday. As in cron, a day of month and a day of week
/// that both start with a number match either; otherwise both must match.
pub fn parse(expr: &str) -> Result<Schedule, String> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != FIELDS.len() {
        return Err(format!(
            "cron must have 5 fields (minute hour day-of-month month day-of-week), got {}",
            parts.len()
        ));
    }
    let mut bits = [0u64; 5];
    for ((slot, part), (name, min, max)) in bits.iter_mut().zip(&parts).zip(FIELDS) {
        *slot = field(part, name, min, max)?;
    }
    let [minutes, hours, days, months, weekdays] = bits;
    let sunday = u64::from(has(weekdays, 7));
    Ok(Schedule {
        minutes,
        hours,
        days,
        months,
        weekdays: (weekdays | sunday) & 0x7f,
        any_day: parts[2].starts_with('*'),
        any_weekday: parts[4].starts_with('*'),
    })
}

pub fn validate(expr: &str) -> Result<(), String> {
    parse(expr)?
        .next_after(Utc::now())
        .map(|_| ())
        .ok_or_else(|| format!("cron '{expr}' never fires"))
}

const fn has(bits: u64, n: u32) -> bool {
    (bits & (1u64 << n)) != 0
}

impl Schedule {
    fn day_matches(&self, date: NaiveDate) -> bool {
        if !has(self.months, date.month()) {
            return false;
        }
        let day = has(self.days, date.day());
        let weekday = has(self.weekdays, date.weekday().num_days_from_sunday());
        if self.any_day || self.any_weekday { day && weekday } else { day || weekday }
    }

    fn first_time(&self, from_hour: u32, from_minute: u32) -> Option<(u32, u32)> {
        (from_hour..24).filter(|&h| has(self.hours, h)).find_map(|h| {
            let start = if h == from_hour { from_minute } else { 0 };
            (start..60).find(|&m| has(self.minutes, m)).map(|m| (h, m))
        })
    }

    /// `None` when nothing fires within the horizon, e.g. Feb 30.
    #[must_use]
    pub fn next_after_naive(&self, after: NaiveDateTime) -> Option<NaiveDateTime> {
        let start = after.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
        let first = start.date();
        (0..HORIZON_DAYS).find_map(|offset| {
            let date = first + Duration::days(offset);
            if !self.day_matches(date) {
                return None;
            }
            let (from_hour, from_minute) =
                if offset == 0 { (start.hour(), start.minute()) } else { (0, 0) };
            let (h, m) = self.first_time(from_hour, from_minute)?;
            date.and_hms_opt(h, m, 0)
        })
    }

    #[must_use]
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.next_after_naive(after.naive_utc()).map(|at| Utc.from_utc_datetime(&at))
    }

    /// An every-hour schedule runs by elapsed time across a clock change; one
    /// pinned to hours runs once per wall-clock time.
    #[must_use]
    pub const fn any_hour(&self) -> bool {
        self.hours == (1 << 24) - 1
    }
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn next_fire(expr: &str, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
    parse(expr).ok()?.next_after(after)
}

#[cfg(test)]
mod tests;
