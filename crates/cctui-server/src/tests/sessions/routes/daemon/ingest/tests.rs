use base64::Engine;
use serde_json::json;
use sha2::Digest;

use super::*;
use cctui_server_sessions::routes::daemon::test_support::{
    drop_machines, seed_machine, seed_owned_session,
};

#[tokio::test]
async fn ingest_inserts_without_search_text_and_the_row_is_found_through_its_chunks() {
    for sql in [INSERT_ONE_SQL, INSERT_MANY_SQL] {
        assert!(!sql.contains("search_text"), "{sql}");
    }
    let Some(url) = cctui_server_kernel::test_support::db_url("ingest_chunks_only") else {
        return;
    };
    let pool = crate::db::connect(&url).await.expect("connect test db");
    let (uid, mid) = seed_machine(&pool, "ingest_chunks_only").await;
    let sid = seed_owned_session(&pool, uid, mid).await;
    let payload = |text: &str| json!({ "role": "assistant", "text": text });
    let row = |text: &str| NewEvent::unchunked(&sid, "message", payload(text), None);
    let batched = insert_events(&pool, mid, uid, vec![row("a batched quokka line")])
        .await
        .expect("batched insert");
    let single =
        insert_event(&pool, mid, uid, row("a single quokka line")).await.expect("single insert");
    let ids: Vec<i64> = batched.into_iter().chain([single]).map(|s| s.expect("new row")).collect();
    let chunked: Vec<cctui_server_kernel::search_types::Chunked> = ids
        .iter()
        .zip(["a batched quokka line", "a single quokka line"])
        .map(|(&event_id, text)| cctui_server_kernel::search_types::Chunked {
            event_id,
            session_id: sid.clone(),
            bodies: cctui_server_search::chunk_event("claude-code", "message", payload(text)),
        })
        .collect();
    cctui_server_search::insert_chunks(&pool, &chunked).await.expect("chunks");
    let found: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT event_id FROM search_chunks \
         WHERE session_id = $1 AND body ILIKE '%quokka%' ORDER BY event_id",
    )
    .bind(&sid)
    .fetch_all(&pool)
    .await
    .expect("search");
    assert_eq!(found, ids);

    sqlx::query("DELETE FROM stream_events WHERE session_id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .ok();
    drop_machines(&pool, &[sid], &[(uid, mid)]).await;
}

/// A connection that opens while the database is unwell must not go on without
/// its settings, its masking or its marks. A session-private table of the same
/// name makes one load fail and leaves the others alone.
#[tokio::test]
async fn a_connection_whose_first_loads_fail_is_not_kept() {
    use cctui_proto::ws::DaemonFrameDown;
    use cctui_server_sessions::routes::daemon::connection::send_initial_frames;
    use cctui_server_sessions::targets::daemon::reconcile::load_scrub_config;

    let Some(url) = cctui_server_kernel::test_support::db_url("first_loads") else { return };
    for (broken, kept, reconciled) in [
        (None, true, true),
        (Some("CREATE TEMP TABLE adapters_enabled (nothing int)"), false, false),
        (Some("CREATE TEMP TABLE user_settings (nothing int)"), false, false),
        (Some("CREATE TEMP TABLE sessions (nothing int)"), false, true),
    ] {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect test db");
        if let Some(sql) = broken {
            sqlx::query(sql).execute(&pool).await.expect("shadow table");
        }
        let state = crate::state::AppState::for_test(pool);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        assert_eq!(send_initial_frames(&state, Uuid::new_v4(), &tx).await, kept, "{broken:?}");
        let mut told = false;
        while let Ok(frame) = rx.try_recv() {
            told |= matches!(frame, DaemonFrameDown::Reconcile { .. });
        }
        assert_eq!(told, reconciled, "{broken:?}");
    }

    let state =
        crate::state::AppState::for_test(cctui_server_kernel::test_support::unreachable_pool());
    assert!(load_scrub_config(&state, Uuid::new_v4()).await.is_err(), "no guess at the masking");
}

