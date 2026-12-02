use cctui_proto::api::limit_reset::LimitResetEntry;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    DEFAULT_WARN_DAYS, Owner, Stage, clamp_warn_days, due, notice, notify_due, path, stage,
};
use crate::notify::dispatcher::Target;
use crate::notify::store::{self, Edge, NotificationRecord, Routing};

const DAY: i64 = 86_400;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-03T12:00:00Z").unwrap().with_timezone(&Utc)
}

fn entry(id: &str, expires_at: Option<DateTime<Utc>>) -> LimitResetEntry {
    LimitResetEntry {
        kind: "claude",
        id: id.to_owned(),
        title: Some("Full reset".to_owned()),
        restores: vec!["five_hour".to_owned(), "seven_day".to_owned(), "seven_day_opus".to_owned()],
        expires_at: expires_at.map(|t| t.to_rfc3339()),
        resets_left: Some(2),
        requires_limit: Some(true),
        usable: false,
        unusable_reason: None,
    }
}

#[test]
fn stage_covers_the_window_the_last_day_and_expiry() {
    assert_eq!(stage(8 * DAY, 7), None);
    assert_eq!(stage(7 * DAY, 7), Some(Stage::Soon));
    assert_eq!(stage(DAY + 1, 7), Some(Stage::Soon));
    assert_eq!(stage(DAY, 7), Some(Stage::Imminent));
    assert_eq!(stage(1, 7), Some(Stage::Imminent));
    assert_eq!(stage(0, 7), None);
    assert_eq!(stage(-5, 7), None);
}

#[test]
fn a_wide_window_notices_only_its_first_week() {
    assert_eq!(stage(30 * DAY, 30), Some(Stage::Soon));
    assert_eq!(stage(24 * DAY, 30), Some(Stage::Soon));
    assert_eq!(stage(23 * DAY + 1, 30), Some(Stage::Soon));
    assert_eq!(stage(23 * DAY, 30), None);
    assert_eq!(stage(10 * DAY, 30), None);
    assert_eq!(stage(DAY / 2, 30), Some(Stage::Imminent));
    assert_eq!(stage(DAY + 1, 1), None);
}

#[test]
fn due_skips_the_at_wall_program_undated_and_expired_entries() {
    let entries = [
        entry("juniper_tide", Some(now() + Duration::days(2))),
        entry("undated", None),
        entry("gone", Some(now() - Duration::hours(1))),
        entry("far", Some(now() + Duration::days(20))),
        entry("soon", Some(now() + Duration::days(3))),
        entry("today", Some(now() + Duration::hours(5))),
    ];
    let got: Vec<(&str, Stage)> =
        due(&entries, now(), 7).iter().map(|d| (d.entry.id.as_str(), d.stage)).collect();
    assert_eq!(got, [("soon", Stage::Soon), ("today", Stage::Imminent)]);
}

#[test]
fn warn_days_read_from_settings_are_clamped() {
    assert_eq!(clamp_warn_days(None), DEFAULT_WARN_DAYS);
    assert_eq!(clamp_warn_days(Some(&json!("x"))), DEFAULT_WARN_DAYS);
    assert_eq!(clamp_warn_days(Some(&json!(14.7))), 14);
    assert_eq!(clamp_warn_days(Some(&json!(0))), 1);
    assert_eq!(clamp_warn_days(Some(&json!(500))), 60);
}

#[test]
fn the_notice_names_the_account_and_links_to_limit_resets() {
    let owner = Owner { user_id: Uuid::nil(), account_id: Uuid::nil(), name: "work".into() };
    let provider = Uuid::max();
    let entries = [entry("grant-1", Some(now() + Duration::hours(50)))];
    let d = due(&entries, now(), 7).remove(0);
    let n = notice(&owner, provider, &d, now());
    assert_eq!(n.title, "work: limit reset expires in 2d2h");
    assert_eq!(
        n.body.as_deref(),
        Some("Full reset · refills 5h + weekly · use at a limit · 2 claims left")
    );
    assert_eq!(n.severity, "info");
    let target = Target {
        subject_kind: n.subject_kind.as_deref(),
        subject_id: n.subject_id.as_deref(),
        ..Target::default()
    };
    assert_eq!(
        target.path(),
        Some(format!("/accounts/{}?provider={provider}&page=resets", Uuid::nil()))
    );
    assert_eq!(path("no-separator"), None);
}

