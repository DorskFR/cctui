//! Lost worker jobs as items that need the user, and jobs that wait for room.

use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::worker_jobs::{NodeRoom, WorkerJobEnd, WorkerJobProgress, WorkerJobs};
use cctui_proto::api::{DispatchRequest, WorkerExit};
use cctui_proto::ws::{DispatcherFrameDown, DispatcherFrameUp};
use cctui_server_dispatch::dispatch_liveness::sweep_unlocked;
use cctui_server_dispatch::dispatchers::{
    DispatchError, DispatchHandle, DispatchSpec, Dispatcher, Registry,
};
use cctui_server_dispatch::routes::dispatch::redispatch;
use cctui_server_dispatch::store::dispatch_records as records;
use cctui_server_dispatch::worker_jobs;
use cctui_server_kernel::auth::{AuthContext, KeyKind};
use cctui_server_kernel::events::{Actor, Event, insert, kind};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::state::AppState;

const DISPATCHER: &str = "worker-jobs-stub";

/// One owner with one enrolled dispatcher.
struct Fixture {
    pool: PgPool,
    uid: Uuid,
    machine: Uuid,
    dispatcher: Uuid,
    name: String,
}

impl Fixture {
    async fn new(test: &str) -> Option<Self> {
        let url = crate::routes::gateway::test_db_url(test)?;
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let (uid, machine) = crate::events::tests::seed_user_machine(&pool, test).await;
        let name = format!("k8s-{uid}");
        let dispatcher = sqlx::query_scalar(
            "INSERT INTO dispatchers (user_id, name, kind, key_hash, key_preview) \
             VALUES ($1, $2, 'kubernetes', $3, 'wj') RETURNING id",
        )
        .bind(uid)
        .bind(&name)
        .bind(format!("dk-{uid}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        Some(Self { pool, uid, machine, dispatcher, name })
    }

    /// A forwarded job; with `registered`, its session runs too.
    async fn job(&self, payload: serde_json::Value, registered: bool) -> String {
        self.job_at(&self.name, payload, registered).await
    }

    async fn job_at(&self, name: &str, payload: serde_json::Value, registered: bool) -> String {
        let sid = if registered {
            crate::events::tests::seed_session(&self.pool, self.uid, self.machine, Some("job"))
                .await
        } else {
            Uuid::new_v4().to_string()
        };
        let req: DispatchRequest =
            serde_json::from_value(serde_json::json!({"dispatcher": name, "payload": payload}))
                .unwrap();
        let record = records::NewRecord::from_request(&sid, Some(self.uid), &req, None, None);
        records::insert(&self.pool, &record).await.unwrap();
        records::set_outcome(&self.pool, &sid, "forwarded", None).await.unwrap();
        sqlx::query(
            "INSERT INTO dispatch_handles (session_id, dispatcher_name, handle) \
             VALUES ($1, $2, $3)",
        )
        .bind(&sid)
        .bind(name)
        .bind(format!("jobs/w/{sid}"))
        .execute(&self.pool)
        .await
        .unwrap();
        sid
    }

    async fn started_ago(&self, sid: &str, minutes: i32) {
        sqlx::query(
            "UPDATE dispatch_records SET created_at = now() - make_interval(mins => $2) \
             WHERE session_id = $1",
        )
        .bind(sid)
        .bind(minutes)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn jobs(&self) -> WorkerJobs {
        worker_jobs::list(&self.pool, self.uid, Some(self.uid)).await.unwrap()
    }

    async fn lost(&self) -> Vec<String> {
        let mut ids: Vec<String> =
            self.jobs().await.needs_you.into_iter().map(|j| j.session_id).collect();
        ids.sort_unstable();
        ids
    }

    async fn notices(&self, sid: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM notifications WHERE kind = 'dispatch_failed' AND subject_id = $1",
        )
        .bind(sid)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// A server whose dispatcher answers `verdict` for a handle, and says yes
    /// to every removal, noting it in `removed`.
    fn server(
        &self,
        verdict: impl Fn(&str) -> (&'static str, Option<String>, Option<WorkerExit>) + Send + 'static,
        removed: &Arc<Mutex<Vec<String>>>,
    ) -> AppState {
        let state = AppState::for_test(self.pool.clone());
        let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(64);
        state.bus.register_dispatcher(self.dispatcher, tx);
        let (bus, removed) = (state.bus.clone(), removed.clone());
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                let (request_id, reply) = match frame {
                    DispatcherFrameDown::Status { request_id, handle } => {
                        let (state, error, worker_exit) = verdict(&handle);
                        let state = Some(state.to_owned());
                        (
                            request_id,
                            DispatcherFrameUp::StatusResult {
                                request_id,
                                handle,
                                state,
                                error,
                                worker_exit,
                            },
                        )
                    }
                    DispatcherFrameDown::Cancel { request_id, handle } => {
                        removed.lock().unwrap().push(handle.clone());
                        (
                            request_id,
                            DispatcherFrameUp::CancelResult {
                                request_id,
                                handle,
                                ok: true,
                                error: None,
                            },
                        )
                    }
                    other => panic!("unexpected {other:?}"),
                };
                bus.resolve_dispatcher_reply(request_id, reply);
            }
        });
        state
    }

    async fn forget(&self) {
        for sql in [
            "DELETE FROM dispatch_handles WHERE session_id IN \
               (SELECT session_id FROM dispatch_records WHERE user_id = $1)",
            "DELETE FROM dispatch_records WHERE user_id = $1",
            "DELETE FROM auth_keys WHERE user_id = $1",
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM machines WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            sqlx::query(sql).bind(self.uid).execute(&self.pool).await.ok();
        }
    }
}

fn asks(key: &str) -> serde_json::Value {
    serde_json::json!({"name": "Answer comments #7", "prompt": "go", "dedup_key": key})
}

/// Two servers sweeping at once, `times` over.
async fn sweep_both(one: &AppState, two: &AppState, times: usize) {
    for _ in 0..times {
        tokio::join!(sweep_unlocked(one), sweep_unlocked(two));
    }
}

#[tokio::test]
async fn a_job_killed_for_memory_an_evicted_one_and_one_that_never_started_make_one_item_each() {
    let Some(f) = Fixture::new("worker_jobs_lost").await else { return };
    let oom = f.job(asks("a"), true).await;
    let evicted = f.job(asks("b"), true).await;
    let unstarted = f.job(asks("c"), false).await;
    let signalled = f.job(asks("d"), true).await;
    f.started_ago(&oom, 14).await;
    let verdict = {
        let (oom, evicted, unstarted) = (oom.clone(), evicted.clone(), unstarted.clone());
        let signalled = signalled.clone();
        move |handle: &str| {
            let failed = |why: &str| ("failed", Some(why.to_owned()), None);
            if handle.ends_with(&oom) {
                failed("OOMKilled (memory limit 8Gi)")
            } else if handle.ends_with(&evicted) {
                failed("Evicted: The node was low on resource: memory.")
            } else if handle.ends_with(&unstarted) {
                failed("ImagePullBackOff")
            } else if handle.ends_with(&signalled) {
                let exit = WorkerExit { exit_code: Some(137), ..Default::default() };
                ("failed", Some("Job has reached the specified backoff limit".into()), Some(exit))
            } else {
                ("running", None, None)
            }
        }
    };
    let removed = Arc::default();
    let (one, two) = (f.server(verdict.clone(), &removed), f.server(verdict, &removed));
    sweep_both(&one, &two, 2).await;

    let items = f.jobs().await.needs_you;
    assert_eq!(items.len(), 4, "{items:?}");
    let of = |sid: &str| items.iter().find(|i| i.session_id == sid).unwrap();
    assert_eq!(of(&oom).end, WorkerJobEnd::OutOfMemory);
    let ran = of(&oom).after_secs.unwrap();
    assert!((14 * 60..15 * 60).contains(&ran), "{ran}");
    assert!(of(&oom).has_session);
    assert_eq!(of(&evicted).end, WorkerJobEnd::Evicted);
    assert_eq!(of(&signalled).end, WorkerJobEnd::Killed);
    assert_eq!(of(&unstarted).end, WorkerJobEnd::NeverStarted);
    assert!(!of(&unstarted).has_session);
    assert_eq!(of(&oom).rerun_blocked, None);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    for sid in [&oom, &evicted, &unstarted, &signalled] {
        assert_eq!(f.notices(sid).await, 1, "told once by two servers");
    }
    f.forget().await;
}

#[tokio::test]
async fn a_job_that_ended_normally_was_stopped_or_refused_makes_no_item() {
    let Some(f) = Fixture::new("worker_jobs_ended").await else { return };
    let done = f.job(asks("a"), true).await;
    let guard = cctui_proto::guard_step::GuardStepState { step: -1, ..Default::default() };
    sqlx::query("INSERT INTO guard_steps (session_id, state) VALUES ($1, $2)")
        .bind(&done)
        .bind(sqlx::types::Json(&guard))
        .execute(&f.pool)
        .await
        .unwrap();
    let stopped = f.job(asks("b"), true).await;
    let killed = Event::new(kind::SESSION_KILLED, Actor::User(f.uid)).session(&stopped);
    insert(&f.pool, &f.pool, killed).await.unwrap();
    let refused = f.job(asks("c"), false).await;
    records::set_outcome(&f.pool, &refused, "refused", Some("no such profile")).await.unwrap();

    let removed = Arc::default();
    let verdict = |_: &str| ("failed", Some("container exited with code 137".to_owned()), None);
    let (one, two) = (f.server(verdict, &removed), f.server(verdict, &removed));
    sweep_both(&one, &two, 2).await;
    let ended: Vec<Option<String>> =
        sqlx::query_scalar("SELECT end_reason FROM sessions WHERE id = ANY($1) ORDER BY id = $2")
            .bind([&done, &stopped].map(String::as_str))
            .bind(&stopped)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(ended, [Some("completed".to_owned()), Some("crashed".to_owned())]);
    assert_eq!(f.lost().await, Vec::<String>::new());
    f.forget().await;
}

#[derive(Default)]
struct Stub {
    started: Mutex<Vec<String>>,
    removed: Mutex<Vec<String>>,
    cannot_remove: bool,
}

#[async_trait::async_trait]
impl Dispatcher for Stub {
    fn id(&self) -> &'static str {
        DISPATCHER
    }

