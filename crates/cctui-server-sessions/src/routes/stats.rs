use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::{Extension, Json};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Deserializer};
use uuid::Uuid;

use cctui_proto::api::{
    HeatmapCell, ModelUsage, SessionStats, TokenUsageWindows, UsageAnalytics, UsageBucket,
    WindowTokenUsage,
};
use cctui_proto::classifier::{Bucket, ClassifyInput, PrStatus, classify};

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::live_sessions::live_sessions_predicate;
use crate::store::sessions::SessionRowStatus;

/// `status`, `ended`, `tempo`, `agent_state`, `activity`, `soft_limit_reason`,
/// whether it asks the user something, the status of its newest outcome.
type SignalRow = (
    String,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    Option<String>,
);

/// The group the session list files a row under, without PR attention:
/// that only turns a non-working row Blocked, so it never moves the Working count.
fn listed_bucket(row: &SignalRow) -> Bucket {
    let (status, ended, tempo, agent_state, activity, soft_limit_reason, asks, outcome) = row;
    let ended = *ended || matches!(status.as_str(), "ended" | "failed");
    if *asks && !ended {
        return Bucket::Blocked;
    }
    let bucket = classify(
        &ClassifyInput {
            tempo: tempo.as_deref(),
            state: agent_state.as_deref(),
            activity: activity.as_deref(),
            children: &[],
            q: None,
            soft_limit_blocked: soft_limit_reason.as_deref(),
            ended,
        },
        &HashMap::<String, PrStatus<'_>>::new(),
    );
    match outcome.as_deref() {
        Some("needs_input" | "failed") if bucket == Bucket::Done => Bucket::Blocked,
        _ => bucket,
    }
}

/// `(working, needs_input)` over non-draft rows, matching the list's
/// Working and Needs input buckets.
fn bucket_counts(rows: &[SignalRow]) -> (i64, i64) {
    let (mut working, mut blocked) = (0_i64, 0_i64);
    for row in rows.iter().filter(|r| r.0 != SessionRowStatus::Draft.as_str()) {
        match listed_bucket(row) {
            Bucket::Working => working += 1,
            Bucket::Blocked => blocked += 1,
            Bucket::Done => {}
        }
    }
    (working, blocked)
}

/// Query params for `GET /sessions/recent-dirs` — the last working dirs used
/// on a given machine, for the spawn working-directory picker.
#[derive(Debug, Default, Deserialize)]
pub struct RecentDirsParams {
    pub machine_id: Option<String>,
}

/// `GET /sessions/recent-dirs?machine_id=…` → up to 5 distinct working dirs
/// most recently used on that machine (most-recent first). With no
/// `machine_id`, returns the most recent dirs across all machines.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn recent_dirs<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(params): Query<RecentDirsParams>,
) -> Result<Json<Vec<String>>, AppError> {
    // Scope to the caller's own sessions (admin sees all) via the
    // machine_uuid -> machines.user_id join, bound to owner_filter().
    let uid = ctx.owner_filter();
    let rows: Vec<(String,)> = match params.machine_id.as_deref() {
        Some(machine_id) => {
            sqlx::query_as(
                // normalize trailing slashes (keep root '/') so
                // `folder` and `folder/` collapse to one entry.
                "SELECT CASE WHEN s.working_dir ~ '^/+$' THEN '/' \
                    ELSE rtrim(s.working_dir, '/') END AS dir FROM sessions s \
             LEFT JOIN machines m ON m.id = s.machine_uuid \
             WHERE s.machine_id = $1 AND s.working_dir <> '' \
             AND ($2::uuid IS NULL OR m.user_id = $2) \
             GROUP BY dir \
             ORDER BY MAX(s.registered_at) DESC LIMIT 5",
            )
            .bind(machine_id)
            .bind(uid)
            .fetch_all(state.pool())
            .await
        }
        None => {
            sqlx::query_as(
                // normalize trailing slashes (keep root '/') so
                // `folder` and `folder/` collapse to one entry.
                "SELECT CASE WHEN s.working_dir ~ '^/+$' THEN '/' \
                    ELSE rtrim(s.working_dir, '/') END AS dir FROM sessions s \
             LEFT JOIN machines m ON m.id = s.machine_uuid \
             WHERE s.working_dir <> '' \
             AND ($1::uuid IS NULL OR m.user_id = $1) \
             GROUP BY dir \
             ORDER BY MAX(s.registered_at) DESC LIMIT 5",
            )
            .bind(uid)
            .fetch_all(state.pool())
            .await
        }
    }?;
    Ok(Json(rows.into_iter().map(|(d,)| d).collect()))
}

/// IANA timezone from the browser; unknown or missing zones fall back to UTC.
#[derive(Debug, Default, Deserialize)]
pub struct SessionStatsParams {
    pub timezone: Option<String>,
    #[serde(default, deserialize_with = "user_list")]
    pub users: Option<Vec<Uuid>>,
}

/// Comma-separated user ids; absent or empty means no selection.
pub(super) fn user_list<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<Uuid>>, D::Error> {
    let raw = Option::<String>::deserialize(d)?.unwrap_or_default();
    let ids = raw
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| id.parse().map_err(serde::de::Error::custom))
        .collect::<Result<Vec<Uuid>, _>>()?;
    Ok((!ids.is_empty()).then_some(ids))
}

/// Whose usage the stats cover; `None` is everyone. Only an admin may select:
/// anyone else is refused, and without a selection gets their own.
pub(super) fn stats_owners(
    ctx: &AuthContext,
    selected: Option<Vec<Uuid>>,
) -> Result<Option<Vec<Uuid>>, AppError> {
    match (ctx.owner_filter(), selected) {
        (None, selected) => Ok(selected),
        (Some(own), None) => Ok(Some(vec![own])),
        (Some(_), Some(_)) => {
            Err(AppError::forbidden("only an admin can choose whose stats to see"))
        }
    }
}

