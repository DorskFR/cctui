use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::Source;
use super::claim::busy_or_asking_sql;
use super::preset::{REGISTER_WAIT_SECS, lane as preset_lane};
use super::store::{self, Inserted, NewEvent};
use crate::context::SessionsContext;
use crate::keepalive::at_rest_sql;
use crate::presets::tz;
use crate::routes::inbox::DEFAULT_TOPIC;
use cctui_server_kernel::notify_types::{self as notify, NewNotification};

const BATCH: i64 = 50;
pub const SKIPPED: &str = "skipped: the previous run is still working";

/// Two replicas firing the same tick produce the same id, so the insert dedups.
#[must_use]
pub fn source_id(preset_id: Uuid, fire_at: DateTime<Utc>) -> String {
    format!("{preset_id}@{}", fire_at.format("%Y-%m-%dT%H:%M:00Z"))
}

/// Backticks keep the cron's asterisks from rendering as markdown emphasis.
fn scheduled_body(cron: &str, fire_at: DateTime<Utc>) -> String {
    format!("Scheduled run (`{cron}`) for {}", fire_at.format("%Y-%m-%dT%H:%MZ"))
}

#[derive(sqlx::FromRow)]
struct Due {
    id: Uuid,
    user_id: Uuid,
    cron: String,
    timezone: String,
    overlap: String,
    next_fire_at: DateTime<Utc>,
}

/// An event due this long without being taken is stuck, not a run: past it the
/// schedule fires again. One waiting out a retry or a claim lease still counts.
const STUCK_EVENT_SECS: i64 = 3600;

/// A run is live while its event waits, its spawn has yet to register, or its
/// session is mid-turn, at an open prompt or out of budget.
///
/// One whose last reply merely ended with a question is done.
const LIVE_SQL: &str = concat!(
    "SELECT EXISTS ( \
        SELECT 1 FROM inbox_lanes l \
        LEFT JOIN machine_launches ml ON ml.command_id = l.spawn_command_id \
        WHERE l.id = $1 AND ( \
            EXISTS (SELECT 1 FROM inbox_events e \
                    WHERE e.lane_id = l.id AND e.status IN ('pending', 'claimed') \
                      AND (e.next_attempt_at > now() \
                           OR e.created_at > now() - $3::bigint * interval '1 second')) \
            OR (ml.command_id IS NOT NULL \
                AND ml.state NOT IN ('refused', 'delivery_failed') \
                AND ml.created_at > now() - $2::bigint * interval '1 second' \
                AND NOT EXISTS (SELECT 1 FROM sessions s \
                                WHERE s.id = COALESCE(ml.registered_session_id, ml.session_id))) \
            OR EXISTS ( \
                SELECT 1 FROM sessions s \
                WHERE s.id IN (l.session_id, \
                               COALESCE(ml.registered_session_id, ml.session_id), \
                               (SELECT e.delivered_session_id FROM inbox_events e \
                                WHERE e.lane_id = l.id AND e.status = 'delivered' \
                                ORDER BY e.seq DESC LIMIT 1)) \
                  AND s.status NOT IN ('ended', 'archived', 'failed', 'inactive') \
                  AND ",
    busy_or_asking_sql!(),
    " AND (s.soft_limit_reason IS NOT NULL OR NOT ",
    at_rest_sql!(),
    "))))"
);

pub async fn run_is_live(pool: &PgPool, lane_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(LIVE_SQL)
        .bind(lane_id)
        .bind(REGISTER_WAIT_SECS)
        .bind(STUCK_EVENT_SECS)
        .fetch_one(pool)
        .await
}

async fn record_skip(
    pool: &PgPool,
    due: &Due,
    lane_id: Uuid,
    source_id: &str,
    body: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO inbox_events \
           (lane_id, user_id, source, source_id, body, status, last_error) \
         VALUES ($1, $2, 'schedule', $3, $4, 'cancelled', $5) \
         ON CONFLICT (lane_id, source, source_id) DO NOTHING",
    )
    .bind(lane_id)
    .bind(due.user_id)
    .bind(source_id)
    .bind(body)
    .bind(SKIPPED)
    .execute(pool)
    .await
    .map(|_| ())
}

