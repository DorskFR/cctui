//! Privacy scan: re-apply the caller's effective scrub list to their stored
//! `stream_events` as a background job.
//!
//! The sweep takes minutes over a real history, so the HTTP layer only starts,
//! polls and cancels it. Job state lives in `privacy_scan_jobs` rather than in
//! the starting pod's memory: the server runs behind a load balancer, so a
//! progress poll or a cancel routinely lands on a different replica than the
//! worker. The database is the rendez-vous point — the worker heartbeats
//! progress into the row and reads `cancel_requested` back out once per batch.
//!
//! Samples are stored and returned, so they never carry a credential: the
//! redactor masks the value side of every match before it leaves memory.
//!
//! Regex work runs on `spawn_blocking`; apply-mode writes go out one
//! transaction per batch, and the progress counters only advance after that
//! transaction commits, so a cancel can never leave a row half-written or
//! reported as changed when it was not.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::routes::settings::secret_scrub_of;

pub mod local;

pub use cctui_proto::api::privacy_scan::{
    PrivacyScanJob, RescrubRequest, ScanCategory, ScanSample,
};

/// id-keyset batch size for the sweep.
const BATCH: i64 = 500;

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct StoredSamples {
    pub samples: Vec<ScanSample>,
    pub examined: usize,
    pub with_value: usize,
}

impl StoredSamples {
    fn merge(&mut self, other: &cctui_crypto::redact::CategorySamples) {
        self.examined += other.examined;
        self.with_value += other.with_value;
        for s in &other.samples {
            if self.samples.len() >= cctui_crypto::redact::SAMPLES_PER_CATEGORY {
                break;
            }
            self.samples.push(ScanSample {
                text: s.text.clone(),
                context: s.context.clone(),
                value_follows: s.value_follows,
            });
        }
    }

    const fn looks_like_identifiers(&self) -> bool {
        self.examined >= 3 && self.with_value * 2 < self.examined
    }
}

type JobRow = (
    Uuid,
    String,
    bool,
    bool,
    Option<i64>,
    i64,
    i64,
    i64,
    Value,
    Value,
    Option<String>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<Value>,
    Option<Vec<String>>,
    Option<chrono::DateTime<chrono::Utc>>,
);

/// sqlx 0.9 takes only `&'static str`, so the shared column list is spliced at
/// compile time instead of being formatted in.
macro_rules! job_query {
    ($tail:literal) => {
        concat!(
            "SELECT id, status, dry_run, cancel_requested, rows_total, rows_scanned, ",
            "rows_changed, substitutions, by_category, samples, error, created_at, ",
            "finished_at, local_transcripts, session_ids, since FROM privacy_scan_jobs ",
            $tail
        )
    };
}

/// A `running` row whose worker died with its pod is reaped after this, so a
/// lost pod cannot wedge the user's one-scan-at-a-time slot.
const REAP_STALE: &str = "UPDATE privacy_scan_jobs \
     SET status = 'failed', error = 'interrupted', finished_at = now() \
     WHERE user_id = $1 AND status = 'running' \
       AND updated_at < now() - interval '10 minutes'";