// Calendar arithmetic happens before conversion to UTC, preserving DST boundaries.
// MATERIALIZED is load-bearing: inlined, the planner re-scans pg_timezone_names
// once per reference (eight times, 23-65 ms each).
const SESSION_COUNTS_SQL: &str = "
    WITH zone AS MATERIALIZED (
        SELECT COALESCE((SELECT name FROM pg_timezone_names WHERE name = $2), 'UTC') AS tz
    ), boundaries AS MATERIALIZED (
        SELECT
            date_trunc('day', $3::timestamptz AT TIME ZONE tz) AT TIME ZONE tz AS today,
            (date_trunc('day', $3::timestamptz AT TIME ZONE tz) - interval '1 day') AT TIME ZONE tz AS yesterday,
            date_trunc('week', $3::timestamptz AT TIME ZONE tz) AT TIME ZONE tz AS week,
            date_trunc('month', $3::timestamptz AT TIME ZONE tz) AT TIME ZONE tz AS month
        FROM zone
    )
    SELECT COUNT(*), COUNT(*) FILTER (WHERE s.status = 'archived'),
        COUNT(*) FILTER (WHERE s.registered_at >= b.today AND s.registered_at <= $3),
        COUNT(*) FILTER (WHERE s.registered_at >= b.yesterday AND s.registered_at < b.today),
        COUNT(*) FILTER (WHERE s.registered_at >= b.week AND s.registered_at <= $3),
        COUNT(*) FILTER (WHERE s.registered_at >= b.month AND s.registered_at <= $3)
    FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid
    CROSS JOIN boundaries b
    WHERE ($1::uuid[] IS NULL OR m.user_id = ANY($1))
";

/// `GET /sessions/stats` — aggregate session counts for the Overview page.
///
/// The session list is capped (`LIMIT 25`), so counting client-side over it
/// undercounts once there are more than 25 sessions. This computes the totals
/// straight from SQL aggregates (`total`, `archived`), and `live` /
/// `needs_input` by bucketing every non-archived session the way the list does.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn session_stats<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(params): Query<SessionStatsParams>,
) -> Result<Json<SessionStats>, AppError> {
    let owners = stats_owners(&ctx, params.users)?;

    // All counts scoped to the caller (NULL = admin sees all) via the
    // machine_uuid -> machines.user_id join.
    let (total, archived, today, yesterday, week, month): (i64, i64, i64, i64, i64, i64) =
        sqlx::query_as(SESSION_COUNTS_SQL)
            .bind(&owners)
            .bind(params.timezone.as_deref().unwrap_or("UTC"))
            .bind(Utc::now())
            .fetch_one(state.pool())
            .await?;

    let signal_rows: Vec<SignalRow> = sqlx::query_as(concat!(
        "SELECT s.status, s.ended_at IS NOT NULL, s.tempo, s.agent_state, s.activity, \
                s.soft_limit_reason, ",
        crate::waiting::asks_user_sql!(),
        ", (SELECT o.status FROM session_outcomes o WHERE o.session_id = s.id \
             ORDER BY o.created_at DESC LIMIT 1) \
         FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
         WHERE ",
        live_sessions_predicate!("s"),
        " AND ($1::uuid[] IS NULL OR m.user_id = ANY($1))"
    ))
    .bind(&owners)
    .fetch_all(state.pool())
    .await?;
    let (live, needs_input) = bucket_counts(&signal_rows);

    Ok(Json(SessionStats { total, live, needs_input, archived, today, yesterday, week, month }))
}

/// Query params for `GET /sessions/stats/tokens`. `tz_offset` is the caller's
/// `Date.getTimezoneOffset()` (minutes; positive west of UTC), used only to
/// anchor the calendar "today" window to local midnight.
///
/// Defaults to UTC.
#[allow(clippy::too_long_first_doc_paragraph)]
#[derive(Debug, Default, Deserialize)]
pub struct TokenStatsParams {
    #[serde(default)]
    pub tz_offset: i32,
    #[serde(default, deserialize_with = "user_list")]
    pub users: Option<Vec<Uuid>>,
}

/// UTC instant of the most recent local midnight, given the caller's
/// `Date.getTimezoneOffset()` value. JS reports local = UTC − offset, so the
/// UTC instant of a local wall-clock time L is `L + offset`.
fn day_start_for_offset(now: DateTime<Utc>, tz_offset_minutes: i32) -> DateTime<Utc> {
    let offset = Duration::minutes(i64::from(tz_offset_minutes));
    let local_now = now - offset;
    // Truncate the local wall-clock time to midnight, then map back to UTC.
    let local_midnight =
        local_now.date_naive().and_hms_opt(0, 0, 0).unwrap_or_else(|| local_now.naive_utc());
    DateTime::<Utc>::from_naive_utc_and_offset(local_midnight, Utc) + offset
}

/// Every metered use, `stu`: a row per request, and what sessions deleted since
/// had used, by the quarter of an hour.
macro_rules! used {
    () => {
        "(SELECT t.created_at, t.input_tokens, t.output_tokens, t.cache_read_tokens, \
                t.cache_creation_tokens, 1::bigint AS requests, t.model, \
                s.model AS session_model, t.session_id, NULL::uuid AS priced_by, m.user_id \
           FROM session_token_usage t \
           LEFT JOIN sessions s ON s.id = t.session_id \
           LEFT JOIN machines m ON m.id = s.machine_uuid \
         UNION ALL \
         SELECT p.used_at, p.input_tokens, p.output_tokens, p.cache_read_tokens, \
                p.cache_creation_tokens, p.requests, p.model, p.session_model, NULL, \
                p.priced_by, p.user_id \
           FROM purged_usage p) stu"
    };
}

