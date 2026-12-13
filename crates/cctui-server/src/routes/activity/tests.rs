use axum::extract::{Query, State};
use axum::{Extension, Json};
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use super::{
    ActivityItem, ActivityKind, ActivityPage, ActivityQuery, ActivityState, Filter, Key, RowId,
    Viewer, list_activity, page,
};
use crate::state::AppState;
use cctui_server_kernel::auth::{AuthContext, Scope};

#[test]
fn a_cursor_round_trips_for_every_kind() {
    let at = DateTime::from_timestamp_micros(1_764_000_000_123_456).unwrap();
    for (kind, id) in [
        (ActivityKind::Event, RowId::Num(42)),
        (ActivityKind::Inbox, RowId::Uuid(Uuid::new_v4())),
        (ActivityKind::Notification, RowId::Uuid(Uuid::new_v4())),
        (ActivityKind::Dispatch, RowId::Text("run.v1.with.dots".into())),
    ] {
        let key = Key { rank: 1, at, kind, id };
        assert_eq!(Key::decode(&key.encode()), Some(key));
    }
    assert_eq!(Key::decode("1.2.event.not-a-number"), None);
    assert_eq!(Key::decode("garbage"), None);
}

#[test]
fn the_query_parses_into_a_filter_and_refuses_unknown_values() {
    let f = Filter::parse(&ActivityQuery::default()).unwrap();
    assert_eq!(f.kinds, ActivityKind::ALL.to_vec());
    assert!(f.states.is_empty() && !f.problems_first && f.after.is_none());
    assert_eq!(f.limit, 50);

    let f = Filter::parse(&ActivityQuery {
        kind: Some("dispatch, event".into()),
        state: Some("failed".into()),
        q: Some("  50%_Off\\ ".into()),
        order: Some("problems".into()),
        limit: Some(10_000),
        ..ActivityQuery::default()
    })
    .unwrap();
    assert_eq!(f.kinds, [ActivityKind::Dispatch, ActivityKind::Event]);
    assert_eq!(f.states, [ActivityState::Failed]);
    assert_eq!(f.like().as_deref(), Some("%50\\%\\_off\\\\%"));
    assert!(f.problems_first);
    assert_eq!(f.limit, 200);

    for bad in [
        ActivityQuery { kind: Some("inbox,bogus".into()), ..ActivityQuery::default() },
        ActivityQuery { state: Some("dead".into()), ..ActivityQuery::default() },
        ActivityQuery { order: Some("oldest".into()), ..ActivityQuery::default() },
        ActivityQuery { cursor: Some("nope".into()), ..ActivityQuery::default() },
    ] {
        assert!(Filter::parse(&bad).is_err(), "{bad:?}");
    }
}

async fn state(name: &str) -> Option<AppState> {
    let url = crate::routes::gateway::test_db_url(name)?;
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    Some(AppState::for_test(pool))
}

fn caller(user_id: Uuid) -> AuthContext {
    AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: std::iter::once(Scope::Read).collect(),
        expires_at: None,
    }
}

struct Fixture {
    user: Uuid,
    stranger: Uuid,
    t0: DateTime<Utc>,
    lane_key: String,
    refused: String,
    dismissed: String,
}

async fn new_user(pool: &sqlx::PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(format!("activity-{id}"))
        .bind(format!("activity-key-{id}"))
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn inbox_event(
    pool: &sqlx::PgPool,
    lane: Uuid,
    user: Uuid,
    status: &str,
    body: &str,
    at: DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, status, created_at) \
         VALUES ($1, $2, 'schedule', $3, $4, $5)",
    )
    .bind(lane)
    .bind(user)
    .bind(body)
    .bind(status)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
}

async fn event(pool: &sqlx::PgPool, user: Uuid, severity: &str, summary: &str, at: DateTime<Utc>) {
    sqlx::query(
        "INSERT INTO events (kind, severity, user_id, actor, summary, occurred_at) \
         VALUES ('machine.offline', $1, $2, 'daemon', $3, $4)",
    )
    .bind(severity)
    .bind(user)
    .bind(summary)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
}

async fn notice(
    pool: &sqlx::PgPool,
    user: Uuid,
    title: &str,
    state: &str,
    decision: Option<&str>,
    at: DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO notifications (user_id, kind, title, state, decision, created_at) \
         VALUES ($1, 'run_failed', $2, $3, $4, $5)",
    )
    .bind(user)
    .bind(title)
    .bind(state)
    .bind(decision)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
}