/// `false` ends the connection before the transcript mark behind the event is
/// stored, so the daemon sends the event again.
#[tokio::test]
async fn a_run_lost_to_an_outage_is_reported_so_its_mark_is_not_confirmed() {
    let pool = cctui_server_kernel::test_support::unreachable_pool();
    let state = crate::state::AppState::for_test(pool);
    let bumps = cctui_server_sessions::routes::daemon::bumps::Bumps::default();
    let frame = cctui_proto::ws::DaemonFrameUp::Event {
        adapter_id: "claude-code".into(),
        event: cctui_proto::adapter::AdapterEvent::ToolUse {
            local_id: "s".to_owned(),
            payload: json!({ "tool": "Bash", "input": { "command": "ls" } }),
        },
    };
    let Ok(event) = Ingest::take(frame) else { panic!("a persistable event") };
    let (mid, uid) = (Uuid::new_v4(), Uuid::new_v4());
    assert!(!ingest_run(&state, &bumps, mid, uid, &mut vec![event]).await);
    assert!(ingest_run(&state, &bumps, mid, uid, &mut Vec::new()).await, "nothing was lost");
}

/// The insert went through and an outage took the rest: the daemon sends the
/// event again, and the page must open its file.
#[tokio::test]
async fn an_event_sent_again_gets_the_file_link_it_lost() {
    let Some(url) = cctui_server_kernel::test_support::db_url("ingest_link_again") else { return };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let (uid, mid) = seed_machine(&pool, "ingest_link_again").await;
    let (stranger, elsewhere) = seed_machine(&pool, "ingest_link_other").await;
    let sid = seed_owned_session(&pool, uid, mid).await;
    let send = async |machine: Uuid, user: Uuid| {
        let payload = json!({ "role": "assistant", "text": "see /home/me/report.pdf" });
        let row = NewEvent::unchunked(&sid, "message", payload, None);
        insert_events(&pool, machine, user, vec![row]).await.unwrap()[0].is_some()
    };
    let links = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM session_file_links WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert!(send(mid, uid).await);
    assert_eq!(links().await, 1);
    sqlx::query("DELETE FROM session_file_links WHERE session_id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!send(elsewhere, stranger).await);
    assert_eq!(links().await, 0, "another machine links nothing here");
    assert!(!send(mid, uid).await, "it is stored already");
    assert_eq!(links().await, 1);
    sqlx::query("DELETE FROM stream_events WHERE session_id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .ok();
    drop_machines(&pool, &[sid], &[(uid, mid), (stranger, elsewhere)]).await;
}

/// Else its connection would close on it again and again. A session-private copy
/// of the table is slow for that one row.
#[tokio::test]
async fn a_row_that_always_times_out_goes_without_the_others() {
    let Some(url) = cctui_server_kernel::test_support::db_url("ingest_times_out") else { return };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("connect test db");
    let (uid, mid) = seed_machine(&pool, "ingest_times_out").await;
    let sid = seed_owned_session(&pool, uid, mid).await;
    sqlx::raw_sql(
        "CREATE TEMP TABLE stream_events (LIKE public.stream_events INCLUDING ALL); \
         CREATE FUNCTION pg_temp.slow() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN PERFORM pg_sleep(30); RETURN NEW; END $$; \
         CREATE TRIGGER slow BEFORE INSERT ON pg_temp.stream_events FOR EACH ROW \
           WHEN (NEW.payload->>'text' = 'stuck') EXECUTE FUNCTION pg_temp.slow(); \
         SET statement_timeout = '1s'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let rows = ["stuck", "fine"]
        .map(|text| {
            let payload = json!({ "role": "assistant", "text": text });
            NewEvent::unchunked(&sid, "message", payload, None)
        })
        .into();
    let stored = insert_events(&pool, mid, uid, rows).await.expect("no outage");
    assert_eq!(stored.iter().map(Option::is_some).collect::<Vec<_>>(), [false, true]);
    drop_machines(&pool, &[sid], &[(uid, mid)]).await;
}

#[tokio::test]
async fn an_image_result_is_stored_once_by_reference_and_served_to_each_session() {
    let Some(url) = cctui_server_kernel::test_support::db_url("image_ingest") else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect test db");
    let (uid, mid) = seed_machine(&pool, "image_ingest").await;
    let a = seed_owned_session(&pool, uid, mid).await;
    let b = seed_owned_session(&pool, uid, mid).await;
    let png = cctui_server_blobs::image_blobs::test_support::screenshot(
        Uuid::new_v4().as_u128(),
        450_000,
    );
    let hash = hex::encode(sha2::Sha256::digest(&png));
    let data_head = base64::engine::general_purpose::STANDARD.encode(&png[..96]);

    let mut rows = Vec::new();
    for sid in [&a, &b] {
        let mut payload =
            cctui_server_blobs::image_blobs::test_support::read_result("toolu_shot", &png);
        assert!(
            cctui_server_blobs::image_blobs::externalize(&pool, sid, "tool_use", &mut payload)
                .await
        );
        rows.push(NewEvent {
            local_id: sid.clone(),
            event_type: "tool_use",
            payload,
            turn_id: None,
        });
    }
    let seqs = insert_events(&pool, mid, uid, rows).await.expect("insert");
    assert!(seqs.iter().all(Option::is_some));

    for (sid, seq) in [(&a, seqs[0]), (&b, seqs[1])] {
        let payload: serde_json::Value =
            sqlx::query_scalar("SELECT payload FROM stream_events WHERE id = $1")
                .bind(seq)
                .fetch_one(&pool)
                .await
                .expect("stored row");
        assert_eq!(payload["content"][0]["source"]["type"], "cctui-blob");
        assert_eq!(payload["content"][0]["source"]["blob_id"], hash);
        assert!(!payload.to_string().contains(&data_head), "no base64 in the payload");
        let bodies = cctui_server_search::chunk_event("claude-code", "tool_use", payload);
        assert!(bodies.iter().all(|b| !b.contains(&data_head)), "no base64 in the chunks");
        let served = cctui_server_blobs::routes::fetch_session_blob(&pool, sid, &hash)
            .await
            .expect("fetch")
            .map(|(_, bytes)| bytes);
        assert_eq!(served.as_deref(), Some(png.as_slice()), "each session serves it");
    }
    let blobs: i64 = sqlx::query_scalar("SELECT count(*) FROM daemon_blobs WHERE hash = $1")
        .bind(&hash)
        .fetch_one(&pool)
        .await
        .expect("count blobs");
    assert_eq!(blobs, 1, "one blob for the screenshot of both sessions");

    sqlx::query("DELETE FROM stream_events WHERE session_id = ANY($1)")
        .bind(vec![a.clone(), b.clone()])
        .execute(&pool)
        .await
        .ok();
    drop_machines(&pool, &[a, b], &[(uid, mid)]).await;
    sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1").bind(&hash).execute(&pool).await.ok();
}

/// The daemon reads old lines of a transcript again after every restart.
#[tokio::test]
async fn a_shortened_output_does_not_come_back_in_full_and_nothing_else_is_dropped() {
    let Some(url) = cctui_server_kernel::test_support::db_url("ingest_shortened") else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect test db");
    let (uid, mid) = seed_machine(&pool, "ingest_shortened").await;
    let sid = seed_owned_session(&pool, uid, mid).await;
    let other = seed_owned_session(&pool, uid, mid).await;
    let output =
        |text: &str| json!({ "kind": "tool_result", "tool_use_id": "t1", "content": text });
    let row = |sid: &str, text: &str, turn_id| NewEvent {
        local_id: sid.to_owned(),
        event_type: "tool_use",
        payload: output(text),
        turn_id,
    };
    let turn = Some(Uuid::new_v4());
    let id = insert_event(&pool, mid, uid, row(&sid, "the full output", turn))
        .await
        .expect("insert")
        .expect("new row");
    sqlx::query(
        "INSERT INTO storage_lifecycle_originals (event_id, session_id, content_hash) \
         SELECT id, session_id, content_hash FROM stream_events WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .expect("original");
    sqlx::query("UPDATE stream_events SET payload = $2 WHERE id = $1")
        .bind(id)
        .bind(output("[removed]"))
        .execute(&pool)
        .await
        .expect("shorten");

    let again = row(&sid, "the full output", turn);
    assert_eq!(insert_event(&pool, mid, uid, again).await.expect("single"), None);
    let batch = vec![
        row(&sid, "the full output", turn),
        row(&sid, "another output", turn),
        row(&sid, "the full output", Some(Uuid::new_v4())),
        row(&other, "the full output", turn),
    ];
    let new: Vec<bool> = insert_events(&pool, mid, uid, batch)
        .await
        .expect("batch")
        .iter()
        .map(Option::is_some)
        .collect();
    assert_eq!(new, [false, true, true, true], "only the shortened event itself is known");
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM stream_events WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("stored row");
    assert_eq!(stored["content"], "[removed]");

    sqlx::query("DELETE FROM stream_events WHERE session_id = ANY($1)")
        .bind(vec![sid.clone(), other.clone()])
        .execute(&pool)
        .await
        .expect("its original goes with the event");
    drop_machines(&pool, &[sid, other], &[(uid, mid)]).await;
}
