use std::fmt::Write as _;

use cctui_proto::adapter::AdapterEvent;
use cctui_proto::features::Feature;
use cctui_proto::ws::DaemonFrameUp;
use serde_json::Value;
use uuid::Uuid;

use super::bumps::Bumps;
use super::events::handle_event;
use crate::context::SessionsContext;

/// Whether an event's `stream_events` row is already written, and its seq if
/// it was newly inserted.
#[derive(Clone, Copy)]
pub enum Stored {
    Pending,
    Done(Option<i64>),
}

/// A persistable event held back so consecutive ones from one frame share a
/// single `stream_events` insert.
pub(super) struct Ingest {
    adapter_id: String,
    event: AdapterEvent,
    row: NewEvent,
}

impl Ingest {
    pub(super) fn take(frame: DaemonFrameUp) -> Result<Self, Box<DaemonFrameUp>> {
        let DaemonFrameUp::Event { adapter_id, mut event } = frame else {
            return Err(Box::new(frame));
        };
        cap_assistant_text(&mut event);
        let row = match &event {
            AdapterEvent::Message { local_id, payload, turn_id } => NewEvent {
                local_id: local_id.clone(),
                event_type: "message",
                payload: payload.clone(),
                turn_id: *turn_id,
            },
            AdapterEvent::ToolUse { local_id, payload } => NewEvent {
                local_id: local_id.clone(),
                event_type: "tool_use",
                payload: payload.clone(),
                turn_id: None,
            },
            _ => return Err(Box::new(DaemonFrameUp::Event { adapter_id, event })),
        };
        Ok(Self { adapter_id, event, row })
    }
}

/// Insert a run of held-back events in one statement, then run each event's
/// side effects in order with its outcome.
pub(super) async fn ingest_run<S: SessionsContext>(
    state: &S,
    bumps: &Bumps,
    machine_id: Uuid,
    user_id: Uuid,
    run: &mut Vec<Ingest>,
) {
    if run.is_empty() {
        return;
    }
    let mut events = Vec::with_capacity(run.len());
    let mut rows = Vec::with_capacity(run.len());
    let search = state.config().features.contains(Feature::TranscriptSearch);
    let mut searchable = Vec::with_capacity(run.len());
    for Ingest { adapter_id, mut event, mut row } in run.drain(..) {
        if state.externalize(&row.local_id, row.event_type, &mut row.payload).await {
            cctui_server_kernel::blobs_types::set_payload(&mut event, &row.payload);
        }
        if row.event_type == "message" {
            crate::keepalive::observe_message(state, &row.local_id, &mut row.payload).await;
        }
        if search {
            let bodies = state.chunk_event(&adapter_id, row.event_type, row.payload.clone());
            searchable.push((row.local_id.clone(), bodies));
        }
        events.push((adapter_id, event));
        rows.push(row);
    }
    let seqs = match insert_events(state.pool(), machine_id, user_id, rows).await {
        Ok(seqs) => seqs,
        Err(err) => {
            tracing::warn!(%err, %machine_id, events = events.len(), "batched event insert failed");
            return;
        }
    };
    state.index_new(
        searchable
            .into_iter()
            .zip(seqs.iter().copied())
            .filter_map(|((session_id, bodies), seq)| {
                seq.map(|event_id| cctui_server_kernel::search_types::Chunked {
                    event_id,
                    session_id,
                    bodies,
                })
            })
            .collect(),
    );
    for ((adapter_id, event), seq) in events.into_iter().zip(seqs) {
        if let Err(err) =
            handle_event(state, bumps, machine_id, user_id, &adapter_id, event, Stored::Done(seq))
                .await
        {
            tracing::warn!(%err, "handle_event error");
        }
    }
}

/// Bump the per-machine persisted-insert counter feeding divergence detection,
/// only when a `stream_events` row was actually written.
pub fn note_insert<S: SessionsContext>(state: &S, machine_id: Uuid, newly_inserted: bool) {
    if newly_inserted {
        *state.machine_event_inserts().entry(machine_id).or_insert(0) += 1;
    }
}