/// `GET /sessions/stats/tokens` — token totals across rolling time windows for
/// the Overview.
///
/// One scan of `session_token_usage` with per-window conditional
/// aggregates. Each window reports the same three figures the session card
/// shows (`↑input ↓output ⚡cache_read`). Global, like `session_stats`.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn session_token_stats<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(params): Query<TokenStatsParams>,
) -> Result<Json<TokenUsageWindows>, AppError> {
    type Row = (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64);

    let owners = stats_owners(&ctx, params.users)?;
    let now = Utc::now();
    let hour = now - Duration::hours(1);
    let today = day_start_for_offset(now, params.tz_offset);
    let day = now - Duration::hours(24);
    let week = now - Duration::days(7);
    let month = now - Duration::days(30);

    // 15 conditional sums (5 windows × 3 metrics) in one pass. COALESCE keeps
    // every column a non-null bigint even when no rows match the window.
    // The columns read here are the INCLUDE list of
    // `idx_session_token_usage_created_covering`: reading one more drops the
    // scan off index-only and back onto ~92,000 buffers of heap.
    let r: Row = sqlx::query_as(concat!(
        "SELECT \
            COALESCE(SUM(input_tokens)       FILTER (WHERE created_at >= $1), 0)::bigint, \
            COALESCE(SUM(output_tokens)      FILTER (WHERE created_at >= $1), 0)::bigint, \
            COALESCE(SUM(cache_read_tokens)  FILTER (WHERE created_at >= $1), 0)::bigint, \
            COALESCE(SUM(input_tokens)       FILTER (WHERE created_at >= $2), 0)::bigint, \
            COALESCE(SUM(output_tokens)      FILTER (WHERE created_at >= $2), 0)::bigint, \
            COALESCE(SUM(cache_read_tokens)  FILTER (WHERE created_at >= $2), 0)::bigint, \
            COALESCE(SUM(input_tokens)       FILTER (WHERE created_at >= $3), 0)::bigint, \
            COALESCE(SUM(output_tokens)      FILTER (WHERE created_at >= $3), 0)::bigint, \
            COALESCE(SUM(cache_read_tokens)  FILTER (WHERE created_at >= $3), 0)::bigint, \
            COALESCE(SUM(input_tokens)       FILTER (WHERE created_at >= $4), 0)::bigint, \
            COALESCE(SUM(output_tokens)      FILTER (WHERE created_at >= $4), 0)::bigint, \
            COALESCE(SUM(cache_read_tokens)  FILTER (WHERE created_at >= $4), 0)::bigint, \
            COALESCE(SUM(input_tokens)       FILTER (WHERE created_at >= $5), 0)::bigint, \
            COALESCE(SUM(output_tokens)      FILTER (WHERE created_at >= $5), 0)::bigint, \
            COALESCE(SUM(cache_read_tokens)  FILTER (WHERE created_at >= $5), 0)::bigint \
         FROM ",
        used!(),
        " WHERE stu.created_at >= $5 AND ($6::uuid[] IS NULL OR stu.user_id = ANY($6))",
    ))
    .bind(hour)
    .bind(today)
    .bind(day)
    .bind(week)
    .bind(month)
    .bind(&owners)
    .fetch_one(state.pool())
    .await?;

    let cast = |v: i64| u64::try_from(v).unwrap_or(0);
    let win = |i: usize, o: usize, c: usize, t: &Row| WindowTokenUsage {
        input: cast(field(t, i)),
        output: cast(field(t, o)),
        cache_read: cast(field(t, c)),
    };
    Ok(Json(TokenUsageWindows {
        hour: win(0, 1, 2, &r),
        today: win(3, 4, 5, &r),
        day: win(6, 7, 8, &r),
        week: win(9, 10, 11, &r),
        month: win(12, 13, 14, &r),
    }))
}

/// The 15-column token-stats row (the `query_as` row above), indexed
/// positionally by [`field`] to keep the window construction terse without a
/// 15-field named struct.
type TokenStatsRow = (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64);

/// Index a 15-tuple positionally (the `query_as` row above). Keeps the window
/// construction terse without a 15-field named struct.
const fn field(t: &TokenStatsRow, i: usize) -> i64 {
    match i {
        0 => t.0,
        1 => t.1,
        2 => t.2,
        3 => t.3,
        4 => t.4,
        5 => t.5,
        6 => t.6,
        7 => t.7,
        8 => t.8,
        9 => t.9,
        10 => t.10,
        11 => t.11,
        12 => t.12,
        13 => t.13,
        _ => t.14,
    }
}

/// Query params for `GET /sessions/stats/usage`. `days` is the reporting range
/// (clamped 1..=365, default 30); `tz_offset` is the caller's
/// `Date.getTimezoneOffset()` (minutes; positive west of UTC), used to anchor
/// day buckets and hour-of-week extraction to the caller's local wall clock —
/// consistent with how [`session_token_stats`] anchors `today`.
#[allow(clippy::too_long_first_doc_paragraph)]
#[derive(Debug, Deserialize)]
pub struct UsageAnalyticsParams {
    #[serde(default = "default_days")]
    pub days: i64,
    #[serde(default)]
    pub tz_offset: i32,
    #[serde(default, deserialize_with = "user_list")]
    pub users: Option<Vec<Uuid>>,
}

const fn default_days() -> i64 {
    30
}

/// Bucket granularity for a range: per-hour for short ranges (last 24-48h),
/// per-day otherwise. Kept pure for unit testing.
const fn granularity_for_days(days: i64) -> &'static str {
    if days <= 2 { "hour" } else { "day" }
}

type BucketRow = (DateTime<Utc>, i64, i64, i64, i64);
/// One [`USAGE_COST_SQL`] row: `(bucket, model, catalog, input, output, cache_read)`,
/// the input with the cache writes that are billed as such.
type CostRow = (DateTime<Utc>, Option<String>, Option<serde_json::Value>, i64, i64, i64);
type ModelRow = (String, i64, i64, i64, i64);
type HeatRow = (i32, i32, i64, i64);

