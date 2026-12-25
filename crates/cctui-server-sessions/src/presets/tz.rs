use chrono::{DateTime, Duration, NaiveDateTime, TimeZone, Utc};
use sqlx::PgPool;

use super::cron::{self, Schedule};

pub const UTC: &str = "UTC";
const STEP_MINUTES: i64 = 15;
const FIRST_WINDOW_DAYS: i64 = 8;
/// A change just before the start still decides which times were skipped or had passed.
const LOOKBACK_DAYS: i64 = 2;

/// A zone's UTC offset over a window: the offset at its start, then each change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    changes: Vec<(DateTime<Utc>, i32)>,
}

impl Zone {
    #[cfg(test)]
    #[must_use]
    pub fn fixed(offset_secs: i32) -> Self {
        Self { changes: vec![(DateTime::<Utc>::MIN_UTC, offset_secs)] }
    }

    /// `changes` is ordered; its first entry is the offset the window opens with.
    #[must_use]
    pub const fn new(changes: Vec<(DateTime<Utc>, i32)>) -> Self {
        Self { changes }
    }
}

fn local(at: DateTime<Utc>, offset: i32) -> NaiveDateTime {
    at.naive_utc() + Duration::seconds(i64::from(offset))
}

fn instant(wall: NaiveDateTime, offset: i32) -> DateTime<Utc> {
    Utc.from_utc_datetime(&(wall - Duration::seconds(i64::from(offset))))
}