#[must_use]
pub fn to_job(row: JobRow) -> PrivacyScanJob {
    let (
        id,
        status,
        dry_run,
        cancel_requested,
        rows_total,
        rows_scanned,
        rows_changed,
        substitutions,
        by_category,
        samples,
        error,
        created_at,
        finished_at,
        local_transcripts,
        session_ids,
        since,
    ) = row;
    let by_category: BTreeMap<String, i64> =
        serde_json::from_value(by_category).unwrap_or_default();
    let samples: BTreeMap<String, StoredSamples> =
        serde_json::from_value(samples).unwrap_or_default();
    let builtin: std::collections::BTreeSet<&str> =
        cctui_crypto::redact::builtin_categories().into_iter().map(|(c, _)| c).collect();
    let mut categories: Vec<ScanCategory> = by_category
        .iter()
        .map(|(category, &count)| {
            let s = samples.get(category);
            ScanCategory {
                category: category.clone(),
                count,
                samples: s.map(|s| s.samples.clone()).unwrap_or_default(),
                identifier_warning: !builtin.contains(category.as_str())
                    && s.is_some_and(StoredSamples::looks_like_identifiers),
            }
        })
        .collect();
    categories.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.category.cmp(&b.category)));
    PrivacyScanJob {
        id: id.to_string(),
        status,
        dry_run,
        cancel_requested,
        rows_total,
        rows_scanned,
        rows_changed,
        substitutions,
        by_category,
        categories,
        error,
        created_at,
        finished_at,
        local_transcripts: local::summarize(local_transcripts),
        session_ids,
        since,
    }
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn load(pool: &PgPool, id: Uuid) -> Result<Option<PrivacyScanJob>, sqlx::Error> {
    let row: Option<JobRow> =
        sqlx::query_as(job_query!("WHERE id = $1")).bind(id).fetch_optional(pool).await?;
    Ok(row.map(to_job))
}

fn db_error(e: &sqlx::Error) -> StatusCode {
    tracing::error!("privacy scan db error: {e}");
    StatusCode::INTERNAL_SERVER_ERROR
}

/// What an apply may touch: exactly what its preview showed. The originals are
/// not recoverable, so anything newer or found otherwise needs a new preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    /// [`patterns_hash`] of the preview.
    pub patterns: String,
    /// The newest event there was at the preview.
    pub last_event: i64,
    /// The machines whose transcripts the preview scanned.
    pub machines: Vec<String>,
}

/// Names the detectors a scan used: the version for the built-in ones, then a
/// hash of the user's patterns.
#[must_use]
pub fn patterns_hash(user: &[(String, String)]) -> String {
    let hash = Sha256::digest(serde_json::json!(user).to_string());
    format!("{} {}", env!("CARGO_PKG_VERSION"), hex::encode(hash))
}

type Refused = (StatusCode, Json<Value>);

/// Why an apply is not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No finished preview of this user is named.
    NoPreview,
    PatternsChanged,
    /// Another version of cctui made the preview, with other built-in detectors.
    Updated,
    Running,
}

impl Refusal {
    fn of(seen: &str, now: &str) -> Option<Self> {
        let version = |hash: &str| hash.split(' ').next().map(str::to_owned);
        if seen == now {
            None
        } else if version(seen) == version(now) {
            Some(Self::PatternsChanged)
        } else {
            Some(Self::Updated)
        }
    }

    const fn texts(self) -> (&'static str, &'static str) {
        match self {
            Self::NoPreview => ("preview_missing", "an apply names a finished preview"),
            Self::PatternsChanged => {
                ("preview_patterns", "the patterns changed since the preview, scan again")
            }
            Self::Updated => ("preview_updated", "cctui was updated, preview again"),
            Self::Running => ("scan_running", "another scan is running"),
        }
    }

