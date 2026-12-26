use super::*;

fn snapshot(step: i64) -> GuardStepState {
    GuardStepState { step, title: "Implement".into(), transitions: vec![3], ..Default::default() }
}

async fn db(test: &str) -> Option<(PgPool, String)> {
    let url = cctui_server_kernel::test_support::db_url(test)?;
    let pool = PgPool::connect(&url).await.expect("connect test db");
    let (uid, machine) = crate::events::tests::seed_user_machine(&pool, test).await;
    let sid = crate::events::tests::seed_session(&pool, uid, machine, Some("g")).await;
    Some((pool, sid))
}

#[tokio::test]
async fn a_replica_that_missed_the_report_reads_the_table() {
    let Some((pool, sid)) = db("guard_step_read_through").await else { return };
    let durable = Durable::new(pool.clone(), None);
    let now = Utc::now();
    save(&pool, &sid, &snapshot(2), now).await.unwrap();
    assert_eq!(get(&sid), None);
    assert_eq!(durable.lookup(&sid).await, Some(snapshot(2)));

    save(&pool, &sid, &snapshot(1), now - chrono::Duration::seconds(5)).await.unwrap();
    assert_eq!(load(&pool, &sid).await.unwrap(), Some(snapshot(2)), "an older report loses");
    save(&pool, &sid, &snapshot(3), now + chrono::Duration::seconds(5)).await.unwrap();
    assert_eq!(load(&pool, &sid).await.unwrap(), Some(snapshot(3)));

    record(sid.clone(), snapshot(3));
    durable.forget(&sid);
    assert_eq!(get(&sid), None);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while load(&pool, &sid).await.unwrap().is_some() {
        assert!(tokio::time::Instant::now() < deadline, "the forget never reached the table");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(durable.lookup(&sid).await, None);
}

#[tokio::test]
async fn an_ended_or_archived_session_stores_no_step() {
    let Some((pool, sid)) = db("guard_step_ended").await else { return };
    sqlx::query("UPDATE sessions SET ended_at = now() WHERE id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    save(&pool, &sid, &snapshot(2), Utc::now()).await.unwrap();
    assert_eq!(load(&pool, &sid).await.unwrap(), None);

    sqlx::query("UPDATE sessions SET ended_at = NULL, status = 'archived' WHERE id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    save(&pool, &sid, &snapshot(2), Utc::now()).await.unwrap();
    assert_eq!(load(&pool, &sid).await.unwrap(), None);
}

fn calls(json: serde_json::Value) -> GuardCalls {
    serde_json::from_value(json).unwrap()
}

/// Once the session is over the list comes from the newest marker in its transcript, and only then.
#[tokio::test]
async fn an_ended_session_answers_from_its_transcript() {
    let Some((pool, sid)) = db("guard_step_transcript").await else { return };
    let marker = |judged: u32| {
        serde_json::json!({ "role": "system_marker", "marker": "cctui/guard-watched", "calls": {
            "binds": true,
            "steps": [{ "step": 1, "allowed": "git log", "judged": judged, "refused": 2 }],
            "refused": [{ "step": 1, "call": "cat", "needs": "cat", "calls": 2 }],
            "again": { "step": 1, "call": "cat", "times": 3 },
        } })
    };
    let old = serde_json::json!({ "marker": "cctui/guard-watched", "watched": {} });
    for (age, payload) in [(9, marker(4)), (5, marker(7)), (1, old)] {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload, created_at) \
             VALUES ($1, 'message', $2, now() - make_interval(secs => $3))",
        )
        .bind(&sid)
        .bind(payload)
        .bind(f64::from(age))
        .execute(&pool)
        .await
        .unwrap();
    }
    assert_eq!(from_transcript(&pool, &sid).await.unwrap(), None, "it still runs");
    sqlx::query("UPDATE sessions SET ended_at = now() WHERE id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    let state = crate::state::AppState::for_test(pool.clone());
    let answer = guard_step(axum::extract::State(state), axum::extract::Path(sid)).await;
    let state = answer.unwrap().0.expect("the counts outlive the pod");
    assert!(state.exited());
    let mut kept = calls(marker(7)["calls"].clone());
    kept.again = None;
    assert_eq!(state.calls, Some(kept));
}

/// The titles of the session's notices, once there are `count` or it took too long.
async fn titles_when(pool: &PgPool, sid: &str, count: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let titles: Vec<String> =
            sqlx::query_scalar("SELECT title FROM notifications WHERE session_id = $1")
                .bind(sid)
                .fetch_all(pool)
                .await
                .unwrap();
        if titles.len() >= count || tokio::time::Instant::now() > deadline {
            return titles;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// One notice per session, step and call, however often it is reported or read, and none for
/// refusals alone.
#[tokio::test]
async fn a_call_refused_again_and_again_raises_one_notice() {
    let Some((pool, sid)) = db("guard_step_notice").await else { return };
    let machine: uuid::Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    let state = crate::state::AppState::for_test(pool.clone());
    let report = |step: i64, again: Option<(&str, u32)>| {
        let again = again.map(|(call, times)| GuardAgain { step, call: call.into(), times });
        let calls = Some(GuardCalls { binds: true, again, ..GuardCalls::default() });
        GuardStepState { calls, ..snapshot(step) }
    };
    let told = |step, again, by| {
        let (state, sid) = (&state, &sid);
        let report = report(step, again);
        async move {
            notice_stuck(state, by, sid, &report).await;
            record(sid.clone(), report);
        }
    };
    let until = |count: usize| {
        let (pool, sid) = (&pool, &sid);
        async move { titles_when(pool, sid, count).await }
    };
    told(1, None, machine).await;
    told(1, Some(("git push", 3)), uuid::Uuid::new_v4()).await;
    forget_local(&sid);
    told(1, Some(("git push", 3)), machine).await;
    until(1).await;
    assert_eq!(stuck_on(&sid).unwrap().call, "git push");
    sqlx::query("UPDATE notifications SET state = 'acted' WHERE session_id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    told(1, Some(("git push", 4)), machine).await;
    forget_local(&sid);
    told(1, Some(("git push", 5)), machine).await;
    told(2, None, machine).await;
    assert_eq!(stuck_on(&sid), None, "gone with the step");
    told(2, Some(("make", 3)), machine).await;
    until(2).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let titles = until(2).await;
    assert_eq!(titles.len(), 2, "{titles:?}");
    for call in ["git push", "make"] {
        assert!(titles.contains(&format!("Stopped by the guard: {call}")), "{titles:?}");
    }
    forget_local(&sid);
}