/// A wall-clock time the clock skips fires once, shifted by the skipped span.
/// A wall-clock time the clock repeats fires on its first pass only, unless the
/// schedule runs every hour.
///
/// Each offset covers a stretch of wall-clock time: from the later of the two readings at the
/// change that began it (a repeated time belongs to the first pass) to the later of the two at
/// the change that ends it (a skipped time is still read with the old offset).
#[must_use]
pub fn next_fire(schedule: &Schedule, zone: &Zone, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut best: Option<DateTime<Utc>> = None;
    let mut previous: Option<i32> = None;
    for (i, &(start, offset)) in zone.changes.iter().enumerate() {
        if best.is_some_and(|at| at <= start) {
            break;
        }
        let mut from = local(after, offset);
        if let Some(previous) = previous {
            let first = if schedule.any_hour() { offset } else { offset.max(previous) };
            from = from.max(local(start, first) - Duration::minutes(1));
        }
        previous = Some(offset);
        let end = zone.changes.get(i + 1).map(|&(end, next)| local(end, offset.max(next)));
        let wall = schedule.next_after_naive(from)?;
        if end.is_none_or(|end| wall < end) {
            let fire = instant(wall, offset);
            best = Some(best.map_or(fire, |at| at.min(fire)));
        }
    }
    best
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn exists(pool: &PgPool, name: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
        .bind(name)
        .fetch_one(pool)
        .await
}

pub async fn zone(
    pool: &PgPool,
    name: &str,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> sqlx::Result<Zone> {
    let step = STEP_MINUTES * 60;
    let start =
        DateTime::from_timestamp(from.timestamp().div_euclid(step) * step, 0).unwrap_or(from);
    let changes: Vec<(DateTime<Utc>, i32)> = sqlx::query_as(
        "WITH samples AS ( \
             SELECT t, EXTRACT(EPOCH FROM ((t AT TIME ZONE $1) - (t AT TIME ZONE 'UTC')))::int \
                    AS off \
             FROM generate_series($2::timestamptz, $3::timestamptz, \
                                  make_interval(mins => $4)) t) \
         SELECT t, off FROM (SELECT t, off, lag(off) OVER (ORDER BY t) AS prev FROM samples) s \
         WHERE prev IS DISTINCT FROM off ORDER BY t",
    )
    .bind(name)
    .bind(start)
    .bind(until)
    .bind(i32::try_from(STEP_MINUTES).unwrap_or(15))
    .fetch_all(pool)
    .await?;
    Ok(Zone::new(changes))
}

/// `None` when the expression never fires. The zone is read from Postgres, so
/// every replica agrees on it.
pub async fn next_fire_in(
    pool: &PgPool,
    expr: &str,
    timezone: &str,
    after: DateTime<Utc>,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    let Ok(schedule) = cron::parse(expr) else { return Ok(None) };
    if timezone == UTC {
        return Ok(schedule.next_after(after));
    }
    let from = after - Duration::days(LOOKBACK_DAYS);
    let near = after + Duration::days(FIRST_WINDOW_DAYS);
    let found = next_fire(&schedule, &zone(pool, timezone, from, near).await?, after);
    match found {
        Some(at) if at + Duration::days(1) > near => {
            let wide = zone(pool, timezone, from, at + Duration::days(2)).await?;
            Ok(next_fire(&schedule, &wide, after))
        }
        found => Ok(found),
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use chrono::{DateTime, Duration, TimeZone, Utc};

    use super::{Zone, next_fire_in, zone};

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    fn new_york_2026() -> Zone {
        Zone::new(vec![
            (at(2026, 1, 1, 0, 0), -5 * 3600),
            (at(2026, 3, 8, 7, 0), -4 * 3600),
            (at(2026, 11, 1, 6, 0), -5 * 3600),
        ])
    }

    async fn pool(name: &str) -> Option<sqlx::PgPool> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        Some(sqlx::PgPool::connect(&url).await.expect("connect test db"))
    }

    #[tokio::test]
    async fn postgres_reports_the_zone_changes_and_rejects_unknown_names() {
        let Some(pool) = pool("postgres_reports_the_zone_changes").await else { return };
        let from = at(2026, 1, 1, 0, 7);
        let ny = zone(&pool, "America/New_York", from, at(2026, 12, 31, 0, 0)).await.unwrap();
        assert_eq!(ny, new_york_2026());
        let tokyo = zone(&pool, "Asia/Tokyo", from, from + Duration::days(400)).await.unwrap();
        assert_eq!(tokyo, Zone::new(vec![(at(2026, 1, 1, 0, 0), 9 * 3600)]));
        assert!(super::exists(&pool, "Asia/Tokyo").await.unwrap());
        for unknown in ["Mars/Olympus", "EST5EDT4", "", "asia/tokyo "] {
            assert!(!super::exists(&pool, unknown).await.unwrap(), "{unknown}");
        }
    }

    #[tokio::test]
    async fn the_next_fire_is_read_in_the_presets_zone() {
        let Some(pool) = pool("the_next_fire_is_read_in_the_presets_zone").await else { return };
        let friday = at(2026, 11, 20, 0, 0);
        let next = |tz: &'static str, expr: &'static str, after| {
            let pool = pool.clone();
            async move { next_fire_in(&pool, expr, tz, after).await.unwrap() }
        };
        assert_eq!(next("Asia/Tokyo", "0 7 * * 1-5", friday).await, Some(at(2026, 11, 22, 22, 0)));
        assert_eq!(next("UTC", "0 7 * * 1-5", friday).await, Some(at(2026, 11, 20, 7, 0)));
        assert_eq!(
            next("America/New_York", "30 2 * * *", at(2026, 3, 7, 8, 0)).await,
            Some(at(2026, 3, 8, 7, 30))
        );
        assert_eq!(
            next("America/New_York", "0 0 29 2 *", at(2026, 3, 1, 0, 0)).await,
            Some(at(2028, 2, 29, 5, 0)),
            "a far fire is recomputed over a window that reaches it"
        );
        assert_eq!(next("Europe/Paris", "0 0 30 2 *", friday).await, None);
        assert_eq!(
            next("America/New_York", "30 1 * * *", at(2026, 11, 1, 6, 10)).await,
            Some(at(2026, 11, 2, 6, 30)),
            "asked in the repeated hour: 1:30 has already passed once"
        );
        assert_eq!(
            next("America/New_York", "30 2 * * *", at(2026, 3, 8, 7, 10)).await,
            Some(at(2026, 3, 8, 7, 30)),
            "asked in the hour after the skipped one"
        );
    }
}