    fn response(self) -> Refused {
        let (code, error) = self.texts();
        let body = Json(serde_json::json!({ "error": error, "code": code }));
        (StatusCode::CONFLICT, body)
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn user_patterns(pool: &PgPool, user_id: Uuid) -> Result<Vec<(String, String)>, sqlx::Error> {
    let data = cctui_server_kernel::store::settings::user_settings(pool, user_id)
        .await?
        .unwrap_or(Value::Null);
    Ok(secret_scrub_of(&data).patterns.into_iter().map(|p| (p.name, p.regex)).collect())
}

/// The job that applies the finished preview `preview`.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn applying(
    pool: &PgPool,
    user_id: Uuid,
    preview: Option<&str>,
) -> Result<Result<JobSpec, Refusal>, sqlx::Error> {
    type Seen =
        (Option<Vec<String>>, Option<chrono::DateTime<chrono::Utc>>, String, i64, Option<Value>);
    let Some(preview) = preview.and_then(|id| Uuid::parse_str(id).ok()) else {
        return Ok(Err(Refusal::NoPreview));
    };
    let seen: Option<Seen> = sqlx::query_as(
        "SELECT session_ids, since, patterns_hash, last_event_id, local_transcripts \
           FROM privacy_scan_jobs \
          WHERE id = $1 AND user_id = $2 AND dry_run AND status = 'completed' \
            AND patterns_hash IS NOT NULL AND last_event_id IS NOT NULL",
    )
    .bind(preview)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let Some((session_ids, since, patterns, last_event, machines)) = seen else {
        return Ok(Err(Refusal::NoPreview));
    };
    let now = patterns_hash(&user_patterns(pool, user_id).await?);
    if let Some(refusal) = Refusal::of(&patterns, &now) {
        return Ok(Err(refusal));
    }
    let machines = local::scanned(machines);
    let bound = Some(Bound { patterns, last_event, machines });
    let id = Uuid::new_v4();
    Ok(Ok(JobSpec { id, user_id, dry_run: false, session_ids, since, bound }))
}

/// `POST /api/v1/settings/rescrub`: start a scan and return its job id
/// immediately. One scan per user at a time.
///
/// An apply names its preview and rewrites what that one covered. Without one,
/// or when the patterns changed since, it is refused with 409.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn start<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<RescrubRequest>,
) -> Result<Json<PrivacyScanJob>, Refused> {
    let db_error =
        |e: sqlx::Error| (db_error(&e), Json(serde_json::json!({ "error": "database error" })));
    reap_stale(state.pool(), ctx.user_id).await.map_err(db_error)?;
    let spec = if req.dry_run {
        let (session_ids, since) = (req.session_ids, req.since);
        let id = Uuid::new_v4();
        JobSpec { id, user_id: ctx.user_id, dry_run: true, session_ids, since, bound: None }
    } else {
        applying(state.pool(), ctx.user_id, req.preview.as_deref())
            .await
            .map_err(db_error)?
            .map_err(Refusal::response)?
    };

    let id = spec.id;
    let inserted = sqlx::query(
        "INSERT INTO privacy_scan_jobs (id, user_id, dry_run, session_ids, since, status) \
         VALUES ($1, $2, $3, $4, $5, 'running') ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(ctx.user_id)
    .bind(spec.dry_run)
    .bind(spec.session_ids.as_deref())
    .bind(spec.since)
    .execute(state.pool())
    .await
    .map_err(db_error)?;
    if inserted.rows_affected() == 0 {
        return Err(Refusal::Running.response());
    }

    let worker_state = state.clone();
    tokio::spawn(async move { run(worker_state, spec).await });

    let job = load(state.pool(), id).await.map_err(db_error)?;
    let gone = || (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "no such scan" })));
    job.map(Json).ok_or_else(gone)
}

/// `GET /api/v1/settings/rescrub`: the caller's most recent scan, so a browser
/// that navigated away re-attaches to a job still running on some replica.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn latest<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Option<PrivacyScanJob>>, StatusCode> {
    reap_stale(state.pool(), ctx.user_id).await.map_err(|e| db_error(&e))?;
    let row: Option<JobRow> =
        sqlx::query_as(job_query!("WHERE user_id = $1 ORDER BY created_at DESC LIMIT 1"))
            .bind(ctx.user_id)
            .fetch_optional(state.pool())
            .await
            .map_err(|e| db_error(&e))?;
    Ok(Json(row.map(to_job)))
}

/// `POST /api/v1/settings/rescrub/cancel`: ask the worker — wherever it runs —
/// to stop. It notices within one batch.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn cancel<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Option<PrivacyScanJob>>, StatusCode> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "UPDATE privacy_scan_jobs SET cancel_requested = true \
         WHERE user_id = $1 AND status = 'running' RETURNING id",
    )
    .bind(ctx.user_id)
    .fetch_optional(state.pool())
    .await
    .map_err(|e| db_error(&e))?;
    let Some(id) = id else { return Ok(Json(None)) };
    load(state.pool(), id).await.map(Json).map_err(|e| db_error(&e))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn reap_stale(pool: &PgPool, user_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(REAP_STALE).bind(user_id).execute(pool).await?;
    Ok(())
}