/// `Some(lane)` when this call wrote an event to deliver.
async fn fire(pool: &PgPool, due: &Due, now: DateTime<Utc>) -> sqlx::Result<Option<Uuid>> {
    let lane_id = preset_lane(pool, due.user_id, due.id, DEFAULT_TOPIC).await?;
    let fire_at = due.next_fire_at;
    let body = scheduled_body(&due.cron, fire_at);
    let source_id = source_id(due.id, fire_at);
    let written = if due.overlap == "skip" && run_is_live(pool, lane_id).await? {
        record_skip(pool, due, lane_id, &source_id, &body).await?;
        false
    } else {
        let payload = serde_json::json!({
            "preset_id": due.id,
            "cron": due.cron,
            "timezone": due.timezone,
            "fire_at": fire_at,
        });
        let event = NewEvent {
            lane_id,
            user_id: due.user_id,
            source: Source::Schedule,
            source_id: Some(&source_id),
            body: &body,
            payload: Some(&payload),
            not_before: None,
            expires_at: None,
        };
        !store::insert_event(pool, &event).await?.deduplicated
    };
    let next = tz::next_fire_in(pool, &due.cron, &due.timezone, fire_at.max(now)).await?;
    sqlx::query(
        "UPDATE presets SET next_fire_at = $3, last_fire_at = $2 \
         WHERE id = $1 AND next_fire_at = $2 AND enabled",
    )
    .bind(due.id)
    .bind(fire_at)
    .bind(next)
    .execute(pool)
    .await?;
    Ok(written.then_some(lane_id))
}

#[derive(sqlx::FromRow)]
struct Parked {
    id: Uuid,
    user_id: Uuid,
    name: String,
    timezone: String,
}

impl Parked {
    fn notice(&self) -> NewNotification {
        let title = format!("Schedule stopped: {}", self.name);
        let mut n = NewNotification::new(self.user_id, notify::kind::INBOX_STUCK, title);
        n.severity = "high";
        n.collapse_key = Some(format!("schedule_zone:{}", self.id));
        n.body = Some(format!(
            "The database no longer knows its time zone {}, so it has no next run and the one \
             due now did not start. Save it with another time zone to start it again.",
            self.timezone
        ));
        n
    }
}

/// Takes due schedules whose time zone the database no longer knows, as after
/// an update of its zone data, out of the sweep. [`backfill`] schedules them
/// again once their zone is known.
#[tracing::instrument(target = "otel", skip_all)]
async fn park_unknown_zones(
    pool: &PgPool,
    now: DateTime<Utc>,
    only: Option<Uuid>,
) -> sqlx::Result<Vec<Parked>> {
    sqlx::query_as(
        "UPDATE presets SET next_fire_at = NULL \
         WHERE cron IS NOT NULL AND enabled AND next_fire_at <= $1 \
           AND ($2::uuid IS NULL OR id = $2) AND timezone <> 'UTC' \
           AND timezone NOT IN (SELECT name FROM pg_timezone_names) \
         RETURNING id, user_id, name, timezone",
    )
    .bind(now)
    .bind(only)
    .fetch_all(pool)
    .await
}

/// A missed window fires once, then the schedule resumes from `now`. Returns
/// the lanes that got a new event.
pub async fn fire_due(pool: &PgPool, now: DateTime<Utc>) -> sqlx::Result<Vec<Uuid>> {
    fire_due_of(pool, now, None).await
}

