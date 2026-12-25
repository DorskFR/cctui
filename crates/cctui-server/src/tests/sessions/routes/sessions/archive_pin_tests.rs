use super::{ArchiveOutcome, BatchIds, RemoveInitiator};
use axum::extract::{Path, State};
use axum::{Extension, Json};
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::state_events::Actor;
use cctui_server_sessions::undo_window::PendingTeardowns;

struct Fixture {
    pool: sqlx::PgPool,
    state: crate::state::AppState,
    uid: uuid::Uuid,
    machine: uuid::Uuid,
}

impl Fixture {
    async fn new(test: &str) -> Option<Self> {
        let url = cctui_server_kernel::test_support::db_url(test)?;
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let state = crate::state::AppState::for_test(pool.clone());
        let (uid, machine) = crate::events::tests::seed_user_machine(&pool, test).await;
        Some(Self { pool, state, uid, machine })
    }

    async fn session(&self, status: &str) -> String {
        let sid =
            crate::events::tests::seed_session(&self.pool, self.uid, self.machine, None).await;
        self.exec("UPDATE sessions SET status = $2 WHERE id = $1", &sid, status).await;
        sid
    }

    async fn followup(&self, parent: &str, status: &str) -> String {
        let sid = self.session(status).await;
        self.exec(
            "UPDATE sessions SET parent_id = $2, metadata = '{\"relation\": \"followup\"}'::jsonb \
              WHERE id = $1",
            &sid,
            parent,
        )
        .await;
        sid
    }

    async fn exec(&self, sql: &'static str, sid: &str, arg: &str) {
        sqlx::query(sql).bind(sid).bind(arg).execute(&self.pool).await.unwrap();
    }