async fn refused_dispatch(
    pool: &sqlx::PgPool,
    user: Uuid,
    name: &str,
    at: DateTime<Utc>,
) -> String {
    let id = format!("activity-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO dispatch_records (session_id, user_id, dispatcher_name, name, outcome, detail, created_at) \
         VALUES ($1, $2, 'kube', $3, 'refused', 'no capacity', $4)",
    )
    .bind(&id)
    .bind(user)
    .bind(name)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn seed(pool: &sqlx::PgPool) -> Fixture {
    let t0 = DateTime::from_timestamp(Utc::now().timestamp() - 3600, 0).unwrap();
    let min = |m: i64| t0 - Duration::minutes(m);
    let user = new_user(pool).await;
    let stranger = new_user(pool).await;
    let lane_key = format!("activity-test:{user}");
    let lane: Uuid =
        sqlx::query_scalar("INSERT INTO inbox_lanes (user_id, key) VALUES ($1, $2) RETURNING id")
            .bind(user)
            .bind(&lane_key)
            .fetch_one(pool)
            .await
            .unwrap();
    inbox_event(pool, lane, user, "dead", "deploy the docs", min(1)).await;
    event(pool, user, "error", "machine went offline", min(2)).await;
    let refused = refused_dispatch(pool, user, "nightly-build", min(3)).await;
    notice(pool, user, "Approve release", "delivered", None, min(4)).await;
    event(pool, user, "info", "machine back", min(5)).await;
    event(pool, user, "info", "machine back again", min(5)).await;
    inbox_event(pool, lane, user, "delivered", "weekly digest", min(5)).await;
    notice(pool, user, "Budget reached", "resolved", Some("dismissed"), min(6)).await;
    let dismissed = refused_dispatch(pool, user, "lint-run", min(7)).await;
    sqlx::query("INSERT INTO dispatch_record_dismissals (user_id, session_id, dismissed_at) VALUES ($1, $2, now())")
        .bind(user)
        .bind(&dismissed)
        .execute(pool)
        .await
        .unwrap();
    event(pool, stranger, "error", "someone else's machine", min(1)).await;
    notice(pool, stranger, "Not yours", "delivered", None, min(1)).await;
    refused_dispatch(pool, stranger, "nightly-build", min(1)).await;
    Fixture { user, stranger, t0, lane_key, refused, dismissed }
}

async fn cleanup(pool: &sqlx::PgPool, fx: &Fixture) {
    let users = [fx.user, fx.stranger];
    sqlx::query("DELETE FROM events WHERE user_id = ANY($1)")
        .bind(users)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind(users).execute(pool).await.unwrap();
}

fn filter(query: &ActivityQuery) -> Filter {
    Filter::parse(query).unwrap()
}

async fn all(pool: &sqlx::PgPool, fx: &Fixture, query: ActivityQuery) -> Vec<ActivityItem> {
    let viewer = Viewer { user: fx.user, owner: Some(fx.user) };
    page(pool, viewer, &filter(&query), true).await.unwrap().items
}

async fn walk(
    pool: &sqlx::PgPool,
    fx: &Fixture,
    query: &ActivityQuery,
    limit: i64,
) -> Vec<ActivityItem> {
    let viewer = Viewer { user: fx.user, owner: Some(fx.user) };
    let mut out = Vec::new();
    let mut cursor = None;
    loop {
        let q = ActivityQuery {
            kind: query.kind.clone(),
            state: query.state.clone(),
            order: query.order.clone(),
            cursor: cursor.take(),
            limit: Some(limit),
            ..ActivityQuery::default()
        };
        let ActivityPage { items, next } = page(pool, viewer, &filter(&q), true).await.unwrap();
        if next.is_some() {
            assert_eq!(
                items.len(),
                usize::try_from(limit).unwrap(),
                "a page before the last is full"
            );
        }
        out.extend(items);
        match next {
            Some(n) => cursor = Some(n),
            None => return out,
        }
        assert!(out.len() < 100, "the cursor never ends");
    }
}

fn shape(items: &[ActivityItem], t0: DateTime<Utc>) -> Vec<(i64, ActivityKind, ActivityState)> {
    items.iter().map(|i| ((t0 - i.at).num_minutes(), i.kind, i.state)).collect()
}

fn label(i: &ActivityItem) -> String {
    match i.kind {
        ActivityKind::Inbox => i.inbox.as_ref().unwrap()["body"].as_str().unwrap().to_owned(),
        ActivityKind::Dispatch => i.dispatch.as_ref().unwrap().session_id.clone(),
        ActivityKind::Event => i.event.as_ref().unwrap().summary.clone(),
        ActivityKind::Notification => i.notification.as_ref().unwrap().title.clone(),
    }
}

#[tokio::test]
async fn the_four_logs_merge_newest_first_and_cursor_pages_are_stable() {
    use ActivityKind::{Dispatch, Event, Inbox, Notification};
    use ActivityState::{Cancelled, Failed, Pending};
    let Some(state) = state("activity_merge_order").await else { return };
    let pool = &state.pool;
    let fx = seed(pool).await;

    let items = all(pool, &fx, ActivityQuery::default()).await;
    assert_eq!(
        shape(&items, fx.t0),
        [
            (1, Inbox, Failed),
            (2, Event, Failed),
            (3, Dispatch, Failed),
            (4, Notification, Pending),
            (5, Event, ActivityState::Ok),
            (5, Event, ActivityState::Ok),
            (5, Inbox, ActivityState::Ok),
            (6, Notification, Cancelled),
            (7, Dispatch, Cancelled),
        ],
        "one user's rows only, newest first, ties broken by kind then id"
    );
    assert_eq!(label(&items[4]), "machine back again", "the later id first within a kind");
    assert!(items.iter().all(|i| label(i) != "Not yours"));
    assert_eq!(label(&items[2]), fx.refused);
    assert!(items[8].dispatch.as_ref().unwrap().dismissed);

    for limit in [1, 2, 3, 4, 8, 9] {
        let pages = walk(pool, &fx, &ActivityQuery::default(), limit).await;
        assert_eq!(
            pages.iter().map(label).collect::<Vec<_>>(),
            items.iter().map(label).collect::<Vec<_>>(),
            "limit {limit}"
        );
    }
    cleanup(pool, &fx).await;
}

#[tokio::test]
async fn problems_first_lists_every_failure_before_the_rest_across_pages() {
    use ActivityKind::{Dispatch, Event, Inbox, Notification};
    use ActivityState::{Cancelled, Failed, Pending};
    let Some(state) = state("activity_problems_first").await else { return };
    let pool = &state.pool;
    let fx = seed(pool).await;

    let problems = ActivityQuery { order: Some("problems".into()), ..ActivityQuery::default() };
    let first = walk(pool, &fx, &problems, 2).await;
    assert_eq!(
        shape(&first, fx.t0),
        [
            (1, Inbox, Failed),
            (2, Event, Failed),
            (3, Dispatch, Failed),
            (4, Notification, Pending),
            (5, Event, ActivityState::Ok),
            (5, Event, ActivityState::Ok),
            (5, Inbox, ActivityState::Ok),
            (6, Notification, Cancelled),
            (7, Dispatch, Cancelled),
        ]
    );
    sqlx::query("UPDATE events SET occurred_at = $2 WHERE user_id = $1 AND severity = 'error'")
        .bind(fx.user)
        .bind(fx.t0 - Duration::minutes(30))
        .execute(pool)
        .await
        .unwrap();
    let reordered = walk(pool, &fx, &problems, 1).await;
    assert_eq!(
        shape(&reordered, fx.t0)[..4],
        [
            (1, Inbox, Failed),
            (3, Dispatch, Failed),
            (30, Event, Failed),
            (4, Notification, Pending)
        ],
        "a failure older than every other row still comes before them"
    );
    let by_time = all(pool, &fx, ActivityQuery::default()).await;
    assert_eq!(by_time.last().map(|i| (i.kind, i.state)), Some((Event, Failed)));
    cleanup(pool, &fx).await;
}

#[tokio::test]
async fn kind_state_source_text_and_date_filters_apply_on_the_server() {
    let Some(state) = state("activity_filters").await else { return };
    let pool = &state.pool;
    let fx = seed(pool).await;
    let labels = |items: Vec<ActivityItem>| {
        let mut out: Vec<String> = items.iter().map(label).collect();
        out.sort();
        out
    };
    let q = |f: fn(&mut ActivityQuery)| {
        let mut query = ActivityQuery::default();
        f(&mut query);
        query
    };

    let kinds = all(pool, &fx, q(|q| q.kind = Some("notification,dispatch".into()))).await;
    assert_eq!(kinds.len(), 4);
    assert!(
        kinds.iter().all(|i| matches!(i.kind, ActivityKind::Notification | ActivityKind::Dispatch))
    );

    let failed = all(pool, &fx, q(|q| q.state = Some("failed".into()))).await;
    assert_eq!(labels(failed), {
        let mut want =
            vec!["deploy the docs".to_owned(), "machine went offline".into(), fx.refused.clone()];
        want.sort();
        want
    });
    let cancelled = all(pool, &fx, q(|q| q.state = Some("cancelled".into()))).await;
    assert_eq!(labels(cancelled), {
        let mut want = vec!["Budget reached".to_owned(), fx.dismissed.clone()];
        want.sort();
        want
    });

    let nightly = all(pool, &fx, q(|q| q.q = Some("NIGHTLY".into()))).await;
    assert_eq!(
        labels(nightly),
        std::slice::from_ref(&fx.refused),
        "case-insensitive, one user's rows only"
    );
    let approve = all(pool, &fx, q(|q| q.q = Some("approve rel".into()))).await;
    assert_eq!(labels(approve), ["Approve release"]);
    assert!(
        all(pool, &fx, q(|q| q.q = Some("%".into()))).await.is_empty(),
        "wildcards are literal"
    );

    let by_lane = ActivityQuery { source: Some(fx.lane_key.clone()), ..ActivityQuery::default() };
    assert_eq!(labels(all(pool, &fx, by_lane).await), ["deploy the docs", "weekly digest"]);
    let by_dispatch =
        ActivityQuery { source: Some(fx.refused.clone()), ..ActivityQuery::default() };
    assert_eq!(labels(all(pool, &fx, by_dispatch).await), std::slice::from_ref(&fx.refused));

    let window = ActivityQuery {
        from: Some(fx.t0 - Duration::minutes(5)),
        to: Some(fx.t0 - Duration::minutes(2)),
        ..ActivityQuery::default()
    };
    let mins: Vec<i64> =
        all(pool, &fx, window).await.iter().map(|i| (fx.t0 - i.at).num_minutes()).collect();
    assert_eq!(mins, [3, 4, 5, 5, 5], "from is inclusive, to exclusive");

    let paged = ActivityQuery {
        kind: Some("event,inbox".into()),
        state: Some("ok".into()),
        ..ActivityQuery::default()
    };
    assert_eq!(
        walk(pool, &fx, &paged, 1).await.iter().map(label).collect::<Vec<_>>(),
        ["machine back again", "machine back", "weekly digest"]
    );
    cleanup(pool, &fx).await;
}

#[tokio::test]
async fn the_route_parses_its_query_and_leaves_inbox_out_without_automation() {
    let Some(state) = state("activity_route").await else { return };
    let fx = seed(&state.pool).await;
    let Json(body) = list_activity(
        State(state.clone()),
        Extension(caller(fx.user)),
        Query(ActivityQuery {
            kind: Some("event".into()),
            limit: Some(2),
            ..ActivityQuery::default()
        }),
    )
    .await
    .unwrap();
    assert_eq!(body.items.len(), 2);
    assert!(body.next.is_some());
    let json = serde_json::to_value(&body).unwrap();
    assert_eq!(json["items"][0]["kind"], "event");
    assert_eq!(json["items"][0]["state"], "failed");
    assert!(json["items"][0].get("inbox").is_none(), "only the row of its kind is sent");

    let bad = list_activity(
        State(state.clone()),
        Extension(caller(fx.user)),
        Query(ActivityQuery { state: Some("dead".into()), ..ActivityQuery::default() }),
    )
    .await;
    assert!(bad.is_err());

    let viewer = Viewer { user: fx.user, owner: Some(fx.user) };
    let without =
        page(&state.pool, viewer, &filter(&ActivityQuery::default()), false).await.unwrap();
    assert_eq!(without.items.len(), 7);
    assert!(without.items.iter().all(|i| i.kind != ActivityKind::Inbox));
    cleanup(&state.pool, &fx).await;
}
