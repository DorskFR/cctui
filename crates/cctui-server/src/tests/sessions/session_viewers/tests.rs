use super::*;

#[tokio::test]
async fn a_viewer_counts_until_its_socket_leaves_or_its_stamp_lapses() {
    let Some(url) = cctui_server_kernel::test_support::db_url("session_viewers") else {
        return;
    };
    let pool = PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let sid = uuid::Uuid::new_v4().to_string();
    let ids = [sid.clone()];

    assert!(!any_viewed(&pool, &ids).await.unwrap());
    assert!(state.bus.view_watch_inc(&sid));
    changed(&state, &ids).await;
    assert!(any_viewed(&pool, &ids).await.unwrap(), "an open session is viewed");

    heartbeat(&state).await;
    assert!(any_viewed(&pool, &ids).await.unwrap(), "the heartbeat keeps a held view");

    sqlx::query(
        "UPDATE session_viewers SET seen_at = now() - interval '1 minute' \
         WHERE session_id = $1",
    )
    .bind(&sid)
    .execute(&pool)
    .await
    .unwrap();
    assert!(!any_viewed(&pool, &ids).await.unwrap(), "a lapsed stamp is no viewer");
    heartbeat(&state).await;
    assert!(any_viewed(&pool, &ids).await.unwrap(), "the heartbeat re-stamps it");

    assert!(state.bus.view_watch_dec(&sid));
    closed(&state, &sid).await;
    assert!(!any_viewed(&pool, &ids).await.unwrap(), "the viewer left");

    sqlx::query("INSERT INTO session_viewers (session_id, pod) VALUES ($1, $2)")
        .bind(&sid)
        .bind(&state.presence.pod)
        .execute(&pool)
        .await
        .unwrap();
    heartbeat(&state).await;
    assert!(!any_viewed(&pool, &ids).await.unwrap(), "a row this pod no longer holds goes");
}

#[tokio::test]
async fn an_open_session_is_attended_while_somebody_is_at_one_of_its_sockets() {
    let Some(url) = cctui_server_kernel::test_support::db_url("session_viewers_attended") else {
        return;
    };
    let pool = PgPool::connect(&url).await.expect("connect test db");
    let sid = uuid::Uuid::new_v4().to_string();
    let mut state = AppState::for_test(pool.clone());
    // A heartbeat of the same pod drops what it does not hold.
    std::sync::Arc::get_mut(&mut state.presence).unwrap().pod.clone_from(&sid);
    let ids = [sid.clone()];
    let attended = async || {
        sqlx::query_scalar::<_, bool>("SELECT attended FROM session_viewers WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap()
    };

    state.bus.view_watch_inc(&sid);
    changed(&state, &ids).await;
    assert!(attended().await, "a client that says nothing");
    state.bus.view_away(&sid, true);
    changed(&state, &ids).await;
    assert!(!attended().await, "its page is hidden");
    assert!(any_viewed(&pool, &ids).await.unwrap(), "auto-archive still leaves it alone");
    state.bus.view_watch_inc(&sid);
    heartbeat(&state).await;
    assert!(attended().await, "a second client, in use");
    state.bus.view_watch_dec(&sid);
    heartbeat(&state).await;
    assert!(!attended().await, "only the hidden one is left");
    state.bus.view_away(&sid, false);
    changed(&state, &ids).await;
    assert!(attended().await, "somebody came back");
    state.bus.view_watch_dec(&sid);
    closed(&state, &sid).await;
}