/// `only` narrows the sweep to one preset.
#[tracing::instrument(target = "otel", skip_all)]
async fn fire_due_of(
    pool: &PgPool,
    now: DateTime<Utc>,
    only: Option<Uuid>,
) -> sqlx::Result<Vec<Uuid>> {
    let due: Vec<Due> = sqlx::query_as(
        "SELECT id, user_id, cron, timezone, overlap, next_fire_at FROM presets \
         WHERE cron IS NOT NULL AND enabled AND next_fire_at <= $1 \
           AND ($3::uuid IS NULL OR id = $3) \
         ORDER BY next_fire_at LIMIT $2",
    )
    .bind(now)
    .bind(BATCH)
    .bind(only)
    .fetch_all(pool)
    .await?;
    let mut lanes = Vec::new();
    for row in &due {
        match fire(pool, row, now).await {
            Ok(lane) => lanes.extend(lane),
            // One schedule the database refuses does not hold up the others.
            Err(e @ sqlx::Error::Database(_)) => {
                tracing::warn!(preset = %row.id, "schedule not fired: {e}");
            }
            Err(e) => return Err(e),
        }
    }
    Ok(lanes)
}

pub async fn backfill(pool: &PgPool, now: DateTime<Utc>) -> sqlx::Result<u64> {
    backfill_of(pool, now, None).await
}

#[tracing::instrument(target = "otel", skip_all)]
async fn backfill_of(pool: &PgPool, now: DateTime<Utc>, only: Option<Uuid>) -> sqlx::Result<u64> {
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, cron, timezone FROM presets \
         WHERE cron IS NOT NULL AND enabled AND next_fire_at IS NULL \
           AND ($2::uuid IS NULL OR id = $2) \
           AND (timezone = 'UTC' OR timezone IN (SELECT name FROM pg_timezone_names)) \
         LIMIT $1",
    )
    .bind(BATCH)
    .bind(only)
    .fetch_all(pool)
    .await?;
    let mut set = 0;
    for (id, expr, timezone) in rows {
        let Some(next) = tz::next_fire_in(pool, &expr, &timezone, now).await? else { continue };
        set += sqlx::query(
            "UPDATE presets SET next_fire_at = $2 \
             WHERE id = $1 AND next_fire_at IS NULL AND enabled AND cron = $3 AND timezone = $4",
        )
        .bind(id)
        .bind(next)
        .bind(&expr)
        .bind(&timezone)
        .execute(pool)
        .await?
        .rows_affected();
    }
    Ok(set)
}

/// A run that a session asks for: the event it is to be, and what the session
/// it starts may spend and start itself.
#[derive(Debug, Clone)]
pub struct Start {
    pub event: Uuid,
    pub limits: cctui_proto::api::SpawnCapability,
}

/// A manual run ignores the pause and the overlap policy. `None` when the
/// caller sees no such preset.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn run_now(
    pool: &PgPool,
    owner: Option<Uuid>,
    preset_id: Uuid,
) -> sqlx::Result<Option<(Uuid, Inserted)>> {
    run_as(pool, owner, preset_id, None).await
}