/// Tokens-over-time aggregate. `$1` granularity (`day`/`hour`), `$2` tz-offset
/// minutes, `$3` window start, `$4` owner filter (NULL = all). Shared with the
/// aggregation test so both exercise the exact same SQL.
const USAGE_BUCKETS_SQL: &str = concat!(
    "SELECT \
        date_trunc($1, stu.created_at - make_interval(mins => $2)) \
            + make_interval(mins => $2) AS bucket, \
        COALESCE(SUM(stu.input_tokens), 0)::bigint, \
        COALESCE(SUM(stu.output_tokens), 0)::bigint, \
        COALESCE(SUM(stu.cache_read_tokens), 0)::bigint, \
        COALESCE(SUM(stu.cache_creation_tokens), 0)::bigint \
     FROM ",
    used!(),
    " WHERE stu.created_at >= $3 AND ($4::uuid[] IS NULL OR stu.user_id = ANY($4)) \
     GROUP BY bucket ORDER BY bucket"
);

/// Dollars per bucket, with the binds of [`USAGE_BUCKETS_SQL`].
///
/// Split further by model and by the catalog of the account the session last
/// drew a gateway token from, so each row can be priced the way the session
/// list prices it (`crate::cost`). A session with no token has no catalog and
/// prices to nothing.
const USAGE_COST_SQL: &str = concat!(
    "SELECT \
        date_trunc($1, stu.created_at - make_interval(mins => $2)) \
            + make_interval(mins => $2) AS bucket, \
        COALESCE(NULLIF(stu.model, ''), NULLIF(stu.session_model, '')) AS model, \
        ap.models, \
        COALESCE(SUM(stu.input_tokens + stu.cache_creation_tokens), 0)::bigint, \
        COALESCE(SUM(stu.output_tokens), 0)::bigint, \
        COALESCE(SUM(stu.cache_read_tokens), 0)::bigint \
     FROM ",
    used!(),
    " LEFT JOIN LATERAL ( \
         SELECT st.account_id FROM session_tokens st \
         WHERE st.session_id = stu.session_id \
         ORDER BY st.created_at DESC LIMIT 1) tok ON TRUE \
     LEFT JOIN account_providers ap ON ap.id = COALESCE(stu.priced_by, tok.account_id) \
     WHERE stu.created_at >= $3 AND ($4::uuid[] IS NULL OR stu.user_id = ANY($4)) \
     GROUP BY 1, 2, ap.id ORDER BY 1"
);

/// Price every cost row and sum the dollars per bucket. A row whose model is
/// unknown to its catalog adds nothing, as everywhere else cost is derived.
fn cost_by_bucket(rows: Vec<CostRow>) -> HashMap<DateTime<Utc>, f64> {
    let mut by_bucket: HashMap<DateTime<Utc>, f64> = HashMap::new();
    for (bucket, model, catalog, input, output, cache_read) in rows {
        let cost = crate::cost::tallies_cost_usd(
            catalog.as_ref(),
            &[(model, crate::cost::TokenUsage { input, cached_input: cache_read, output })],
        );
        *by_bucket.entry(bucket).or_insert(0.0) += cost;
    }
    by_bucket
}

/// Per-model breakdown. `$1` window start, `$2` owner filter (NULL = all).
const USAGE_MODELS_SQL: &str = concat!(
    "SELECT \
        COALESCE(NULLIF(stu.model, ''), NULLIF(stu.session_model, ''), 'unknown') AS model, \
        COALESCE(SUM(stu.input_tokens), 0)::bigint, \
        COALESCE(SUM(stu.output_tokens), 0)::bigint, \
        COALESCE(SUM(stu.cache_read_tokens), 0)::bigint, \
        COALESCE(SUM(stu.requests), 0)::bigint \
     FROM ",
    used!(),
    " WHERE stu.created_at >= $1 AND ($2::uuid[] IS NULL OR stu.user_id = ANY($2)) \
     GROUP BY 1 ORDER BY SUM(stu.output_tokens) DESC NULLS LAST"
);

/// Hour-of-week heatmap. `$1` tz-offset minutes, `$2` window start, `$3` owner
/// filter (NULL = all).
const USAGE_HEATMAP_SQL: &str = concat!(
    "SELECT \
        EXTRACT(dow  FROM stu.created_at - make_interval(mins => $1))::int, \
        EXTRACT(hour FROM stu.created_at - make_interval(mins => $1))::int, \
        COALESCE(SUM(stu.requests), 0)::bigint, \
        COALESCE(SUM(stu.output_tokens), 0)::bigint \
     FROM ",
    used!(),
    " WHERE stu.created_at >= $2 AND ($3::uuid[] IS NULL OR stu.user_id = ANY($3)) \
     GROUP BY 1, 2"
);