pub struct JobSpec {
    pub id: Uuid,
    pub user_id: Uuid,
    pub dry_run: bool,
    pub session_ids: Option<Vec<String>>,
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    /// Every apply has one, a preview none.
    pub bound: Option<Bound>,
}

/// What [`prepare`] settled before anything is read or rewritten.
struct Ready {
    patterns: Vec<(String, String)>,
    last_event: i64,
}

#[derive(Default)]
struct Progress {
    rows_scanned: i64,
    rows_changed: i64,
    substitutions: i64,
    by_category: BTreeMap<String, i64>,
    samples: BTreeMap<String, StoredSamples>,
    /// Rows an apply could not write; they still hold what was found.
    left: usize,
    /// Rows without search text since the apply.
    unsearchable: usize,
}

/// What became of the rows of one batch.
#[derive(Default)]
struct Applied {
    /// Rows that still hold what was found.
    left: Vec<i64>,
    unsearchable: usize,
}

impl Progress {
    fn add(&mut self, outcome: &BatchOutcome, applied: &Applied) {
        let left = &applied.left;
        self.rows_scanned += outcome.scanned;
        self.left += left.len();
        self.unsearchable += applied.unsearchable;
        for (id, hits) in &outcome.hits {
            if left.contains(id) {
                continue;
            }
            self.rows_changed += 1;
            for (cat, c) in hits {
                let c = i64::try_from(*c).unwrap_or(i64::MAX);
                *self.by_category.entry(cat.clone()).or_insert(0) += c;
                self.substitutions += c;
            }
        }
        for (cat, s) in &outcome.samples {
            self.samples.entry(cat.clone()).or_default().merge(s);
        }
    }
}

/// How a sweep ended, how many rows it could not mask, and how many it left
/// out of the search.
struct Swept {
    status: &'static str,
    left: usize,
    unsearchable: usize,
}

impl Swept {
    const fn new(status: &'static str, progress: &Progress) -> Self {
        Self { status, left: progress.left, unsearchable: progress.unsearchable }
    }

    /// The status and the note the job is stored with.
    fn closing(&self) -> (&'static str, Option<String>) {
        let mut notes = Vec::new();
        let failed = self.status == "completed" && self.left > 0;
        if failed {
            notes.push(format!("{} messages could not be masked, run the scan again", self.left));
        }
        if self.unsearchable > 0 {
            notes
                .push(format!("{} masked messages are missing from the search", self.unsearchable));
        }
        let note = (!notes.is_empty()).then(|| notes.join("; "));
        (if failed { "failed" } else { self.status }, note)
    }
}

struct BatchOutcome {
    scanned: i64,
    updates: Vec<(i64, Value)>,
    /// What was found in each row of `updates`, by category.
    hits: Vec<(i64, BTreeMap<String, usize>)>,
    samples: BTreeMap<String, cctui_crypto::redact::CategorySamples>,
    cursor: i64,
}

/// Scan one batch off the async executor: ~70 regexes over 500 payloads is CPU
/// work that would otherwise stall the runtime it shares with every request.
fn scan_batch(
    rows: Vec<(i64, Value)>,
    patterns: &cctui_crypto::redact::CompiledPatterns,
    want_samples: bool,
) -> BatchOutcome {
    let mut out = BatchOutcome {
        scanned: 0,
        updates: Vec::new(),
        hits: Vec::new(),
        samples: BTreeMap::new(),
        cursor: 0,
    };
    for (id, mut payload) in rows {
        out.cursor = id;
        out.scanned += 1;
        let user = cctui_crypto::redact::mask_user_json(
            &mut payload,
            &cctui_crypto::redact::UserLiterals::new(),
        );
        if want_samples {
            cctui_crypto::redact::collect_samples(&payload, patterns, &mut out.samples);
        }
        let mut hits = cctui_crypto::redact::redact_json_stats(&mut payload, patterns);
        if user > 0 {
            *hits.entry(cctui_crypto::redact::USER_CATEGORY.to_owned()).or_insert(0) += user;
        }
        if hits.is_empty() {
            continue;
        }
        out.hits.push((id, hits));
        out.updates.push((id, payload));
    }
    out
}