    async fn dispatch(&self, spec: &DispatchSpec<'_>) -> Result<DispatchHandle, DispatchError> {
        self.started.lock().unwrap().push(spec.session_id.to_owned());
        Ok(DispatchHandle {
            handle: format!("jobs/w/{}", spec.session_id),
            namespace: None,
            status: None,
            queue_position: None,
            exposure: None,
        })
    }

    async fn cancel(&self, handle: &str) -> Result<(), DispatchError> {
        if self.cannot_remove {
            return Err(DispatchError::Backend("offline".into()));
        }
        assert!(self.started.lock().unwrap().is_empty(), "removed before the new one starts");
        self.removed.lock().unwrap().push(handle.to_owned());
        Ok(())
    }
}

fn server_with(pool: &PgPool, stub: &Arc<Stub>) -> AppState {
    let mut state = AppState::for_test(pool.clone());
    state.dispatchers = Arc::new(Registry::new().with(stub.clone()));
    state
}

async fn click(
    state: &AppState,
    who: &(AuthContext, axum::http::HeaderMap),
    sid: &str,
) -> StatusCode {
    click_as(None, state, who, sid).await
}

async fn click_as(
    kind: Option<KeyKind>,
    state: &AppState,
    (ctx, headers): &(AuthContext, axum::http::HeaderMap),
    sid: &str,
) -> StatusCode {
    let (ctx, headers) = (Extension(ctx.clone()), headers.clone());
    let kind = kind.map(Extension);
    match redispatch(State(state.clone()), ctx, kind, headers, Path(sid.to_owned())).await {
        Ok((code, _)) | Err((code, _)) => code,
    }
}