/// `GET /sessions/stats/usage?days=30` — Overview usage analytics:
///
/// tokens-over-time buckets (each carrying its dollars), per-model breakdown,
/// and an hour-of-week activity heatmap. One round-trip set (four aggregate
/// scans of `session_token_usage`, no per-bucket queries). Scoped to the
/// caller like `session_token_stats`.
///
/// Bucketing and hour-of-week extraction are done in the caller's reporting
/// timezone: `created_at` is shifted by `tz_offset` to local wall-clock time
/// before `date_trunc`/`EXTRACT`, then day buckets are mapped back to a UTC
/// instant (same convention as `today` in [`session_token_stats`]).
///
/// Model attribution prefers the per-request `session_token_usage.model` and
/// falls back to the session's own, via the PK join `sessions.id =
/// stu.session_id`; NULL/empty models bucket under `unknown`. Missing time
/// buckets are zero-filled client-side, not in SQL.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn session_usage_analytics<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(params): Query<UsageAnalyticsParams>,
) -> Result<Json<UsageAnalytics>, AppError> {
    let owners = stats_owners(&ctx, params.users)?;
    let days = params.days.clamp(1, 365);
    let tz = params.tz_offset;
    let granularity = granularity_for_days(days);
    let since = Utc::now() - Duration::days(days);

    let bucket_rows: Vec<BucketRow> = sqlx::query_as(USAGE_BUCKETS_SQL)
        .bind(granularity)
        .bind(tz)
        .bind(since)
        .bind(&owners)
        .fetch_all(state.pool())
        .await?;
    let cost_rows: Vec<CostRow> = sqlx::query_as(USAGE_COST_SQL)
        .bind(granularity)
        .bind(tz)
        .bind(since)
        .bind(&owners)
        .fetch_all(state.pool())
        .await?;
    let mut usd_by_bucket = cost_by_bucket(cost_rows);
    let model_rows: Vec<ModelRow> =
        sqlx::query_as(USAGE_MODELS_SQL).bind(since).bind(&owners).fetch_all(state.pool()).await?;
    let heat_rows: Vec<HeatRow> = sqlx::query_as(USAGE_HEATMAP_SQL)
        .bind(tz)
        .bind(since)
        .bind(&owners)
        .fetch_all(state.pool())
        .await?;

    let cast = |v: i64| u64::try_from(v).unwrap_or(0);
    let buckets = bucket_rows
        .into_iter()
        .map(|(bucket, input, output, cache_read, cache_creation)| UsageBucket {
            cost_usd: usd_by_bucket.remove(&bucket).unwrap_or(0.0),
            bucket: bucket.to_rfc3339(),
            input: cast(input),
            output: cast(output),
            cache_read: cast(cache_read),
            cache_creation: cast(cache_creation),
        })
        .collect();
    let models = model_rows
        .into_iter()
        .map(|(model, input, output, cache_read, messages)| ModelUsage {
            model,
            input: cast(input),
            output: cast(output),
            cache_read: cast(cache_read),
            messages: cast(messages),
        })
        .collect();
    let heatmap = heat_rows
        .into_iter()
        .map(|(dow, hour, messages, output)| HeatmapCell {
            dow: dow as u8,
            hour: hour as u8,
            messages: cast(messages),
            output: cast(output),
        })
        .collect();

    Ok(Json(UsageAnalytics { granularity: granularity.into(), buckets, models, heatmap }))
}

#[cfg(test)]
mod tests {
    use super::{
        SignalRow, bucket_counts, cost_by_bucket, day_start_for_offset, granularity_for_days,
    };
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use serde_json::json;

    fn priced_catalog() -> serde_json::Value {
        json!([{
            "model": "claude-x",
            "price_input_per_mtok": 3.0,
            "price_cached_input_per_mtok": 0.3,
            "price_output_per_mtok": 15.0
        }])
    }

    #[test]
    fn cost_by_bucket_prices_each_row_against_its_own_catalog_and_sums_per_bucket() {
        let day = Utc.with_ymd_and_hms(2026, 7, 15, 0, 0, 0).unwrap();
        let other = day + Duration::days(1);
        let rows = vec![
            (day, Some("claude-x"), Some(priced_catalog()), 1_000_000, 0, 0),
            (day, Some("claude-x"), Some(priced_catalog()), 0, 100_000, 1_000_000),
            (day, Some("tokenless"), Some(priced_catalog()), 5_000_000, 5_000_000, 0),
            (day, Some("claude-x"), None, 5_000_000, 5_000_000, 0),
            (day, None, Some(priced_catalog()), 5_000_000, 5_000_000, 0),
            (other, Some("claude-x"), Some(priced_catalog()), 0, 1_000_000, 0),
        ]
        .into_iter()
        .map(|(bucket, model, catalog, input, output, cache_read)| {
            (bucket, model.map(str::to_owned), catalog, input, output, cache_read)
        })
        .collect();
        let by = cost_by_bucket(rows);
        assert_eq!(by.len(), 2);
        assert!((by[&day] - (3.0 + 1.5 + 0.3)).abs() < 1e-9, "{by:?}");
        assert!((by[&other] - 15.0).abs() < 1e-9, "{by:?}");
    }

    fn row(status: &str, ended: bool, tempo: Option<&str>, state: Option<&str>) -> SignalRow {
        let (tempo, state) = (tempo.map(Into::into), state.map(Into::into));
        (status.into(), ended, tempo, state, None, None, false, None)
    }

    #[test]
    fn a_session_that_asks_counts_as_needs_input_like_in_the_list() {
        let count = |ended: bool, tempo: &str, asks: bool, outcome: Option<&str>| {
            let mut asking = row("active", ended, Some(tempo), None);
            (asking.6, asking.7) = (asks, outcome.map(Into::into));
            bucket_counts(&[asking])
        };
        assert_eq!(count(false, "active", true, None), (0, 1), "a prompt while it works");
        assert_eq!(count(true, "active", true, None), (0, 0), "nobody takes that answer");
        for said in ["needs_input", "failed"] {
            assert_eq!(count(false, "idle", false, Some(said)), (0, 1), "{said}");
            assert_eq!(count(false, "active", false, Some(said)), (1, 0), "{said}, and went on");
        }
        assert_eq!(count(false, "idle", false, Some("result")), (0, 0));
    }

    #[test]
    fn live_count_matches_the_list_working_bucket() {
        let rows = vec![
            row("active", false, Some("active"), None),
            row("active", false, None, Some("working")),
            row("active", false, None, None),
            row("active", false, Some("blocked"), None),
            row("active", false, None, Some("idle")),
            row("ended", false, Some("active"), None),
            row("active", true, Some("blocked"), None),
            row("draft", false, None, None),
        ];
        assert_eq!(bucket_counts(&rows), (3, 1));
    }