const SET_SQL: &str = "UPDATE stream_events SET payload = u.payload \
                       FROM UNNEST($1::bigint[], $2::jsonb[]) AS u (id, payload) \
                       WHERE stream_events.id = u.id";

/// Pauses between the attempts to rebuild search text.
const REINDEX_DELAYS: [Duration; 3] =
    [Duration::ZERO, Duration::from_secs(1), Duration::from_secs(4)];

/// Write one batch of redacted payloads. A single statement is its own
/// transaction, so a cancel between batches leaves whole rows behind, never a
/// partially rewritten one.
///
/// The old search text goes first: a failure later on leaves a message that is
/// not found, never one that is found by its secret.
#[tracing::instrument(target = "otel", skip_all)]
async fn apply_batch<S: SessionsContext>(state: &S, updates: &[(i64, Value)]) -> Applied {
    let pool = state.pool();
    if updates.is_empty() {
        return Applied::default();
    }
    let ids: Vec<i64> = updates.iter().map(|(id, _)| *id).collect();
    if let Err(e) = sqlx::query("DELETE FROM search_chunks WHERE event_id = ANY($1)")
        .bind(&ids)
        .execute(pool)
        .await
    {
        tracing::warn!("privacy scan could not clear the search text: {e}");
        return Applied { left: ids, unsearchable: 0 };
    }
    let left = write_batch(pool, &ids, updates).await;
    for delay in REINDEX_DELAYS {
        tokio::time::sleep(delay).await;
        match state.reindex(&ids).await {
            Ok(()) => return Applied { left, unsearchable: 0 },
            Err(e) => tracing::warn!("privacy scan search reindex failed: {e}"),
        }
    }
    Applied { left, unsearchable: ids.len() }
}

#[tracing::instrument(target = "otel", skip_all)]
async fn write_batch(pool: &PgPool, ids: &[i64], updates: &[(i64, Value)]) -> Vec<i64> {
    let payloads: Vec<Value> = updates.iter().map(|(_, p)| p.clone()).collect();
    let Err(e) = sqlx::query(SET_SQL).bind(ids).bind(&payloads).execute(pool).await else {
        return Vec::new();
    };
    // A redacted payload can collide with an existing redacted row on a dedup
    // index, which aborts the whole statement; retry row by row.
    tracing::warn!("privacy scan batch update fell back to per-row: {e}");
    let mut left = Vec::new();
    for (id, payload) in updates {
        if let Err(e) = write_row(pool, *id, payload).await {
            tracing::warn!(id, "privacy scan update failed: {e}");
            left.push(*id);
        }
    }
    left
}

/// The unique indexes that hold the content of a row: a violation of one says
/// that the same row is stored already. No other may lead to a deletion.
const SAME_ROW: [&str; 2] = ["stream_events_dedup_turn_idx", "stream_events_dedup_line_idx"];

/// Where the redacted row is stored already, the original is a second copy of
/// it that still holds the secret, so it goes.
async fn write_row(pool: &PgPool, id: i64, payload: &Value) -> Result<(), sqlx::Error> {
    let written = sqlx::query("UPDATE stream_events SET payload = $1 WHERE id = $2")
        .bind(payload)
        .bind(id)
        .execute(pool)
        .await;
    match written {
        Err(sqlx::Error::Database(db))
            if db.is_unique_violation()
                && db.constraint().is_some_and(|index| SAME_ROW.contains(&index)) =>
        {
            sqlx::query("DELETE FROM stream_events WHERE id = $1").bind(id).execute(pool).await?;
        }
        written => {
            written?;
        }
    }
    Ok(())
}

