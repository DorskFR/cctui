use cctui_server_dispatch::machine_launches as launches;
use cctui_server_kernel::commands::FailedSpawnRow;
use cctui_server_sessions::inbox::preset::{Prior, prior_launch};
use uuid::Uuid;

use super::{DEADLINE_SECS, sweep};
use crate::state::AppState;

struct Fixture {
    pool: sqlx::PgPool,
    user: Uuid,
    machine: Uuid,
}

impl Fixture {
    async fn new(url: &str) -> Self {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(url)
            .await
            .expect("connect test db");
        Self::on(pool).await
    }

    async fn on(pool: sqlx::PgPool) -> Self {
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user)
            .bind(format!("deadline-{user}"))
            .bind(format!("kh-{user}"))
            .execute(&pool)
            .await
            .unwrap();
        let machine = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(machine)
            .bind(user)
            .bind(format!("m-{machine}"))
            .bind(format!("mk-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        Self { pool, user, machine }
    }

    fn row(&self, session_id: &str) -> FailedSpawnRow {
        FailedSpawnRow {
            session_id: session_id.to_owned(),
            machine_id: self.machine,
            user_id: self.user,
            adapter_id: "claude-code".into(),
            working_dir: "/w".into(),
            name: Some("lost".into()),
            model: None,
            effort: None,
        }
    }

    async fn delivered(&self, age_secs: i64) -> (Uuid, String) {
        let command = Uuid::new_v4();
        let session = Uuid::new_v4().to_string();
        launches::prepare(&self.pool, command, self.user, &self.row(&session)).await.unwrap();
        launches::delivered(&self.pool, command).await.unwrap();
        sqlx::query(
            "UPDATE machine_launches SET updated_at = now() - $2::bigint * interval '1 second' \
             WHERE command_id = $1",
        )
        .bind(command)
        .bind(age_secs)
        .execute(&self.pool)
        .await
        .unwrap();
        (command, session)
    }

    async fn launch(&self, command: Uuid) -> (String, Option<String>) {
        sqlx::query_as("SELECT state, detail FROM machine_launches WHERE command_id = $1")
            .bind(command)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn session(&self, session: &str) -> Option<(String, Option<String>)> {
        sqlx::query_as("SELECT status, end_reason FROM sessions WHERE id = $1")
            .bind(session)
            .fetch_optional(&self.pool)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_silent_daemon_fails_the_launch_and_tells_the_requester() {
    let Some(url) = cctui_server_kernel::test_support::db_url("launch_deadline") else {
        return;
    };
    let f = Fixture::new(&url).await;
    let state = AppState::for_test(f.pool.clone());
    let mut frames = state.bus.subscribe_server();

    let (lost, lost_session) = f.delivered(DEADLINE_SECS + 30).await;
    let (fresh, fresh_session) = f.delivered(DEADLINE_SECS - 60).await;
    let (joined, joined_session) = f.delivered(DEADLINE_SECS + 30).await;
    launches::registered(&f.pool, &joined_session, &joined_session, f.machine, f.user)
        .await
        .unwrap();
    let (running, running_session) = f.delivered(DEADLINE_SECS + 30).await;
    cctui_server_sessions::routes::daemon::events::session::persist_failed_spawn(
        &f.pool,
        &f.row(&running_session),
        &cctui_proto::adapter::EndReason::Completed,
    )
    .await
    .unwrap();
    let followup_id: Uuid = sqlx::query_scalar(
        "INSERT INTO session_followup_ops (source_session_id, owner_id, idempotency_key, reason, command_id, created_at) \
         VALUES ($1, $2, $3, 'inbox', $4, now() - interval '1 hour') RETURNING id",
    )
    .bind(&running_session)
    .bind(f.user)
    .bind(lost.to_string())
    .bind(lost)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    cctui_server_kernel::commands::track_command(
        &state.pending_commands,
        lost,
        None,
        Some(f.row(&lost_session)),
    );

    sweep(&state).await;

    assert_eq!(
        f.launch(lost).await,
        ("delivery_failed".to_owned(), Some(launches::NEVER_ANSWERED.to_owned()))
    );
    assert_eq!(
        f.session(&lost_session).await,
        Some(("ended".to_owned(), Some("spawn_failed".to_owned())))
    );
    assert!(!state.pending_commands.contains_key(&lost));
    cctui_server_sessions::followup_op::sweep(&state).await;
    let followup_state = |pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, String>("SELECT state FROM session_followup_ops WHERE id=$1")
            .bind(followup_id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(followup_state(f.pool.clone()).await, "pending");
    let mut told = false;
    while let Ok(frame) = frames.try_recv() {
        if frame.json.contains(r#""type":"command_result""#)
            && frame.json.contains(&lost.to_string())
        {
            assert!(frame.json.contains(r#""ok":false"#), "{}", frame.json);
            assert!(frame.json.contains(launches::NEVER_ANSWERED), "{}", frame.json);
            assert!(frame.json.contains(&lost_session), "{}", frame.json);
            told = true;
        }
        for kept in [fresh, joined, running] {
            assert!(!frame.json.contains(&kept.to_string()), "{}", frame.json);
        }
    }
    assert!(told, "the requester hears of the lost launch");

    assert_eq!(f.launch(fresh).await, ("delivered".to_owned(), None));
    assert_eq!(f.session(&fresh_session).await, None);
    assert_eq!(f.launch(joined).await.0, "registered");
    assert_eq!(f.launch(running).await, ("delivered".to_owned(), None));

    assert_eq!(prior_launch(&f.pool, lost).await.unwrap(), Prior::Awaiting);
    let late = launches::verdict(&f.pool, lost, f.machine, f.user, true, None).await.unwrap();
    assert_eq!(late.map(|launch| launch.state), Some("accepted".to_owned()));
    launches::registered(&f.pool, &lost_session, &lost_session, f.machine, f.user).await.unwrap();
    assert_eq!(f.session(&lost_session).await, Some(("active".to_owned(), None)));
    cctui_server_sessions::followup_op::claim(&f.pool, &lost_session, Some(&lost_session)).await;
    assert_eq!(followup_state(f.pool.clone()).await, "registered");
    assert_eq!(prior_launch(&f.pool, lost).await.unwrap(), Prior::Launched(lost_session));
    let duplicate =
        launches::verdict(&f.pool, lost, f.machine, f.user, false, Some("late refusal"))
            .await
            .unwrap();
    assert!(duplicate.is_none(), "the authentic registration has already settled the launch");
}

#[tokio::test]
async fn an_authentic_registration_can_win_during_the_timeout_journal() {
    cctui_server_kernel::test_support::with_isolated_database(
        "launch_deadline_journal_race",
        |pool| async {
            crate::db::migrate(&pool, false).await.unwrap();
            registration_during_timeout(Fixture::on(pool).await).await;
        },
    )
    .await;
}

async fn registration_during_timeout(f: Fixture) {
    let (racing, racing_session) = f.delivered(DEADLINE_SECS + 30).await;
    launches::expire_delivered(&f.pool, DEADLINE_SECS, launches::NEVER_ANSWERED).await.unwrap();
    let journal = std::sync::Arc::new(HeldJournal::default());
    let journal_task = journal.clone();
    let pool = f.pool.clone();
    let row = f.row(&racing_session);
    let persist = tokio::spawn(async move {
        let reason = cctui_proto::adapter::EndReason::SpawnFailed {
            detail: launches::NEVER_ANSWERED.to_owned(),
        };
        cctui_server_sessions::lifecycle::persist_failed_spawn(&pool, &*journal_task, &row, &reason)
            .await
            .unwrap()
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), journal.entered.notified())
        .await
        .unwrap();
    assert_eq!(prior_launch(&f.pool, racing).await.unwrap(), Prior::Awaiting);
    assert_eq!(
        f.session(&racing_session).await,
        Some(("ended".to_owned(), Some("spawn_failed".to_owned())))
    );
    launches::registered(&f.pool, &racing_session, &racing_session, f.machine, f.user)
        .await
        .unwrap();
    journal.resume.notify_one();
    assert!(!persist.await.unwrap(), "an authentic registration superseded the synthetic end");
    assert_eq!(f.session(&racing_session).await, Some(("active".to_owned(), None)));
}

#[derive(Default)]
struct HeldJournal {
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

impl cctui_server_sessions::lifecycle::SessionEndJournal for HeldJournal {
    async fn before_end(
        &self,
        _pool: &sqlx::PgPool,
        _machine_id: Uuid,
        _user_id: Uuid,
        _local_id: &str,
        _reason: &cctui_proto::adapter::EndReason,
    ) -> Result<(), sqlx::Error> {
        self.entered.notify_one();
        self.resume.notified().await;
        Ok(())
    }
}