    #[test]
    fn soft_limited_rows_count_as_needs_input_not_working() {
        let mut limited = row("active", false, Some("active"), Some("working"));
        limited.5 = Some("rate-limited".into());
        assert_eq!(bucket_counts(&[limited]), (0, 1));
    }

    #[test]
    fn cost_by_bucket_is_empty_without_rows() {
        assert!(cost_by_bucket(Vec::new()).is_empty());
    }

    /// A user with one priced anthropic credential and two sessions that each
    /// burned the same tokens two days ago: only `priced` holds a token bound
    /// to that credential. Returns the user and the two session ids.
    async fn seed_priced_and_tokenless_sessions(
        pool: &sqlx::PgPool,
        at: DateTime<Utc>,
    ) -> (uuid::Uuid, String, String) {
        use uuid::Uuid;

        let uid = Uuid::new_v4();
        let machine = Uuid::new_v4();
        let priced = format!("cost-agg-{uid}-priced");
        let tokenless = format!("cost-agg-{uid}-tokenless");
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("cost-agg-{uid}"))
            .bind(format!("hcost-{uid}"))
            .execute(pool)
            .await
            .expect("insert user");
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(uid)
            .bind(format!("mcost-{machine}"))
            .execute(pool)
            .await
            .expect("insert machine");
        let account: Uuid =
            sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
                .bind(uid)
                .bind(format!("cost-account-{uid}"))
                .fetch_one(pool)
                .await
                .expect("insert account");
        let provider: Uuid = sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider, models) \
             VALUES ($1, $2, 'anthropic', $3) RETURNING id",
        )
        .bind(uid)
        .bind(account)
        .bind(priced_catalog())
        .fetch_one(pool)
        .await
        .expect("insert provider");
        for sid in [&priced, &tokenless] {
            sqlx::query(
                "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, model) \
                 VALUES ($1, $2, $2, $3, '/w', 'archived', 'claude-x')",
            )
            .bind(sid)
            .bind(machine)
            .bind(uid)
            .execute(pool)
            .await
            .expect("insert session");
            sqlx::query(
                "INSERT INTO session_token_usage (session_id, message_id, model, input_tokens, \
                 output_tokens, cache_read_tokens, cache_creation_tokens, created_at) \
                 VALUES ($1, $2, 'claude-x', 400000, 100000, 1000000, 600000, $3)",
            )
            .bind(sid)
            .bind(format!("{sid}-m1"))
            .bind(at)
            .execute(pool)
            .await
            .expect("insert usage");
        }
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
        )
        .bind(format!("hash-{}", Uuid::new_v4()))
        .bind(&priced)
        .bind(provider)
        .execute(pool)
        .await
        .expect("insert token");
        (uid, priced, tokenless)
    }

    async fn remove_seeded(pool: &sqlx::PgPool, uid: uuid::Uuid, sessions: &[&str]) {
        for sid in sessions {
            sqlx::query("DELETE FROM session_tokens WHERE session_id = $1")
                .bind(sid)
                .execute(pool)
                .await
                .expect("cleanup tokens");
            sqlx::query("DELETE FROM sessions WHERE id = $1")
                .bind(sid)
                .execute(pool)
                .await
                .expect("cleanup session");
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(uid)
            .execute(pool)
            .await
            .expect("cleanup user");
    }

    #[tokio::test]
    async fn usage_cost_over_db() {
        use super::{CostRow, USAGE_COST_SQL};

        let Some(url) = cctui_server_kernel::test_support::db_url("usage_cost_over_db") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");

        let midday = Utc::now().date_naive().and_hms_opt(12, 0, 0).expect("midday").and_utc()
            - Duration::days(2);
        let (uid, priced, tokenless) = seed_priced_and_tokenless_sessions(&pool, midday).await;

        let rows: Vec<CostRow> = sqlx::query_as(USAGE_COST_SQL)
            .bind("day")
            .bind(0_i32)
            .bind(Utc::now() - Duration::days(30))
            .bind(vec![uid])
            .fetch_all(&pool)
            .await
            .expect("cost query");
        let got = cost_by_bucket(rows)
            .iter()
            .find(|(b, _)| b.date_naive() == midday.date_naive())
            .map_or(0.0, |(_, v)| *v);
        assert!(
            (got - 4.8).abs() < 1e-9,
            "only the session with a priced catalog counts, got {got}"
        );

        remove_seeded(&pool, uid, &[&priced, &tokenless]).await;
    }

    #[test]
    fn the_timezone_ctes_stay_materialized() {
        for cte in ["WITH zone AS MATERIALIZED (", "), boundaries AS MATERIALIZED ("] {
            assert!(
                super::SESSION_COUNTS_SQL.contains(cte),
                "`{cte}` was dropped: pg_timezone_names goes back to eight scans per call, which \
                 no correctness test can see"
            );
        }
    }

    #[tokio::test]
    async fn session_calendar_counts_over_db() {
        let Some(url) =
            cctui_server_kernel::test_support::db_url("session_calendar_counts_over_db")
        else {
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("test database");
        let mut tx = pool.begin().await.unwrap();
        // Temporary tables isolate the exact production query from shared fixtures.
        sqlx::raw_sql(
            "CREATE TEMP TABLE machines (id uuid, user_id uuid) ON COMMIT DROP;
             CREATE TEMP TABLE sessions (machine_uuid uuid, status text, registered_at timestamptz) ON COMMIT DROP;
             INSERT INTO machines VALUES
                ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000011'),
                ('00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000022');
             INSERT INTO sessions
                SELECT '00000000-0000-0000-0000-000000000001'::uuid, 'archived', '2026-10-26 00:00Z'::timestamptz
                FROM generate_series(1, 30);
             INSERT INTO sessions VALUES
                ('00000000-0000-0000-0000-000000000001', 'active', '2026-10-24 22:00Z'),
                ('00000000-0000-0000-0000-000000000001', 'active', '2026-10-25 22:59:59Z'),
                ('00000000-0000-0000-0000-000000000001', 'active', '2026-09-30 22:00Z'),
                ('00000000-0000-0000-0000-000000000001', 'active', '2026-09-30 21:59:59Z'),
                ('00000000-0000-0000-0000-000000000002', 'active', '2026-10-26 01:00Z');"
        ).execute(&mut *tx).await.unwrap();
        let owner = uuid::Uuid::from_u128(17);
        let now = Utc.with_ymd_and_hms(2026, 10, 26, 12, 0, 0).unwrap();
        for (uid, timezone, expected) in [
            // Monday following the DST change: yesterday lasted 25 hours.
            (Some(owner), "Europe/Paris", (34, 30, 30, 2, 30, 33)),
            (None, "Europe/Paris", (35, 30, 31, 2, 31, 34)),
            (Some(owner), "UTC", (34, 30, 30, 1, 30, 32)),
            (Some(owner), "unknown/timezone", (34, 30, 30, 1, 30, 32)),
            (Some(uuid::Uuid::from_u128(99)), "Europe/Paris", (0, 0, 0, 0, 0, 0)),
        ] {
            let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(super::SESSION_COUNTS_SQL)
                .bind(uid.map(|id| vec![id]))
                .bind(timezone)
                .bind(now)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert_eq!(counts, expected, "timezone={timezone}, owner={uid:?}");
        }
        for (users, total) in [(vec![17, 34], 35), (vec![34], 1), (vec![34, 99], 1)] {
            let users: Vec<_> = users.into_iter().map(uuid::Uuid::from_u128).collect();
            let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(super::SESSION_COUNTS_SQL)
                .bind(&users)
                .bind("UTC")
                .bind(now)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert_eq!(counts.0, total, "{users:?}");
        }
        // New year, month and week boundaries are independent calendar periods.
        sqlx::raw_sql(
            "TRUNCATE sessions; INSERT INTO sessions VALUES
            (NULL, 'archived', '2026-12-31 23:00Z'),
            (NULL, 'active', '2026-12-31 22:59:59Z'),
            (NULL, 'active', '2026-12-27 23:00Z'),
            (NULL, 'active', '2026-12-27 22:59:59Z');",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(super::SESSION_COUNTS_SQL)
            .bind(None::<Vec<uuid::Uuid>>)
            .bind("Europe/Paris")
            .bind(Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap())
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(counts, (4, 1, 1, 1, 3, 1));
        tx.rollback().await.unwrap();
    }

    #[test]
    fn only_an_admin_chooses_whose_stats_are_shown() {
        use crate::auth::{AuthContext, Scope};
        let (me, other) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
        let ctx = |scope| AuthContext {
            user_id: me,
            key_id: me,
            machine_id: None,
            scopes: [scope].into(),
            expires_at: None,
        };
        let owners = |scope, users| {
            super::stats_owners(&ctx(scope), users).map_err(|refused| refused.status())
        };
        let forbidden = Err(axum::http::StatusCode::FORBIDDEN);
        assert_eq!(owners(Scope::Read, Some(vec![other])), forbidden);
        assert_eq!(owners(Scope::Read, Some(vec![me, other])), forbidden);
        assert_eq!(owners(Scope::Read, None), Ok(Some(vec![me])));
        assert_eq!(owners(Scope::Admin, Some(vec![other])), Ok(Some(vec![other])));
        assert_eq!(owners(Scope::Admin, None), Ok(None));
    }

    #[test]
    fn users_are_a_comma_separated_list_of_ids() {
        let parse = |users: &str| {
            serde_json::from_value::<super::TokenStatsParams>(json!({ "users": users }))
                .map(|p| p.users)
        };
        let id = uuid::Uuid::from_u128(1);
        assert_eq!(parse("").unwrap(), None);
        assert_eq!(parse(&format!("{id}, {id}")).unwrap(), Some(vec![id, id]));
        assert!(parse("alice").is_err());
    }

    #[test]
    fn granularity_hourly_for_short_ranges() {
        assert_eq!(granularity_for_days(1), "hour");
        assert_eq!(granularity_for_days(2), "hour");
        assert_eq!(granularity_for_days(3), "day");
        assert_eq!(granularity_for_days(30), "day");
    }

    // SQL aggregation test: needs a migrated Postgres. Point
    // DATABASE_URL/TEST_DATABASE_URL at one and it runs; otherwise it skips.
    // Exercises the exact handler query strings (the USAGE_*_SQL consts) for
    // day bucketing, per-model grouping (incl. NULL model → 'unknown'), and
    // hour-of-week heatmap extraction.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn usage_aggregation_over_db() {
        use super::{USAGE_BUCKETS_SQL, USAGE_HEATMAP_SQL, USAGE_MODELS_SQL};
        use sqlx::Row as _;

        let Some(url) = cctui_server_kernel::test_support::db_url("usage_aggregation_over_db")
        else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");

        let prefix = "cct707-agg";
        let cleanup = |p: sqlx::PgPool| async move {
            sqlx::query("DELETE FROM sessions WHERE id LIKE $1")
                .bind(format!("{prefix}-%"))
                .execute(&p)
                .await
                .expect("cleanup");
        };
        cleanup(pool.clone()).await;

        let seed = |n: i64,
                    model: Option<&'static str>,
                    at: DateTime<Utc>,
                    input: i64,
                    output: i64,
                    cache_read: i64,
                    cache_creation: i64| {
            let pool = pool.clone();
            async move {
                let sid = format!("{prefix}-s{n}");
                sqlx::query(
                    "INSERT INTO sessions (id, machine_id, working_dir, status, model) \
                     VALUES ($1, 'test-machine', '/tmp', 'active', $2) \
                     ON CONFLICT (id) DO UPDATE SET model = EXCLUDED.model",
                )
                .bind(&sid)
                .bind(model)
                .execute(&pool)
                .await
                .expect("insert session");
                sqlx::query(
                    "INSERT INTO session_token_usage (session_id, message_id, input_tokens, \
                     output_tokens, cache_read_tokens, cache_creation_tokens, created_at) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(&sid)
                .bind(format!("{prefix}-m{n}"))
                .bind(input)
                .bind(output)
                .bind(cache_read)
                .bind(cache_creation)
                .bind(at)
                .execute(&pool)
                .await
                .expect("insert usage");
            }
        };

        let now = Utc::now();
        // Anchor at midday UTC so the +2h sibling row can't cross a UTC date
        // boundary (near-midnight runs split the bucket otherwise).
        let midday = |d: DateTime<Utc>| {
            d.date_naive().and_hms_opt(12, 0, 0).expect("valid midday").and_utc()
        };
        let day_a = midday(now - Duration::days(3));
        let day_a2 = day_a + Duration::hours(2);
        let day_b = midday(now - Duration::days(5));
        // Two rows on day_a (one claude, one NULL model → 'unknown'), one on day_b.
        seed(1, Some("claude-x"), day_a, 100, 10, 5, 1).await;
        seed(2, None, day_a2, 200, 20, 0, 0).await;
        seed(3, Some("claude-x"), day_b, 50, 5, 2, 0).await;

        let since = now - Duration::days(30);
        let no_uid = Option::<Vec<uuid::Uuid>>::None;

        // Buckets: day_a merges its two rows (100+200), day_b holds 50. Other
        // rows in a shared DB are ignored by matching our known dates + totals.
        let rows = sqlx::query(USAGE_BUCKETS_SQL)
            .bind("day")
            .bind(0_i32)
            .bind(since)
            .bind(&no_uid)
            .fetch_all(&pool)
            .await
            .expect("buckets query");
        let (mut a_in, mut b_in) = (0i64, 0i64);
        for r in &rows {
            let bucket: DateTime<Utc> = r.get(0);
            let input: i64 = r.get(1);
            if bucket.date_naive() == day_a.date_naive() {
                a_in += input;
            } else if bucket.date_naive() == day_b.date_naive() {
                b_in += input;
            }
        }
        assert!(a_in >= 300, "day_a bucket must include our 300 input, got {a_in}");
        assert!(b_in >= 50, "day_b bucket must include our 50 input, got {b_in}");

        // Models: claude-x present with >=2 messages, NULL grouped under 'unknown'.
        let rows = sqlx::query(USAGE_MODELS_SQL)
            .bind(since)
            .bind(&no_uid)
            .fetch_all(&pool)
            .await
            .expect("models query");
        let (mut claude_msgs, mut unknown_msgs) = (0i64, 0i64);
        for r in &rows {
            let model: String = r.get(0);
            let messages: i64 = r.get(4);
            match model.as_str() {
                "claude-x" => claude_msgs += messages,
                "unknown" => unknown_msgs += messages,
                _ => {}
            }
        }
        assert!(claude_msgs >= 2, "claude-x should have >=2 messages, got {claude_msgs}");
        assert!(unknown_msgs >= 1, "NULL model must bucket under 'unknown'");

        // Heatmap: a cell exists at day_a's (dow, hour).
        let rows = sqlx::query(USAGE_HEATMAP_SQL)
            .bind(0_i32)
            .bind(since)
            .bind(&no_uid)
            .fetch_all(&pool)
            .await
            .expect("heatmap query");
        let want_dow: i32 = day_a.format("%w").to_string().parse().unwrap();
        let want_hour: i32 = day_a.format("%H").to_string().parse().unwrap();
        let hit = rows.iter().any(|r| {
            let dow: i32 = r.get(0);
            let hour: i32 = r.get(1);
            let messages: i64 = r.get(2);
            dow == want_dow && hour == want_hour && messages >= 1
        });
        assert!(hit, "heatmap should have a cell at dow={want_dow} hour={want_hour}");

        cleanup(pool.clone()).await;
    }

    #[test]
    fn day_start_utc_when_no_offset() {
        // 2026-06-11T09:30Z with offset 0 → midnight the same UTC day.
        let now = Utc.with_ymd_and_hms(2026, 6, 11, 9, 30, 0).unwrap();
        let start = day_start_for_offset(now, 0);
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 6, 11, 0, 0, 0).unwrap());
    }

    #[test]
    fn day_start_uses_local_midnight_west_of_utc() {
        // tz_offset +480 (UTC−8). At 2026-06-11T05:00Z it's still 2026-06-10
        // 21:00 locally, so "today" started at 2026-06-10T08:00Z (local midnight).
        let now = Utc.with_ymd_and_hms(2026, 6, 11, 5, 0, 0).unwrap();
        let start = day_start_for_offset(now, 480);
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 6, 10, 8, 0, 0).unwrap());
    }

    #[test]
    fn day_start_uses_local_midnight_east_of_utc() {
        // tz_offset −120 (UTC+2, Europe/Paris summer). At 2026-06-11T01:00Z it's
        // already 03:00 on the 11th locally, so local midnight was 2026-06-10T22:00Z.
        let now = Utc.with_ymd_and_hms(2026, 6, 11, 1, 0, 0).unwrap();
        let start = day_start_for_offset(now, -120);
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 6, 10, 22, 0, 0).unwrap());
        // Sanity: the boundary is in the past relative to `now`.
        let _: DateTime<Utc> = start;
        assert!(start < now);
    }
}