async fn failed_job(f: &Fixture, key: &str) -> String {
    let sid = f.job_at(DISPATCHER, asks(key), false).await;
    records::mark_failed(&f.pool, &sid, "spawn_failed", "ImagePullBackOff").await.unwrap();
    sid
}

#[tokio::test]
async fn run_it_again_starts_exactly_one_job_and_closes_the_item() {
    let Some(f) = Fixture::new("worker_jobs_again").await else { return };
    let user = super::dispatching_key(&f.pool, f.uid).await;
    let sid = failed_job(&f, "a").await;
    assert_eq!(f.lost().await, std::slice::from_ref(&sid));
    let stub = Arc::new(Stub::default());
    let (one, two) = (server_with(&f.pool, &stub), server_with(&f.pool, &stub));

    let raced = failed_job(&f, "b").await;
    assert!(records::claim_redispatch(&f.pool, &raced).await.unwrap());
    assert!(
        !records::claim_redispatch(&f.pool, &raced).await.unwrap(),
        "two servers that both read the record as free: one of them gets it"
    );

    let codes: [StatusCode; 4] = tokio::join!(
        click(&one, &user, &sid),
        click(&one, &user, &sid),
        click(&two, &user, &sid),
        click(&two, &user, &sid),
    )
    .into();
    assert_eq!(codes.iter().filter(|c| **c == StatusCode::ACCEPTED).count(), 1, "{codes:?}");
    assert_eq!(codes.iter().filter(|c| **c == StatusCode::CONFLICT).count(), 3, "{codes:?}");
    assert_eq!(stub.started.lock().unwrap().len(), 1);
    assert_eq!(*stub.removed.lock().unwrap(), [format!("jobs/w/{sid}")]);
    assert_eq!(f.lost().await, Vec::<String>::new());
    f.forget().await;
}