    async fn row(&self, sid: &str) -> (String, bool, Option<String>, Option<String>) {
        sqlx::query_as(
            "SELECT status, pinned, archived_by, agent_state FROM sessions WHERE id = $1",
        )
        .bind(sid)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn archive(&self, sid: &str, force: bool) -> ArchiveOutcome {
        let outcome = super::archive_one(
            &self.state,
            sid,
            force,
            RemoveInitiator::User,
            Actor::User(self.uid),
        )
        .await
        .unwrap();
        let _ = PendingTeardowns::global().cancel(sid);
        outcome
    }

    async fn pin(&self, sid: &str) {
        super::pin_session(State(self.state.clone()), Path(sid.to_owned())).await.unwrap();
    }

    fn ctx(&self) -> AuthContext {
        AuthContext {
            user_id: self.uid,
            key_id: uuid::Uuid::new_v4(),
            machine_id: None,
            scopes: std::collections::BTreeSet::new(),
            expires_at: None,
        }
    }
}

#[tokio::test]
async fn pinning_an_archived_session_keeps_it_archived() {
    let Some(f) = Fixture::new("pin_archived_keeps_archived").await else {
        return;
    };
    let sid = f.session("active").await;
    assert_eq!(f.archive(&sid, true).await, ArchiveOutcome::Archived);

    f.pin(&sid).await;

    let (status, pinned, archived_by, _) = f.row(&sid).await;
    assert_eq!(status, "archived", "a pin never un-archives");
    assert!(pinned);
    assert_eq!(archived_by.as_deref(), Some("user"));
}

#[tokio::test]
async fn deregistering_an_archived_session_keeps_it_archived() {
    let Some(f) = Fixture::new("deregister_archived_keeps_archived").await else {
        return;
    };
    let sid = f.session("active").await;
    assert_eq!(f.archive(&sid, true).await, ArchiveOutcome::Archived);

    super::deregister(State(f.state.clone()), Path(sid.clone())).await.unwrap();

    let (status, _, archived_by, _) = f.row(&sid).await;
    assert_eq!(status, "archived");
    assert_eq!(archived_by.as_deref(), Some("user"));

    let live = f.session("active").await;
    super::deregister(State(f.state.clone()), Path(live.clone())).await.unwrap();
    assert_eq!(f.row(&live).await.0, "inactive", "a live session still goes inactive");
}

#[tokio::test]
async fn a_dead_followup_head_no_longer_holds_its_thread_in_completed() {
    let Some(f) = Fixture::new("dead_followup_head_thread").await else {
        return;
    };
    let root = f.session("ended").await;
    let first = f.followup(&root, "archived").await;
    let second = f.followup(&first, "archived").await;
    let head = f.followup(&second, "active").await;
    f.exec("UPDATE sessions SET agent_state = $2 WHERE id = $1", &head, "working").await;

    assert_eq!(f.archive(&head, true).await, ArchiveOutcome::Archived);
    assert!(PendingTeardowns::global().cancel(&root), "the root is archived in the same gesture");
    f.pin(&head).await;

    let (status, pinned, _, _) = f.row(&head).await;
    assert_eq!((status.as_str(), pinned), ("archived", true));
    let (root_status, _, root_by, _) = f.row(&root).await;
    assert_eq!(root_status, "archived", "the ended root follows its last follow-up");
    assert_eq!(root_by.as_deref(), Some("user"));
}

#[tokio::test]
async fn an_ended_root_stays_while_its_thread_has_a_live_followup_or_a_pin() {
    let Some(f) = Fixture::new("ended_root_stays").await else {
        return;
    };
    let root = f.session("ended").await;
    let live = f.followup(&root, "inactive").await;
    let leaf = f.followup(&live, "active").await;
    assert_eq!(f.archive(&leaf, true).await, ArchiveOutcome::Archived);
    assert_eq!(f.row(&root).await.0, "ended", "a live follow-up keeps the thread open");

    let pinned_root = f.session("ended").await;
    f.pin(&pinned_root).await;
    let only = f.followup(&pinned_root, "active").await;
    assert_eq!(f.archive(&only, true).await, ArchiveOutcome::Archived);
    assert_eq!(f.row(&pinned_root).await.0, "ended", "a pinned root is never swept along");
}

#[tokio::test]
async fn a_batch_archive_reports_the_pinned_ids_it_refused() {
    let Some(f) = Fixture::new("batch_archive_reports_pinned").await else {
        return;
    };
    let plain = f.session("active").await;
    let starred = f.session("active").await;
    f.pin(&starred).await;

    let Json(out) = super::archive_sessions(
        State(f.state.clone()),
        Extension(f.ctx()),
        Json(BatchIds { ids: vec![plain.clone(), starred.clone()] }),
    )
    .await
    .unwrap();
    let _ = PendingTeardowns::global().cancel(&plain);

    assert_eq!(out.archived, 1);
    assert_eq!(out.skipped_pinned, vec![starred.clone()]);
    assert_eq!(f.row(&plain).await.0, "archived");
    assert_eq!(f.row(&starred).await.0, "active");
}

#[tokio::test]
async fn unarchiving_a_torn_down_session_reads_stopped() {
    let Some(f) = Fixture::new("unarchive_torn_down_stopped").await else {
        return;
    };
    let sid = f.session("active").await;
    f.exec("UPDATE sessions SET agent_state = $2 WHERE id = $1", &sid, "working").await;
    assert_eq!(f.archive(&sid, true).await, ArchiveOutcome::Archived);
    sqlx::query(
        "UPDATE events SET occurred_at = now() - interval '1 hour' \
          WHERE session_id = $1 AND kind = 'session.archived'",
    )
    .bind(&sid)
    .execute(&f.pool)
    .await
    .unwrap();
    f.exec("UPDATE sessions SET agent_state = $2 WHERE id = $1", &sid, "working").await;

    super::unarchive_session(State(f.state.clone()), Extension(f.ctx()), Path(sid.clone()))
        .await
        .unwrap();

    let (status, _, archived_by, agent_state) = f.row(&sid).await;
    assert_eq!(status, "inactive");
    assert_eq!(archived_by, None);
    assert_eq!(agent_state.as_deref(), Some("stopped"), "no process is left to be working");
}

/// The machine changed hands: its new owner cannot open the old sessions, so
/// they are not listed for him, and a batch does not reach them.
#[tokio::test]
async fn a_session_of_another_user_is_neither_listed_nor_archived_in_a_batch() {
    let Some(f) = Fixture::new("foreign_session_not_listed").await else {
        return;
    };
    let (mine, theirs) = (f.session("active").await, f.session("active").await);
    let (other, _) = crate::events::tests::seed_user_machine(&f.pool, "foreign_owner").await;
    sqlx::query("UPDATE sessions SET user_id = $2 WHERE id = $1")
        .bind(&theirs)
        .bind(other)
        .execute(&f.pool)
        .await
        .unwrap();

    let response = super::list_sessions(
        State(f.state.clone()),
        Extension(f.ctx()),
        None,
        axum::extract::Query(super::ListParams { include_archived: true }),
        axum::http::HeaderMap::new(),
    )
    .await
    .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: cctui_proto::api::SessionListResponse = serde_json::from_slice(&body).unwrap();
    let listed: Vec<&str> = list.sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(listed, [mine.as_str()]);

    let ids = [mine.clone(), theirs];
    let owned = cctui_server_kernel::store::sessions::visible_session_ids(&f.pool, &ids, f.uid);
    assert_eq!(owned.await.unwrap(), [mine]);
}

#[tokio::test]
async fn the_session_list_returns_an_archived_sessions_archive_time() {
    let Some(f) = Fixture::new("list_returns_archived_at").await else {
        return;
    };
    let sid = f.session("active").await;
    assert_eq!(f.archive(&sid, true).await, ArchiveOutcome::Archived);
    let archived_at: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT archived_at FROM sessions WHERE id = $1")
            .bind(&sid)
            .fetch_one(&f.pool)
            .await
            .unwrap();

    let response = super::list_sessions(
        State(f.state.clone()),
        Extension(f.ctx()),
        None,
        axum::extract::Query(super::ListParams { include_archived: true }),
        axum::http::HeaderMap::new(),
    )
    .await
    .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: cctui_proto::api::SessionListResponse = serde_json::from_slice(&body).unwrap();
    let item = list.sessions.iter().find(|s| s.id == sid).expect("the archived session is listed");
    assert_eq!(item.archived_at, Some(archived_at));
}