async fn db(name: &str) -> Option<PgPool> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    Some(sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap())
}

async fn seed(pool: &PgPool, settings: Option<Value>) -> (Uuid, Uuid) {
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(user)
        .bind(format!("resets-{user}"))
        .bind(format!("resets-key-{user}"))
        .execute(pool)
        .await
        .unwrap();
    if let Some(data) = settings {
        sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
            .bind(user)
            .bind(data)
            .execute(pool)
            .await
            .unwrap();
    }
    let account: Uuid =
        sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, 'work') RETURNING id")
            .bind(user)
            .fetch_one(pool)
            .await
            .unwrap();
    let provider = sqlx::query_scalar(
        "INSERT INTO account_providers (user_id, account_id, provider) \
         VALUES ($1, $2, 'anthropic') RETURNING id",
    )
    .bind(user)
    .bind(account)
    .fetch_one(pool)
    .await
    .unwrap();
    (user, provider)
}

async fn sweep(
    pool: &PgPool,
    provider: Uuid,
    entries: &[LimitResetEntry],
    at: DateTime<Utc>,
) -> Vec<NotificationRecord> {
    notify_due(pool, Routing::default(), provider, entries, at).await.unwrap()
}

async fn notices(pool: &PgPool, user: Uuid) -> Vec<NotificationRecord> {
    sqlx::query_as("SELECT * FROM notifications WHERE user_id = $1 ORDER BY created_at")
        .bind(user)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn entering_the_window_sends_one_notice_then_a_second_a_day_before_expiry() {
    let Some(pool) = db("limit_reset_stages").await else { return };
    let (user, provider) = seed(&pool, None).await;
    let start = now();
    let entries = [entry("grant-1", Some(start + Duration::days(10)))];

    assert!(sweep(&pool, provider, &entries, start).await.is_empty(), "outside the window");

    let entered = start + Duration::days(4);
    let first = sweep(&pool, provider, &entries, entered).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, "limit_reset");
    assert_eq!(first[0].subject_kind.as_deref(), Some("limit_reset"));
    assert!(sweep(&pool, provider, &entries, entered + Duration::hours(6)).await.is_empty());
    assert!(sweep(&pool, provider, &entries, start + Duration::days(8)).await.is_empty());

    let last_day = start + Duration::days(9) + Duration::hours(2);
    let second = sweep(&pool, provider, &entries, last_day).await;
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].severity, "high");
    assert!(sweep(&pool, provider, &entries, last_day + Duration::hours(1)).await.is_empty());

    assert_eq!(notices(&pool, user).await.len(), 2);
}

#[tokio::test]
async fn a_dismissed_notice_is_never_sent_again() {
    let Some(pool) = db("limit_reset_dismissed").await else { return };
    let (user, provider) = seed(&pool, None).await;
    let entries = [entry("credit-1", Some(now() + Duration::days(3)))];

    let sent = sweep(&pool, provider, &entries, now()).await;
    assert_eq!(sent.len(), 1);
    let dismissed = store::transition(&pool, sent[0].id, Edge::Dismiss).await.unwrap().unwrap();
    assert!(dismissed.applied);

    assert!(sweep(&pool, provider, &entries, now() + Duration::hours(1)).await.is_empty());
    let all = notices(&pool, user).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].state, "resolved");
}

#[tokio::test]
async fn the_owner_threshold_sets_the_window() {
    let Some(pool) = db("limit_reset_threshold").await else { return };
    let (_, wide) = seed(&pool, Some(json!({ "limitResetWarnDays": 14 }))).await;
    let (_, default) = seed(&pool, None).await;
    let entries = [entry("grant-1", Some(now() + Duration::days(12)))];

    assert_eq!(sweep(&pool, wide, &entries, now()).await.len(), 1);
    assert!(sweep(&pool, default, &entries, now()).await.is_empty());
}

#[tokio::test]
async fn an_unknown_credential_sends_nothing() {
    let Some(pool) = db("limit_reset_unknown").await else { return };
    let entries = [entry("grant-1", Some(now() + Duration::days(2)))];
    assert!(sweep(&pool, Uuid::new_v4(), &entries, now()).await.is_empty());
}