#[tokio::test]
async fn a_machines_key_starts_no_freer_job_again_and_leaves_the_first_run() {
    let Some(f) = Fixture::new("worker_jobs_again_machine").await else { return };
    let user = super::dispatching_key(&f.pool, f.uid).await;
    let sid = failed_job(&f, "a").await;
    let stub = Arc::new(Stub::default());
    let state = server_with(&f.pool, &stub);
    let refused = click_as(Some(KeyKind::Machine), &state, &user, &sid).await;
    assert_eq!(refused, StatusCode::FORBIDDEN);
    assert!(stub.started.lock().unwrap().is_empty());
    assert!(stub.removed.lock().unwrap().is_empty(), "the first run is left as it was");
    assert_eq!(f.lost().await, std::slice::from_ref(&sid), "the item stays");
    assert_eq!(click(&state, &user, &sid).await, StatusCode::ACCEPTED, "for the person to tap");
    f.forget().await;
}

#[tokio::test]
async fn nothing_is_started_while_the_first_run_cannot_be_removed() {
    let Some(f) = Fixture::new("worker_jobs_unremoved").await else { return };
    let user = super::dispatching_key(&f.pool, f.uid).await;
    let sid = failed_job(&f, "a").await;
    let stub = Arc::new(Stub { cannot_remove: true, ..Default::default() });
    let state = server_with(&f.pool, &stub);
    assert_eq!(click(&state, &user, &sid).await, StatusCode::BAD_GATEWAY);
    assert!(stub.started.lock().unwrap().is_empty());
    assert_eq!(f.lost().await, [sid], "the item stays, to be tried again");
    f.forget().await;
}