/// Insert a stream event, returning `Some(id)` (the `stream_events.id`
/// BIGSERIAL, used as the causal ordering `seq`) if a new row was
/// written and `None` if it was a duplicate suppressed by the dedup constraint
/// (or the session row was absent or not owned by `machine_id`/`user_id`).
///
/// Callers use the presence to decide whether
/// to broadcast the event live, so a replayed session history doesn't re-stream
/// to clients.
#[allow(clippy::too_long_first_doc_paragraph)]
pub async fn insert_event(
    pool: &sqlx::PgPool,
    machine_id: Uuid,
    user_id: Uuid,
    row: NewEvent,
) -> anyhow::Result<Option<i64>> {
    let NewEvent { local_id, event_type, mut payload, turn_id } = row;
    // Postgres jsonb/text cannot store the NUL code point (`\0`); a
    // payload carrying one (e.g. binary-ish tool output) fails the INSERT and
    // the event is silently lost. Strip NULs from every string so
    // the rest of the payload survives.
    strip_nul(&mut payload);
    let links = crate::routes::fs::extract_links(&payload);
    let id: Option<i64> = sqlx::query_scalar(INSERT_ONE_SQL)
        .bind(&local_id)
        .bind(event_type)
        .bind(payload)
        .bind(turn_id)
        .bind(machine_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    if id.is_some() {
        crate::routes::fs::record_links(pool, &local_id, &links).await?;
    }
    Ok(id)
}

/// One `stream_events` row for [`insert_events`].
pub struct NewEvent {
    pub local_id: String,
    pub event_type: &'static str,
    pub payload: serde_json::Value,
    pub turn_id: Option<Uuid>,
}

impl NewEvent {
    #[must_use]
    pub fn unchunked(
        local_id: &str,
        event_type: &'static str,
        payload: serde_json::Value,
        turn_id: Option<Uuid>,
    ) -> Self {
        Self { local_id: local_id.to_owned(), event_type, payload, turn_id }
    }
}

/// `WHERE EXISTS`: a daemon can emit events for a session the server never
/// registered (missed `SessionStarted`, ephemeral subagent); those are a no-op
/// instead of an FK violation.
///
/// Untargeted `ON CONFLICT`: two dedup indexes
/// cover this table and either must suppress the row; a targeted clause can
/// only name one.
pub const INSERT_ONE_SQL: &str = "INSERT INTO stream_events \
     (session_id, event_type, payload, turn_id) \
     SELECT $1, $2, $3, $4 WHERE EXISTS ( \
         SELECT 1 FROM sessions WHERE id = $1 AND machine_uuid = $5 AND user_id = $6) \
     ON CONFLICT DO NOTHING \
     RETURNING id";

pub const INSERT_MANY_SQL: &str = "WITH src AS ( \
         SELECT nextval(pg_get_serial_sequence('stream_events', 'id')) AS id, r.* \
         FROM ( \
             SELECT u.* \
             FROM unnest($1::text[], $2::text[], $3::jsonb[], $4::uuid[]) \
                  WITH ORDINALITY AS u(session_id, event_type, payload, turn_id, ord) \
             WHERE EXISTS ( \
                 SELECT 1 FROM sessions s \
                 WHERE s.id = u.session_id AND s.machine_uuid = $5 AND s.user_id = $6) \
             ORDER BY u.ord \
         ) r \
     ), ins AS ( \
         INSERT INTO stream_events (id, session_id, event_type, payload, turn_id) \
         SELECT id, session_id, event_type, payload, turn_id \
         FROM src ORDER BY ord \
         ON CONFLICT DO NOTHING \
         RETURNING id \
     ) \
     SELECT src.ord, ins.id FROM ins JOIN src USING (id)";

/// Rows per `stream_events` statement: bounds one statement's bind size.
const INSERT_BATCH: usize = 1000;

/// Batched [`insert_event`]: the same ownership guard and dedup, one statement
/// per [`INSERT_BATCH`] rows.
///
/// Returns each row's outcome in input order. Ids are
/// drawn in input order, so the `seq`s of one batch keep the frame's order.
pub async fn insert_events(
    pool: &sqlx::PgPool,
    machine_id: Uuid,
    user_id: Uuid,
    mut rows: Vec<NewEvent>,
) -> anyhow::Result<Vec<Option<i64>>> {
    let mut out = Vec::with_capacity(rows.len());
    for chunk in rows.chunks_mut(INSERT_BATCH) {
        let mut ids = Vec::with_capacity(chunk.len());
        let mut types = Vec::with_capacity(chunk.len());
        let mut payloads = Vec::with_capacity(chunk.len());
        let mut turns = Vec::with_capacity(chunk.len());
        let mut links = Vec::with_capacity(chunk.len());
        for row in chunk.iter_mut() {
            strip_nul(&mut row.payload);
            links.push(crate::routes::fs::extract_links(&row.payload));
            ids.push(row.local_id.clone());
            types.push(row.event_type);
            payloads.push(std::mem::take(&mut row.payload));
            turns.push(row.turn_id);
        }
        let inserted: Vec<(i64, i64)> = sqlx::query_as(INSERT_MANY_SQL)
            .bind(&ids)
            .bind(&types)
            .bind(&payloads)
            .bind(&turns)
            .bind(machine_id)
            .bind(user_id)
            .fetch_all(pool)
            .await?;
        let mut seqs = vec![None; chunk.len()];
        for (ord, id) in inserted {
            if let Some(slot) = usize::try_from(ord - 1).ok().and_then(|i| seqs.get_mut(i)) {
                *slot = Some(id);
            }
        }
        for ((seq, local_id), links) in seqs.iter().zip(&ids).zip(&links) {
            if seq.is_some() {
                crate::routes::fs::record_links(pool, local_id, links).await?;
            }
        }
        out.extend(seqs);
    }
    Ok(out)
}

pub const ASSISTANT_TEXT_CAP: usize = 64 * 1024;

/// Truncates an assistant message's text past [`ASSISTANT_TEXT_CAP`], leaving
/// a marker. Returns whether anything was cut.
pub fn cap_assistant_text(event: &mut AdapterEvent) -> bool {
    let AdapterEvent::Message { payload, .. } = event else { return false };
    let is_assistant = |key: &str| payload.get(key).and_then(Value::as_str) == Some("assistant");
    if !is_assistant("role") && !is_assistant("type") {
        return false;
    }
    let mut cut = false;
    for key in ["text", "content"] {
        if let Some(Value::String(s)) = payload.get_mut(key) {
            cut |= truncate_with_marker(s);
        }
    }
    if let Some(Value::Array(blocks)) = payload.pointer_mut("/message/content") {
        for block in blocks {
            if let Some(Value::String(s)) = block.get_mut("text") {
                cut |= truncate_with_marker(s);
            }
        }
    }
    cut
}

fn truncate_with_marker(s: &mut String) -> bool {
    if s.len() <= ASSISTANT_TEXT_CAP {
        return false;
    }
    let mut end = ASSISTANT_TEXT_CAP;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let elided = s.len() - end;
    s.truncate(end);
    let _ = write!(s, "\n\n… [truncated: {elided} bytes elided]");
    true
}

/// Recursively strip NUL (`\0`) from every string in a JSON value.
/// Postgres rejects NUL in `jsonb`/`text`, so an event carrying one would be
/// dropped on insert. Stripping keeps the event; the NUL has no
/// display value anyway.
fn strip_nul(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            if s.contains('\0') {
                *s = s.replace('\0', "");
            }
        }
        serde_json::Value::Array(arr) => arr.iter_mut().for_each(strip_nul),
        serde_json::Value::Object(map) => map.values_mut().for_each(strip_nul),
        _ => {}
    }
}

