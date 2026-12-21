use cctui_server_dispatch::machine_launches as launches;
use cctui_server_kernel::commands::FailedSpawnRow;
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

/// One test, so no second sweep in this binary settles these rows first.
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

    let late = launches::verdict(&f.pool, lost, f.machine, f.user, true, None).await.unwrap();
    assert!(late.is_none(), "a late verdict cannot revive a lost launch");
}