#[tokio::test]
async fn the_same_job_started_by_its_trigger_closes_the_item_and_another_job_does_not() {
    let Some(f) = Fixture::new("worker_jobs_trigger").await else { return };
    let user = super::dispatching_key(&f.pool, f.uid).await;
    let sid = failed_job(&f, "a").await;
    let other = f.job_at(DISPATCHER, asks("b"), false).await;
    assert_eq!(f.lost().await, std::slice::from_ref(&sid), "same name, another job");
    let keyless = serde_json::json!({"name": "Nightly", "prompt": "sweep", "repo": "widgets"});
    let nightly = f.job_at(DISPATCHER, keyless.clone(), false).await;
    records::mark_failed(&f.pool, &nightly, "spawn_failed", "ImagePullBackOff").await.unwrap();
    let mut changed = keyless.clone();
    changed["repo"] = "gadgets".into();
    f.job_at(DISPATCHER, changed, false).await;
    assert_eq!(f.lost().await.len(), 2);

    f.job_at(DISPATCHER, asks("a"), false).await;
    f.job_at(DISPATCHER, keyless, false).await;
    assert_eq!(f.lost().await, Vec::<String>::new());

    let stub = Arc::new(Stub::default());
    let state = server_with(&f.pool, &stub);
    assert_eq!(click(&state, &user, &sid).await, StatusCode::CONFLICT, "a page not yet refreshed");
    assert!(stub.started.lock().unwrap().is_empty());

    records::mark_failed(&f.pool, &other, "spawn_failed", "ImagePullBackOff").await.unwrap();
    records::dismiss(&f.pool, f.uid, Some(f.uid), &other).await.unwrap();
    assert_eq!(f.lost().await, Vec::<String>::new(), "dismissed");
    f.forget().await;
}

#[tokio::test]
async fn a_job_waits_for_room_visibly_and_hours_without_room_make_one_item() {
    let Some(f) = Fixture::new("worker_jobs_room").await else { return };
    let sid = f.job(asks("a"), false).await;
    f.started_ago(&sid, 200).await;
    let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let verdict = {
        let (over, sid) = (over.clone(), sid.clone());
        move |handle: &str| {
            if !handle.ends_with(&sid) {
                ("running", None, None)
            } else if over.load(std::sync::atomic::Ordering::SeqCst) {
                ("failed", Some("no room for memory in 240 minutes".to_owned()), None)
            } else {
                ("queued", Some("waiting for memory since 2026-12-26T10:00:00Z".to_owned()), None)
            }
        }
    };
    let removed = Arc::default();
    let (one, two) = (f.server(verdict.clone(), &removed), f.server(verdict, &removed));
    sweep_both(&one, &two, 2).await;
    let jobs = f.jobs().await;
    assert!(jobs.needs_you.is_empty(), "{jobs:?}");
    assert_eq!(jobs.waiting.len(), 1);
    assert_eq!(jobs.waiting[0].rooms, [NodeRoom::Memory]);
    assert_eq!(jobs.waiting[0].since.to_rfc3339(), "2026-12-26T10:00:00+00:00");
    assert_eq!(jobs.waiting[0].name.as_deref(), Some("Answer comments #7"));
    assert!(removed.lock().unwrap().is_empty());

    over.store(true, std::sync::atomic::Ordering::SeqCst);
    sweep_both(&one, &two, 2).await;
    let jobs = f.jobs().await;
    assert!(jobs.waiting.is_empty());
    assert_eq!(jobs.needs_you.len(), 1);
    let item = &jobs.needs_you[0];
    assert_eq!((item.end, item.after_secs), (WorkerJobEnd::NoRoom, Some(240 * 60)));
    assert_eq!(item.rooms, [NodeRoom::Memory]);
    assert_eq!(*removed.lock().unwrap(), [format!("jobs/w/{sid}")], "it cannot start later");
    f.forget().await;
}