#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn backfill(local_id: &str, n: usize) -> Vec<NewEvent> {
    (0..n)
        .map(|i| NewEvent {
            local_id: local_id.to_owned(),
            event_type: "message",
            payload: serde_json::json!({ "type": "assistant", "text": format!("line {i}") }),
            turn_id: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {

    use serde_json::json;

    use super::*;
    use crate::routes::daemon::test_support::{drop_machines, seed_machine, seed_owned_session};

    #[test]
    fn strip_nul_cleans_nested_strings() {
        let mut v = json!({
            "command": "echo hi",
            "aggregatedOutput": "ok\u{0000}bad",
            "nested": { "arr": ["a\u{0000}b", 1, true] },
        });
        strip_nul(&mut v);
        assert_eq!(v["aggregatedOutput"], "okbad");
        assert_eq!(v["nested"]["arr"][0], "ab");
        assert_eq!(v["command"], "echo hi");
        // Non-strings untouched.
        assert_eq!(v["nested"]["arr"][1], 1);
    }

    fn assistant_message(payload: serde_json::Value) -> AdapterEvent {
        AdapterEvent::Message { local_id: "s".to_owned(), payload, turn_id: None }
    }

    fn message_payload(event: &AdapterEvent) -> &serde_json::Value {
        let AdapterEvent::Message { payload, .. } = event else { panic!("a message") };
        payload
    }

    #[test]
    fn oversized_assistant_text_is_truncated_with_a_marker() {
        let huge = "</function>\n".repeat(20_000);
        let mut event =
            assistant_message(json!({ "role": "assistant", "text": huge, "content": huge }));
        assert!(cap_assistant_text(&mut event));
        let payload = message_payload(&event);
        for key in ["text", "content"] {
            let text = payload[key].as_str().unwrap();
            assert!(text.len() < ASSISTANT_TEXT_CAP + 64, "{key} capped: {}", text.len());
            assert!(text.ends_with(" bytes elided]"), "{key} carries the marker");
            assert!(text.starts_with("</function>"));
        }
    }

    #[test]
    fn oversized_claude_text_blocks_are_truncated() {
        let huge = "é".repeat(ASSISTANT_TEXT_CAP);
        let mut event = assistant_message(json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": huge }] },
        }));
        assert!(cap_assistant_text(&mut event));
        let text = message_payload(&event)["message"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("[truncated: "));
    }

    #[test]
    fn small_assistant_and_large_user_text_are_left_alone() {
        let mut small = assistant_message(json!({ "role": "assistant", "text": "ok" }));
        assert!(!cap_assistant_text(&mut small));
        assert_eq!(message_payload(&small)["text"], "ok");
        let huge = "x".repeat(ASSISTANT_TEXT_CAP * 2);
        let mut user = assistant_message(json!({ "role": "user", "text": huge }));
        assert!(!cap_assistant_text(&mut user));
    }

    #[test]
    fn the_batched_ingest_row_and_event_are_both_capped() {
        let huge = "y".repeat(ASSISTANT_TEXT_CAP + 10);
        let frame = DaemonFrameUp::Event {
            adapter_id: "opencode".to_owned(),
            event: assistant_message(json!({ "role": "assistant", "text": huge })),
        };
        let Ok(ingest) = Ingest::take(frame) else { panic!("a message is ingested") };
        assert!(ingest.row.payload["text"].as_str().unwrap().ends_with("10 bytes elided]"));
        assert_eq!(&ingest.row.payload, message_payload(&ingest.event));
    }

    #[tokio::test]
    async fn turn_id_persists_and_widens_the_dedup_key() {
        let name = "turn_id_persists_and_widens_the_dedup_key";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = Uuid::new_v4();
        let machine = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("{name}-{uid}"))
            .bind(format!("h-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(uid)
            .bind(format!("mk-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        let sid = format!("{name}-{uid}");
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id) VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code')",
        )
        .bind(&sid)
        .bind(machine)
        .bind(uid)
        .execute(&pool)
        .await
        .unwrap();

        let sql = "INSERT INTO stream_events (session_id, event_type, payload, turn_id) \
                   SELECT $1, $2, $3, $4 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = $1) \
                   ON CONFLICT (session_id, event_type, content_hash, \
                                COALESCE(turn_id, '00000000-0000-0000-0000-000000000000'::uuid)) \
                   DO NOTHING \
                   RETURNING id";
        let payload = serde_json::json!({"role": "user", "text": "continue"});
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let mut inserted = Vec::new();
        for turn_id in [Some(first), Some(first), Some(second), None, None] {
            let id: Option<i64> = sqlx::query_scalar(sql)
                .bind(&sid)
                .bind("message")
                .bind(&payload)
                .bind(turn_id)
                .fetch_optional(&pool)
                .await
                .unwrap();
            inserted.push(id.is_some());
        }
        assert_eq!(
            inserted,
            vec![true, false, true, true, false],
            "a replayed turn dedups, two distinct turns with the same text both persist, \
             and a turn-less row keys on content alone"
        );

        let stored: Vec<Option<Uuid>> = sqlx::query_scalar(
            "SELECT turn_id FROM stream_events WHERE session_id = $1 ORDER BY id",
        )
        .bind(&sid)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(stored, vec![Some(first), Some(second), None]);

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&sid).execute(&pool).await.unwrap();
    }

    /// DB-gated: a daemon restart replays a cctui-sent prompt with its
    /// `turn_id` lost, and the turn-keyed index of migration 121 lets that
    /// through. The `line_id` index must catch it.
    #[tokio::test]
    async fn a_replayed_user_line_dedups_even_when_the_turn_id_is_lost() {
        let Some(url) = cctui_server_kernel::test_support::db_url("line_id_replay") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "line_id_replay").await;
        let sid = seed_owned_session(&pool, uid, mid).await;

        let payload = json!({
            "role": "user",
            "text": "continue",
            "meta": false,
            "line_id": "0f2f3f4e-0000-4000-8000-000000000001",
        });
        let user_line = |turn_id| NewEvent {
            local_id: sid.clone(),
            event_type: "message",
            payload: payload.clone(),
            turn_id,
        };

        let sent = insert_events(&pool, mid, uid, vec![user_line(Some(Uuid::new_v4()))])
            .await
            .expect("insert");
        assert!(sent[0].is_some(), "the original send persists");

        let replay = insert_events(&pool, mid, uid, vec![user_line(None)]).await.expect("replay");
        assert_eq!(replay[0], None, "the turn-less replay of the same line is suppressed");

        let single = insert_event(
            &pool,
            mid,
            uid,
            NewEvent::unchunked(&sid, "message", payload.clone(), None),
        )
        .await
        .unwrap();
        assert_eq!(single, None, "and so is the unbatched path");

        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stream_events WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .expect("count events");
        assert_eq!(count, 1);

        // A different line with the same prose is a different turn, not a replay.
        let other = json!({
            "role": "user",
            "text": "continue",
            "meta": false,
            "line_id": "0f2f3f4e-0000-4000-8000-000000000002",
        });
        let fresh =
            insert_event(&pool, mid, uid, NewEvent::unchunked(&sid, "message", other, None))
                .await
                .unwrap();
        assert!(fresh.is_some(), "a distinct transcript line still persists");

        sqlx::query("DELETE FROM stream_events WHERE session_id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .ok();
        drop_machines(&pool, &[sid], &[(uid, mid)]).await;
    }

    /// Migration 143 must apply over the duplicate shapes a live database
    /// holds. It runs against a temp table that shadows `stream_events` on this
    /// connection, carrying only 121's turn-keyed index, as before 143.
    #[tokio::test]
    async fn migration_143_dedupes_line_id_duplicates_without_breaking_the_turn_index() {
        let Some(url) = cctui_server_kernel::test_support::db_url("migration_143") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect test db");
        let mut conn = pool.acquire().await.expect("acquire");

        sqlx::raw_sql(
            "CREATE TEMP TABLE stream_events \
                 (LIKE public.stream_events INCLUDING DEFAULTS INCLUDING GENERATED); \
             CREATE UNIQUE INDEX stream_events_dedup_turn_idx ON stream_events ( \
                 session_id, event_type, content_hash, \
                 COALESCE(turn_id, '00000000-0000-0000-0000-000000000000'::uuid));",
        )
        .execute(&mut *conn)
        .await
        .expect("shadow table");

        let t = |n: u128| Some(Uuid::from_u128(n));
        let line = |lid: &str, text: &str| json!({"role": "user", "text": text, "line_id": lid});
        let rows = [
            (1_i64, line("a", "x"), t(1)),
            (2, line("a", "x"), None),
            (3, line("b", "x"), None),
            (4, line("b", "x"), t(2)),
            (5, line("c", "x"), t(3)),
            (6, line("c", "x"), t(4)),
            (7, line("d", "x"), None),
            (8, line("d", "y"), None),
        ];
        for (id, payload, turn) in rows {
            sqlx::query(
                "INSERT INTO stream_events (id, session_id, event_type, payload, turn_id) \
                 VALUES ($1, 's', 'message', $2, $3)",
            )
            .bind(id)
            .bind(payload)
            .bind(turn)
            .execute(&mut *conn)
            .await
            .expect("seed");
        }

        sqlx::raw_sql(include_str!(
            "../../../../../migrations/143_stream_events_line_id_dedupe.up.sql"
        ))
        .execute(&mut *conn)
        .await
        .expect("migration 143 applies over duplicates");

        let kept: Vec<i64> = sqlx::query_scalar("SELECT id FROM stream_events ORDER BY id")
            .fetch_all(&mut *conn)
            .await
            .expect("kept ids");
        assert_eq!(kept, vec![1, 4, 5, 7, 8], "the row with a turn_id wins, else the lowest id");

        let replay = sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload) VALUES ('s', 'message', $1)",
        )
        .bind(line("a", "x"))
        .execute(&mut *conn)
        .await;
        assert!(replay.is_err(), "the line_id index now rejects a turn-less replay");
    }

    #[tokio::test]
    async fn a_backfill_lands_in_a_handful_of_statements_in_order() {
        let Some(url) = cctui_server_kernel::test_support::db_url("batched_backfill") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "backfill").await;
        let sid = seed_owned_session(&pool, uid, mid).await;

        let n: usize = 5000;
        assert!(n.div_ceil(INSERT_BATCH) <= 5, "a 5k backfill is at most five statements");
        let mut rows = backfill(&sid, n);
        rows.push(NewEvent {
            local_id: sid.clone(),
            event_type: "message",
            payload: json!({ "type": "assistant", "text": "line 7" }),
            turn_id: None,
        });
        let seqs = insert_events(&pool, mid, uid, rows).await.expect("insert");
        assert_eq!(seqs.len(), n + 1);
        assert_eq!(seqs[n], None, "a duplicate inside the batch is deduped");
        let ids: Vec<i64> = seqs[..n].iter().map(|s| s.expect("fresh row")).collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "seqs follow the frame's order");

        let replay = insert_events(&pool, mid, uid, backfill(&sid, n)).await.expect("replay");
        assert!(replay.iter().all(Option::is_none), "a replay inserts nothing");
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stream_events WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .expect("count events");
        assert_eq!(count, i64::try_from(n).expect("fits"));

        sqlx::query("DELETE FROM stream_events WHERE session_id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .ok();
        drop_machines(&pool, &[sid], &[(uid, mid)]).await;
    }

    /// Timing benchmark for the batched insert, not a correctness test: it
    /// measures the acceptance criterion that a 5k-event backfill costs a
    /// handful of statements instead of 5k round-trips. Ignored because it is
    /// slow and its numbers are only meaningful on a quiet machine — run it
    /// explicitly and read the printed timings.
    ///
    /// `cargo test -p cctui-server-sessions --lib routes::daemon::ingest -- --ignored
    ///  --nocapture batched_backfill`
    #[tokio::test]
    #[ignore = "timing benchmark; run explicitly"]
    async fn batched_backfill_is_ten_times_faster_than_a_row_per_round_trip() {
        let Some(url) = cctui_server_kernel::test_support::db_url("batched_backfill_timing") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "timing").await;
        let per_row_sid = seed_owned_session(&pool, uid, mid).await;
        let batched_sid = seed_owned_session(&pool, uid, mid).await;

        let n: usize = 5000;

        // The pre-batching path: one INSERT per event, awaited in turn.
        let started = std::time::Instant::now();
        for row in backfill(&per_row_sid, n) {
            insert_event(&pool, mid, uid, row).await.expect("per-row insert");
        }
        let per_row = started.elapsed();

        let started = std::time::Instant::now();
        let seqs =
            insert_events(&pool, mid, uid, backfill(&batched_sid, n)).await.expect("batched");
        let batched = started.elapsed();

        assert_eq!(seqs.len(), n);
        assert!(seqs.iter().all(Option::is_some), "every event is a fresh row");

        let speedup = per_row.as_secs_f64() / batched.as_secs_f64();
        let per_row_rate = n as f64 / per_row.as_secs_f64();
        let batched_rate = n as f64 / batched.as_secs_f64();
        let statements = n.div_ceil(INSERT_BATCH);
        println!("{n} events, {statements} batched statements vs {n} round-trips");
        println!("  per-row: {per_row:?} ({per_row_rate:.0} events/s)");
        println!("  batched: {batched:?} ({batched_rate:.0} events/s)");
        println!("  speedup: {speedup:.1}x");
        assert!(speedup >= 10.0, "batched ingest is only {speedup:.1}x faster, expected 10x");

        for sid in [&per_row_sid, &batched_sid] {
            sqlx::query("DELETE FROM stream_events WHERE session_id = $1")
                .bind(sid)
                .execute(&pool)
                .await
                .ok();
        }
        drop_machines(&pool, &[per_row_sid, batched_sid], &[(uid, mid)]).await;
    }

    #[tokio::test]
    async fn a_batch_refuses_the_rows_of_a_foreign_session() {
        let Some(url) = cctui_server_kernel::test_support::db_url("batched_foreign") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (ua, ma) = seed_machine(&pool, "owner").await;
        let (ub, mb) = seed_machine(&pool, "intruder").await;
        let own = seed_owned_session(&pool, ub, mb).await;
        let foreign = seed_owned_session(&pool, ua, ma).await;

        let mut rows = backfill(&own, 2);
        rows.insert(1, backfill(&foreign, 1).remove(0));
        let seqs = insert_events(&pool, mb, ub, rows).await.expect("insert");
        assert!(seqs[0].is_some());
        assert_eq!(seqs[1], None, "the foreign row is refused");
        assert!(seqs[2].is_some());

        let foreign_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stream_events WHERE session_id = $1")
                .bind(&foreign)
                .fetch_one(&pool)
                .await
                .expect("count events");
        assert_eq!(foreign_rows, 0);

        sqlx::query("DELETE FROM stream_events WHERE session_id = ANY($1)")
            .bind(vec![own.clone(), foreign.clone()])
            .execute(&pool)
            .await
            .ok();
        drop_machines(&pool, &[own, foreign], &[(ua, ma), (ub, mb)]).await;
    }
}