/// [`run_now`], started by a session when `start` is set.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn run_as(
    pool: &PgPool,
    owner: Option<Uuid>,
    preset_id: Uuid,
    start: Option<&Start>,
) -> sqlx::Result<Option<(Uuid, Inserted)>> {
    let found: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT user_id, name FROM presets WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)",
    )
    .bind(preset_id)
    .bind(owner)
    .fetch_optional(pool)
    .await?;
    let Some((user_id, name)) = found else { return Ok(None) };
    let lane_id = preset_lane(pool, user_id, preset_id, DEFAULT_TOPIC).await?;
    let source_id = format!("{preset_id}@manual-{}", Uuid::new_v4());
    let mut payload = serde_json::json!({ "preset_id": preset_id, "manual": true });
    if let Some(start) = start {
        payload[super::preset::LIMITS] = serde_json::json!(start.limits);
    }
    let body = format!("Manual run of {name}");
    let event = NewEvent {
        lane_id,
        user_id,
        source: Source::Schedule,
        source_id: Some(&source_id),
        body: &body,
        payload: Some(&payload),
        not_before: None,
        expires_at: None,
    };
    let id = start.map(|start| start.event);
    Ok(Some((lane_id, store::insert_event_as(pool, &event, id).await?)))
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    let now = Utc::now();
    if let Err(e) = backfill(state.pool(), now).await {
        tracing::warn!("preset schedule backfill failed: {e}");
    }
    match park_unknown_zones(state.pool(), now, None).await {
        Ok(parked) => {
            for schedule in &parked {
                super::guards::alert(state, schedule.notice());
            }
        }
        Err(e) => tracing::warn!("preset schedule zone check failed: {e}"),
    }
    match fire_due(state.pool(), now).await {
        Ok(lanes) => {
            for lane in lanes {
                super::deliver::wake_lane(state, lane);
            }
        }
        Err(e) => tracing::warn!("preset schedule sweep failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use cctui_proto::api::presets::{LaunchPresetRequest, Overlap};
    use chrono::{Duration, TimeZone, Utc};
    use sqlx::PgPool;
    use uuid::Uuid;

    use super::{
        DEFAULT_TOPIC, SKIPPED, STUCK_EVENT_SECS, backfill_of, fire_due_of, park_unknown_zones,
        preset_lane, run_is_live, run_now, scheduled_body, source_id,
    };
    use crate::presets::store_tests::seed_owner;
    use crate::presets::{store, validate};

    async fn pool(name: &str) -> Option<PgPool> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(4)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    fn request(machine: Uuid, cron: Option<&str>) -> LaunchPresetRequest {
        LaunchPresetRequest {
            name: format!("cron-{}", Uuid::new_v4()),
            prompt: "triage".into(),
            machine_id: Some(machine),
            working_dir: Some("/w".into()),
            cron: cron.map(str::to_owned),
            ..LaunchPresetRequest::default()
        }
    }

    async fn next_fire_at(pool: &PgPool, id: Uuid) -> Option<chrono::DateTime<Utc>> {
        sqlx::query_scalar("SELECT next_fire_at FROM presets WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[test]
    fn the_source_id_is_the_preset_and_the_minute() {
        let id = Uuid::nil();
        let at = Utc.with_ymd_and_hms(2026, 11, 16, 9, 5, 42).unwrap();
        assert_eq!(source_id(id, at), format!("{id}@2026-11-16T09:05:00Z"));
    }

    #[test]
    fn the_scheduled_body_wraps_the_cron_in_backticks() {
        let at = Utc.with_ymd_and_hms(2026, 12, 3, 1, 0, 0).unwrap();
        assert_eq!(
            scheduled_body("0 * * * *", at),
            "Scheduled run (`0 * * * *`) for 2026-12-03T01:00Z"
        );
    }

    #[tokio::test]
    async fn a_cron_preset_gets_its_next_fire_time_on_create_and_update() {
        let Some(pool) = pool("a_cron_preset_gets_its_next_fire_time").await else { return };
        let owner = seed_owner(&pool, "cronset").await;
        let before = Utc::now();
        let req = request(owner.machine, Some("*/5 * * * *"));
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();
        let first = preset.next_fire_at.expect("a cron preset has a next fire time");
        assert!(first > before && first <= before + Duration::minutes(5), "{first}");

        let same = store::update(&pool, None, preset.id, &validate(&req).unwrap()).await.unwrap();
        assert_eq!(same.unwrap().next_fire_at, Some(first), "an unchanged cron keeps its time");

        let off = LaunchPresetRequest { cron: None, ..req };
        let cleared = store::update(&pool, None, preset.id, &validate(&off).unwrap()).await;
        assert_eq!(cleared.unwrap().unwrap().next_fire_at, None);

        sqlx::query("UPDATE presets SET cron = '0 9 * * *' WHERE id = $1")
            .bind(preset.id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(backfill_of(&pool, Utc::now(), Some(preset.id)).await.unwrap(), 1);
        assert!(next_fire_at(&pool, preset.id).await.is_some());
    }

    #[tokio::test]
    async fn two_sweeps_for_the_same_tick_write_one_event() {
        let Some(pool) = pool("two_sweeps_for_the_same_tick_write_one_event").await else {
            return;
        };
        let owner = seed_owner(&pool, "crontick").await;
        let req = request(owner.machine, Some("*/5 * * * *"));
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();
        let tick = Utc.with_ymd_and_hms(2020, 1, 6, 9, 5, 0).unwrap();
        sqlx::query("UPDATE presets SET next_fire_at = $2 WHERE id = $1")
            .bind(preset.id)
            .bind(tick)
            .execute(&pool)
            .await
            .unwrap();

        let (now, only) = (Utc::now(), Some(preset.id));
        let (a, b) = tokio::join!(fire_due_of(&pool, now, only), fire_due_of(&pool, now, only));
        let lane = preset_lane(&pool, owner.user, preset.id, DEFAULT_TOPIC).await.unwrap();
        let woken = a.unwrap().into_iter().chain(b.unwrap()).filter(|l| *l == lane).count();
        assert_eq!(woken, 1, "exactly one sweep wrote the event");

        let events: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT e.source, e.source_id FROM inbox_events e \
             JOIN inbox_lanes l ON l.id = e.lane_id WHERE l.preset_id = $1",
        )
        .bind(preset.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            events,
            [("schedule".to_owned(), Some(format!("{}@2020-01-06T09:05:00Z", preset.id)))]
        );
        let next = next_fire_at(&pool, preset.id).await.expect("advanced");
        assert!(next > now && next <= now + Duration::minutes(5), "{next}");
        let again = fire_due_of(&pool, now, only).await.unwrap();
        assert!(!again.contains(&lane), "nothing due until the next tick");
    }
    async fn set_tick(pool: &PgPool, id: Uuid, tick: chrono::DateTime<Utc>) {
        sqlx::query("UPDATE presets SET next_fire_at = $2 WHERE id = $1")
            .bind(id)
            .bind(tick)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn events(pool: &PgPool, preset: Uuid) -> Vec<(String, Option<String>)> {
        sqlx::query_as(
            "SELECT e.status, e.last_error FROM inbox_events e \
             JOIN inbox_lanes l ON l.id = e.lane_id WHERE l.preset_id = $1 ORDER BY e.seq",
        )
        .bind(preset)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_tokyo_weekday_schedule_fires_once_per_tick_across_two_replicas() {
        let Some(pool) = pool("a_tokyo_weekday_schedule_fires_once").await else { return };
        let owner = seed_owner(&pool, "crontokyo").await;
        let req = LaunchPresetRequest {
            timezone: Some("Asia/Tokyo".into()),
            ..request(owner.machine, Some("0 7 * * 1-5"))
        };
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();
        let first = preset.next_fire_at.expect("scheduled");
        assert_eq!(first.format("%H:%M").to_string(), "22:00", "07:00 JST is 22:00 UTC");
        assert_eq!(preset.timezone, "Asia/Tokyo");

        let monday_seven_jst = Utc.with_ymd_and_hms(2026, 11, 15, 22, 0, 0).unwrap();
        set_tick(&pool, preset.id, monday_seven_jst).await;
        let (now, only) = (Utc::now(), Some(preset.id));
        let (a, b) = tokio::join!(fire_due_of(&pool, now, only), fire_due_of(&pool, now, only));
        assert_eq!(a.unwrap().len() + b.unwrap().len(), 1, "one replica wrote the event");
        assert_eq!(events(&pool, preset.id).await, [("pending".to_owned(), None)]);

        let after = store::get(&pool, None, preset.id).await.unwrap().unwrap();
        assert_eq!(after.last_fire_at, Some(monday_seven_jst));
        let next = after.next_fire_at.expect("advanced");
        assert!(next > now && next <= now + Duration::days(3), "{next}");
        assert_eq!(next.format("%H:%M").to_string(), "22:00");
        fire_due_of(&pool, Utc::now(), only).await.unwrap();
        assert_eq!(events(&pool, preset.id).await.len(), 1, "a restart does not fire again");
    }

    #[tokio::test]
    async fn a_paused_preset_does_not_fire_and_resumes_from_now() {
        let Some(pool) = pool("a_paused_preset_does_not_fire").await else { return };
        let owner = seed_owner(&pool, "cronpause").await;
        let req = request(owner.machine, Some("*/5 * * * *"));
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();

        let paused = LaunchPresetRequest { enabled: Some(false), ..req.clone() };
        let off = store::update(&pool, None, preset.id, &validate(&paused).unwrap()).await;
        let off = off.unwrap().unwrap();
        assert_eq!((off.enabled, off.next_fire_at), (false, None));

        set_tick(&pool, preset.id, Utc.with_ymd_and_hms(2020, 1, 6, 9, 5, 0).unwrap()).await;
        let now = Utc::now();
        fire_due_of(&pool, now, Some(preset.id)).await.unwrap();
        assert!(events(&pool, preset.id).await.is_empty(), "a paused cron does not fire");
        sqlx::query("UPDATE presets SET next_fire_at = NULL WHERE id = $1")
            .bind(preset.id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(backfill_of(&pool, now, Some(preset.id)).await.unwrap(), 0);
        assert_eq!(next_fire_at(&pool, preset.id).await, None, "nor is it backfilled");

        let on = store::update(&pool, None, preset.id, &validate(&req).unwrap()).await;
        let next = on.unwrap().unwrap().next_fire_at.expect("resumed");
        assert!(next > now && next <= Utc::now() + Duration::minutes(5), "no catch-up: {next}");
    }

    async fn tick(pool: &PgPool, preset: Uuid, minute: u32) -> Vec<String> {
        set_tick(pool, preset, Utc.with_ymd_and_hms(2020, 1, 6, 9, minute, 0).unwrap()).await;
        fire_due_of(pool, Utc::now(), Some(preset)).await.unwrap();
        events(pool, preset).await.into_iter().map(|(status, _)| status).collect()
    }

    #[tokio::test]
    async fn skip_overlap_drops_a_fire_while_the_previous_run_is_live() {
        let Some(pool) = pool("skip_overlap_drops_a_fire").await else { return };
        let owner = seed_owner(&pool, "cronskip").await;
        let req = LaunchPresetRequest {
            overlap: Some(Overlap::Skip),
            ..request(owner.machine, Some("*/5 * * * *"))
        };
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();

        assert_eq!(tick(&pool, preset.id, 5).await, ["pending"], "nothing is running yet");
        assert_eq!(tick(&pool, preset.id, 10).await, ["pending", "cancelled"], "it still waits");
        let skipped = events(&pool, preset.id).await.pop().unwrap();
        assert_eq!(skipped.1.as_deref(), Some(SKIPPED));

        let session = format!("run-{}", preset.id);
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id, agent_state) VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code', \
             'working')",
        )
        .bind(&session)
        .bind(owner.machine)
        .bind(owner.user)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE inbox_events e SET status = 'delivered', delivered_session_id = $2 \
             FROM inbox_lanes l WHERE l.id = e.lane_id AND l.preset_id = $1 \
               AND e.status = 'pending'",
        )
        .bind(preset.id)
        .bind(&session)
        .execute(&pool)
        .await
        .unwrap();
        let mid_turn = tick(&pool, preset.id, 15).await;
        assert_eq!(mid_turn, ["delivered", "cancelled", "cancelled"], "its session is working");

        sqlx::query("UPDATE sessions SET tempo = 'blocked', agent_state = 'blocked' WHERE id = $1")
            .bind(&session)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload) \
             VALUES ($1, 'message', '{\"role\": \"assistant\", \"text\": \"Shall I go on?\"}')",
        )
        .bind(&session)
        .execute(&pool)
        .await
        .unwrap();
        let lane = preset_lane(&pool, owner.user, preset.id, DEFAULT_TOPIC).await.unwrap();
        assert!(!run_is_live(&pool, lane).await.unwrap(), "it only asks the user something");
        sqlx::query(
            "INSERT INTO open_prompts (session_id, kind, request_id, event) \
             VALUES ($1, 'question', '', '{}'::jsonb)",
        )
        .bind(&session)
        .execute(&pool)
        .await
        .unwrap();
        assert!(run_is_live(&pool, lane).await.unwrap(), "it waits at an open prompt");

        sqlx::query("UPDATE sessions SET tempo = 'idle', agent_state = 'idle' WHERE id = $1")
            .bind(&session)
            .execute(&pool)
            .await
            .unwrap();
        let finished = tick(&pool, preset.id, 20).await;
        assert_eq!(finished, ["delivered", "cancelled", "cancelled", "pending"]);

        let allow = request(owner.machine, Some("*/5 * * * *"));
        let allow = store::create(&pool, owner.user, &validate(&allow).unwrap()).await.unwrap();
        tick(&pool, allow.id, 5).await;
        assert_eq!(tick(&pool, allow.id, 10).await, ["pending", "pending"], "allow queues");
    }

    #[tokio::test]
    async fn a_scheduled_run_does_not_wait_for_an_answer_to_the_last_one() {
        use crate::inbox::Source;
        use crate::inbox::claim::{LaneFilter, claim_batch, claim_lanes};
        use crate::inbox::store::{NewEvent, insert_event};

        let Some(pool) = pool("a_scheduled_run_does_not_wait_for_an_answer").await else { return };
        let owner = seed_owner(&pool, "cronasks").await;
        let req = request(owner.machine, Some("0 9 * * *"));
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();
        let session = format!("asks-{}", preset.id);
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id, tempo, agent_state) VALUES ($1, $2, $2, $3, '/w', 'active', \
             'claude-code', 'blocked', 'blocked')",
        )
        .bind(&session)
        .bind(owner.machine)
        .bind(owner.user)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload) \
             VALUES ($1, 'message', '{\"role\": \"assistant\", \"text\": \"Shall I go on?\"}')",
        )
        .bind(&session)
        .execute(&pool)
        .await
        .unwrap();
        let (lane, _) = run_now(&pool, None, preset.id).await.unwrap().unwrap();
        sqlx::query("UPDATE inbox_lanes SET session_id = $2 WHERE id = $1")
            .bind(lane)
            .bind(&session)
            .execute(&pool)
            .await
            .unwrap();
        let hook = NewEvent {
            lane_id: lane,
            user_id: owner.user,
            source: Source::Webhook,
            source_id: Some("delivery-1"),
            body: "ticket moved",
            payload: None,
            not_before: None,
            expires_at: None,
        };
        insert_event(&pool, &hook).await.unwrap();

        let only = LaneFilter { lane: Some(lane), machine: None };
        let fresh = claim_lanes(&pool, 1, only).await.unwrap();
        assert!(fresh.is_empty(), "it would answer in the session that asks");
        sqlx::query(
            "UPDATE sessions SET last_heartbeat = now() - interval '8 hours' WHERE id = $1",
        )
        .bind(&session)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(claim_lanes(&pool, 1, only).await.unwrap().len(), 1);
        let run = claim_batch(&pool, lane).await.unwrap();
        let sources: Vec<&str> = run.iter().map(|e| e.source.as_str()).collect();
        assert_eq!(sources, ["schedule"], "the webhook waits for the answer");
    }

    async fn age_pending(pool: &PgPool, preset: Uuid, retry_in: &str) {
        sqlx::query(
            "UPDATE inbox_events e SET created_at = now() - $2::bigint * interval '1 second', \
                    next_attempt_at = now() + $3::interval \
             FROM inbox_lanes l WHERE l.id = e.lane_id AND l.preset_id = $1 \
               AND e.status = 'pending'",
        )
        .bind(preset)
        .bind(STUCK_EVENT_SECS + 60)
        .bind(retry_in)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_stuck_pending_event_stops_holding_a_skip_schedule() {
        let Some(pool) = pool("a_stuck_pending_event_stops_holding").await else { return };
        let owner = seed_owner(&pool, "cronstuck").await;
        let req = LaunchPresetRequest {
            overlap: Some(Overlap::Skip),
            ..request(owner.machine, Some("*/5 * * * *"))
        };
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();
        assert_eq!(tick(&pool, preset.id, 5).await, ["pending"]);

        age_pending(&pool, preset.id, "10 minutes").await;
        let retrying = tick(&pool, preset.id, 10).await;
        assert_eq!(retrying, ["pending", "cancelled"], "an old event waiting out a retry is live");

        age_pending(&pool, preset.id, "-1 minute").await;
        let stuck = tick(&pool, preset.id, 15).await;
        assert_eq!(stuck, ["pending", "cancelled", "pending"], "a stuck event is not a run");
    }

    #[tokio::test]
    async fn run_now_queues_a_run_for_a_paused_preset_of_the_caller_only() {
        let Some(pool) = pool("run_now_queues_a_run").await else { return };
        let (owner, other) =
            (seed_owner(&pool, "cronrun").await, seed_owner(&pool, "cronrun2").await);
        let req = LaunchPresetRequest {
            enabled: Some(false),
            overlap: Some(Overlap::Skip),
            ..request(owner.machine, Some("0 9 * * *"))
        };
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();
        assert!(run_now(&pool, Some(other.user), preset.id).await.unwrap().is_none());
        let (lane, first) = run_now(&pool, Some(owner.user), preset.id).await.unwrap().unwrap();
        let (_, second) = run_now(&pool, None, preset.id).await.unwrap().unwrap();
        assert!(!first.deduplicated && !second.deduplicated && first.id != second.id);
        assert_eq!(lane, preset_lane(&pool, owner.user, preset.id, DEFAULT_TOPIC).await.unwrap());
        let sources: Vec<String> = sqlx::query_scalar(
            "SELECT source FROM inbox_events WHERE lane_id = $1 AND status = 'pending'",
        )
        .bind(lane)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(sources, ["schedule", "schedule"]);
    }

    #[tokio::test]
    async fn a_schedule_whose_timezone_is_gone_is_parked_and_fails_no_sweep() {
        let Some(pool) = pool("a_schedule_whose_timezone_is_gone").await else { return };
        let owner = seed_owner(&pool, "crongone").await;
        let req = LaunchPresetRequest {
            timezone: Some("Asia/Tokyo".into()),
            ..request(owner.machine, Some("0 7 * * *"))
        };
        let preset = store::create(&pool, owner.user, &validate(&req).unwrap()).await.unwrap();
        let (now, only) = (Utc::now(), Some(preset.id));
        let due = Utc.with_ymd_and_hms(2020, 1, 6, 9, 5, 0).unwrap();
        set_tick(&pool, preset.id, due).await;
        assert!(park_unknown_zones(&pool, now, only).await.unwrap().is_empty(), "a known zone");

        set_zone(&pool, preset.id, "Mars/Olympus").await;
        assert!(fire_due_of(&pool, now, only).await.unwrap().is_empty(), "the sweep goes on");

        let parked = park_unknown_zones(&pool, now, only).await.unwrap();
        assert_eq!(parked.len(), 1);
        let notice = parked[0].notice();
        assert_eq!(notice.user_id, owner.user);
        assert!(notice.body.is_some_and(|body| body.contains("Mars/Olympus")));
        assert_eq!(next_fire_at(&pool, preset.id).await, None);
        assert!(park_unknown_zones(&pool, now, only).await.unwrap().is_empty(), "told once");
        assert_eq!(backfill_of(&pool, now, only).await.unwrap(), 0);

        set_zone(&pool, preset.id, "Asia/Tokyo").await;
        assert_eq!(backfill_of(&pool, now, only).await.unwrap(), 1, "it resumes with its zone");
    }

    async fn set_zone(pool: &PgPool, id: Uuid, zone: &str) {
        sqlx::query("UPDATE presets SET timezone = $2 WHERE id = $1")
            .bind(id)
            .bind(zone)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_unknown_timezone_is_refused() {
        let Some(pool) = pool("an_unknown_timezone_is_refused").await else { return };
        let owner = seed_owner(&pool, "crontz").await;
        let req = LaunchPresetRequest {
            timezone: Some("Mars/Olympus".into()),
            ..request(owner.machine, Some("0 9 * * *"))
        };
        let refused = store::create(&pool, owner.user, &validate(&req).unwrap()).await;
        let Err(store::WriteError::Invalid(why)) = refused else { panic!("{refused:?}") };
        assert!(why.contains("Mars/Olympus"), "{why}");
    }
}