#[tokio::test]
async fn a_job_that_got_its_room_leaves_the_queue_and_one_that_vanished_from_it_is_an_item() {
    let Some(f) = Fixture::new("worker_jobs_vanished").await else { return };
    let runs = f.job(asks("a"), false).await;
    let vanished = f.job(asks("b"), false).await;
    for sid in [&runs, &vanished] {
        let why = Some("waiting for cpu since 2026-12-26T10:00:00Z");
        assert!(records::set_queued(&f.pool, sid, true, why).await.unwrap());
        f.started_ago(sid, 200).await;
    }
    assert_eq!(f.jobs().await.waiting.len(), 2);
    let verdict = {
        let vanished = vanished.clone();
        move |handle: &str| {
            (if handle.ends_with(&vanished) { "gone" } else { "running" }, None, None)
        }
    };
    let state = f.server(verdict, &Arc::default());
    sweep_unlocked(&state).await;
    assert!(f.jobs().await.waiting.is_empty());
    assert!(f.lost().await.is_empty(), "both have their time to report");
    sqlx::query(
        "UPDATE dispatch_records SET started_at = now() - interval '16 minutes' \
         WHERE session_id = $1",
    )
    .bind(&vanished)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(f.lost().await, [vanished]);
    f.forget().await;
}

#[tokio::test]
async fn an_item_says_how_far_the_job_got() {
    let Some(f) = Fixture::new("worker_jobs_progress").await else { return };
    let log = async |sid: &str, id: &str, command: &str, error: Option<bool>| {
        let call = serde_json::json!({"tool": "Bash", "id": id, "input": {"command": command}});
        let result = error.map(|e| {
            serde_json::json!({"kind": "tool_result", "tool_use_id": id, "is_error": e, "content": ""})
        });
        for payload in std::iter::once(call).chain(result) {
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'tool_use', $2)",
            )
            .bind(sid)
            .bind(payload)
            .execute(&f.pool)
            .await
            .unwrap();
        }
    };
    let (posted, neither, silent) =
        (f.job(asks("a"), true).await, f.job(asks("b"), true).await, f.job(asks("c"), true).await);
    log(&posted, "t1", "git push", Some(false)).await;
    log(&posted, "t2", "gh pr comment 7 --body done", None).await;
    log(&neither, "t1", "git push", Some(true)).await;
    log(&neither, "t2", "gh pr view 7", Some(false)).await;
    sqlx::query(
        "UPDATE sessions SET status = 'ended', end_reason = 'oom_killed' WHERE user_id = $1",
    )
    .bind(f.uid)
    .execute(&f.pool)
    .await
    .unwrap();
    let items = f.jobs().await.needs_you;
    let of = |sid: &str| items.iter().find(|i| i.session_id == sid).unwrap().progress;
    assert_eq!(of(&posted), WorkerJobProgress { pushed: true, posted: true, known: true });
    assert_eq!(of(&neither), WorkerJobProgress { pushed: false, posted: false, known: true });
    assert_eq!(of(&silent), WorkerJobProgress::default(), "nothing in its log to tell from");
    f.forget().await;
}

/// The route answers for its caller only.
#[tokio::test]
async fn the_list_is_the_callers_own() {
    let Some(f) = Fixture::new("worker_jobs_owner").await else { return };
    let Some(other) = Fixture::new("worker_jobs_owner_other").await else { return };
    failed_job(&f, "a").await;
    let state = AppState::for_test(f.pool.clone());
    for (fixture, want) in [(&f, 1), (&other, 0)] {
        let (ctx, _) = super::dispatching_key(&f.pool, fixture.uid).await;
        let Ok(Json(jobs)) = cctui_server_dispatch::routes::dispatch::list_worker_jobs(
            State(state.clone()),
            Extension(ctx),
        )
        .await
        else {
            panic!("listed")
        };
        assert_eq!(jobs.needs_you.len(), want);
    }
    f.forget().await;
    other.forget().await;
}