async fn save_progress(pool: &PgPool, id: Uuid, p: &Progress) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE privacy_scan_jobs SET rows_scanned = $2, rows_changed = $3, substitutions = $4, \
         by_category = $5, samples = $6, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(p.rows_scanned)
    .bind(p.rows_changed)
    .bind(p.substitutions)
    .bind(serde_json::to_value(&p.by_category).unwrap_or_else(|_| serde_json::json!({})))
    .bind(serde_json::to_value(&p.samples).unwrap_or_else(|_| serde_json::json!({})))
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn cancel_requested(pool: &PgPool, id: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT cancel_requested FROM privacy_scan_jobs WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[tracing::instrument(target = "otel", skip_all)]
async fn finish(pool: &PgPool, id: Uuid, status: &str, error: Option<String>) {
    if let Err(e) = sqlx::query(
        "UPDATE privacy_scan_jobs SET status = $2, error = $3, finished_at = now(), \
         updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(error)
    .execute(pool)
    .await
    {
        tracing::error!("privacy scan could not record terminal state: {e}");
    }
}

/// Drive one job to a terminal state. Public so a test can await the sweep
/// instead of racing the spawned task.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn run<S: SessionsContext>(state: S, spec: JobSpec) {
    let outcome = match prepare(state.pool(), &spec).await {
        Ok(ready) => sweep_with_local(&state, &spec, ready).await,
        Err(e) => Err(e),
    };
    match outcome {
        Ok(swept) => {
            let (status, note) = swept.closing();
            finish(state.pool(), spec.id, status, note).await;
        }
        Err(e) => {
            tracing::error!("privacy scan failed: {e}");
            finish(state.pool(), spec.id, "failed", Some(e.to_string())).await;
        }
    }
}

/// Settles the patterns and the newest event of a job, and notes them on a
/// preview for its apply. An apply whose patterns changed ends here.
#[tracing::instrument(target = "otel", skip_all)]
async fn prepare(pool: &PgPool, spec: &JobSpec) -> Result<Ready, SweepError> {
    let patterns = user_patterns(pool, spec.user_id).await?;
    let hash = patterns_hash(&patterns);
    if !spec.dry_run {
        let bound = spec.bound.as_ref().filter(|b| b.patterns == hash);
        let last_event =
            bound.ok_or("the patterns changed since the preview, scan again")?.last_event;
        return Ok(Ready { patterns, last_event });
    }
    let last_event: i64 = sqlx::query_scalar("SELECT COALESCE(max(id), 0) FROM stream_events")
        .fetch_one(pool)
        .await?;
    sqlx::query(
        "UPDATE privacy_scan_jobs SET patterns_hash = $2, last_event_id = $3 WHERE id = $1",
    )
    .bind(spec.id)
    .bind(hash)
    .bind(last_event)
    .execute(pool)
    .await?;
    Ok(Ready { patterns, last_event })
}

#[tracing::instrument(target = "otel", skip_all)]
async fn sweep_with_local<S: SessionsContext>(
    state: &S,
    spec: &JobSpec,
    ready: Ready,
) -> Result<Swept, SweepError> {
    let only = spec.bound.as_ref().map(|b| b.machines.as_slice());
    let local = local::start(state, spec.id, spec.user_id, spec.dry_run, only).await?;
    let outcome = sweep(state, spec, ready).await;
    let Some(mut running) = local else { return outcome };
    if matches!(outcome, Ok(Swept { status: "completed", .. }))
        && local::wait(state.pool(), spec.id, &mut running).await
    {
        return outcome;
    }
    local::abort(state.pool(), spec.id, running).await;
    outcome.map(|swept| match swept.status {
        "completed" => Swept { status: "cancelled", ..swept },
        _ => swept,
    })
}

type SweepError = Box<dyn std::error::Error + Send + Sync>;

#[tracing::instrument(target = "otel", skip_all)]
async fn sweep<S: SessionsContext>(
    state: &S,
    spec: &JobSpec,
    ready: Ready,
) -> Result<Swept, SweepError> {
    let Ready { patterns: user, last_event } = ready;
    // The defaults always apply on an explicit re-scrub, regardless of the live
    // `secretScrubEnabled` toggle.
    let patterns = Arc::new(
        tokio::task::spawn_blocking(move || {
            cctui_crypto::redact::compile(true, &user, &cctui_crypto::vault_key())
        })
        .await
        .unwrap_or_else(|_| cctui_crypto::redact::CompiledPatterns::disabled()),
    );

    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM stream_events se JOIN sessions s ON s.id = se.session_id \
         WHERE s.user_id = $1 \
           AND ($2::text[] IS NULL OR se.session_id = ANY($2)) \
           AND ($3::timestamptz IS NULL OR se.created_at >= $3) AND se.id <= $4",
    )
    .bind(spec.user_id)
    .bind(spec.session_ids.as_deref())
    .bind(spec.since)
    .bind(last_event)
    .fetch_one(state.pool())
    .await?;
    sqlx::query("UPDATE privacy_scan_jobs SET rows_total = $2, updated_at = now() WHERE id = $1")
        .bind(spec.id)
        .bind(total)
        .execute(state.pool())
        .await?;

    let mut progress = Progress::default();
    let mut cursor: i64 = 0;
    loop {
        if cancel_requested(state.pool(), spec.id).await {
            save_progress(state.pool(), spec.id, &progress).await?;
            return Ok(Swept::new("cancelled", &progress));
        }
        let rows: Vec<(i64, Value)> = sqlx::query_as(
            "SELECT se.id, se.payload FROM stream_events se \
             JOIN sessions s ON s.id = se.session_id \
             WHERE s.user_id = $1 AND se.id > $2 AND se.id <= $6 \
               AND ($3::text[] IS NULL OR se.session_id = ANY($3)) \
               AND ($4::timestamptz IS NULL OR se.created_at >= $4) \
             ORDER BY se.id LIMIT $5",
        )
        .bind(spec.user_id)
        .bind(cursor)
        .bind(spec.session_ids.as_deref())
        .bind(spec.since)
        .bind(BATCH)
        .bind(last_event)
        .fetch_all(state.pool())
        .await?;
        let fetched = i64::try_from(rows.len()).unwrap_or(i64::MAX);
        if fetched == 0 {
            break;
        }

        let p = Arc::clone(&patterns);
        let dry_run = spec.dry_run;
        let outcome = tokio::task::spawn_blocking(move || scan_batch(rows, &p, dry_run))
            .await
            .map_err(|e| format!("scan worker panicked: {e}"))?;
        cursor = outcome.cursor;

        let left = if spec.dry_run {
            Applied::default()
        } else {
            apply_batch(state, &outcome.updates).await
        };
        progress.add(&outcome, &left);
        save_progress(state.pool(), spec.id, &progress).await?;

        if fetched < BATCH {
            break;
        }
    }
    save_progress(state.pool(), spec.id, &progress).await?;
    let cancelled = cancel_requested(state.pool(), spec.id).await;
    let status = if cancelled { "cancelled" } else { "completed" };
    Ok(Swept::new(status, &progress))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_stored_tagged_span_is_rescrubbed_with_no_detector_enabled() {
        let rows = vec![
            (1, json!({"role": "user", "text": "pw <Redacted>hunter2-xyz</REDACTED> ok"})),
            (2, json!({"role": "user", "text": "nothing here"})),
            (3, json!({"role": "user", "text": "already [REDACTED:user] ok"})),
        ];
        let none = cctui_crypto::redact::CompiledPatterns::disabled();
        let out = super::scan_batch(rows, &none, true);
        assert_eq!(out.scanned, 3);
        let user = cctui_crypto::redact::USER_CATEGORY.to_owned();
        assert_eq!(out.hits, vec![(1, [(user, 1)].into())]);
        let masked = json!({"role": "user", "text": "pw [REDACTED:user] ok"});
        assert_eq!(out.updates, vec![(1, masked)]);
    }

    #[test]
    fn a_row_that_could_not_be_written_is_not_counted_as_masked() {
        let found = |n| std::collections::BTreeMap::from([("github_token".to_owned(), n)]);
        let outcome = super::BatchOutcome {
            scanned: 3,
            updates: Vec::new(),
            hits: vec![(1, found(2)), (2, found(5))],
            samples: std::collections::BTreeMap::new(),
            cursor: 3,
        };
        let mut progress = super::Progress::default();
        progress.add(&outcome, &super::Applied { left: vec![2], unsearchable: 3 });
        assert_eq!((progress.rows_scanned, progress.rows_changed, progress.left), (3, 1, 1));
        assert_eq!(progress.substitutions, 2);
        assert_eq!(progress.by_category.get("github_token"), Some(&2));
    }

    fn stored_machine(report: &serde_json::Value) -> serde_json::Value {
        json!([{"machine_id": "m-1", "machine_name": "laptop", "state": "scanned",
                "reason": null, "detail": null, "report": report}])
    }

    #[test]
    fn a_machine_report_stored_before_the_unmasked_counts_loads_with_zeroes() {
        let legacy = json!({"dry_run": false, "files_scanned": 4, "files_changed": 1,
            "files_read_only": 0, "files_live": 0, "files_busy": 0, "files_failed": 0,
            "lines_changed": 2, "substitutions": 3, "by_category": {"github_token": 3},
            "samples": {}});
        let local = super::local::summarize(Some(stored_machine(&legacy))).expect("parses");
        let report = local.machines[0].report.as_ref().expect("report");
        assert_eq!((report.lines_unfit, report.values_left), (0, 0));
        assert!(!report.open_files_unknown);
        assert_eq!(local.substitutions, 3);
    }

    #[test]
    fn the_unmasked_counts_of_a_daemon_report_reach_the_job_view() {
        let report = cctui_proto::api::privacy_scan::TranscriptAuditReport {
            files_scanned: 4,
            lines_unfit: 1,
            values_left: 5,
            open_files_unknown: true,
            ..Default::default()
        };
        let stored = stored_machine(&serde_json::to_value(&report).unwrap());
        let local = super::local::summarize(Some(stored)).expect("parses");
        assert_eq!(local.machines[0].report.as_ref(), Some(&report));
        let view = serde_json::to_value(&local).unwrap();
        let wire = &view["machines"][0]["report"];
        assert_eq!((&wire["lines_unfit"], &wire["values_left"]), (&json!(1), &json!(5)));
        assert_eq!(wire["open_files_unknown"], json!(true));
        assert_eq!(local.substitutions, 0, "values left are never counted as masked");
    }

    #[test]
    fn what_an_apply_could_not_do_is_part_of_its_result() {
        let closing =
            |status, left, unsearchable| super::Swept { status, left, unsearchable }.closing();
        assert_eq!(closing("completed", 0, 0), ("completed", None));
        let (status, note) = closing("completed", 0, 7);
        assert_eq!(status, "completed", "they are masked");
        assert!(note.unwrap().starts_with("7 masked messages are missing"));
        let (status, note) = closing("completed", 2, 7);
        assert_eq!(status, "failed");
        assert!(note.unwrap().contains("; 7 masked"));
        assert_eq!(closing("cancelled", 2, 0), ("cancelled", None));
    }

    #[test]
    fn a_refusal_tells_an_update_from_changed_patterns() {
        use super::Refusal;
        assert_eq!(Refusal::of("0.36.0 aa", "0.36.0 aa"), None);
        assert_eq!(Refusal::of("0.36.0 aa", "0.36.0 bb"), Some(Refusal::PatternsChanged));
        assert_eq!(Refusal::of("0.35.0 aa", "0.36.0 aa"), Some(Refusal::Updated));
    }

    #[test]
    fn the_hash_tells_patterns_apart() {
        let list = |pairs: &[(&str, &str)]| {
            let pairs = pairs.iter().map(|(n, r)| ((*n).to_owned(), (*r).to_owned()));
            super::patterns_hash(&pairs.collect::<Vec<_>>())
        };
        assert_eq!(list(&[("a", "x")]), list(&[("a", "x")]));
        assert_ne!(list(&[("a", "x")]), list(&[("a", "x.*")]));
        assert_ne!(list(&[("a", "x")]), list(&[]));
        assert_ne!(list(&[("ab", "c")]), list(&[("a", "bc")]));
    }
}
