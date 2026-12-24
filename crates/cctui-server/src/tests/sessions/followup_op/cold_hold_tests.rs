use cctui_proto::api::MessageChildRequest;
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_dispatch::child_exec;
use cctui_server_extras::routes::peer::{Delivery, Origin, deliver};
use cctui_server_sessions::cold_hold;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;

use super::tests::{Fixture, child_of, cleanup, fixture, session};

const FROM_PEER: &str = "<cctui-peer-message from=\"b\">\ndon't push\n</cctui-peer-message>";

async fn turn(f: &Fixture, id: &str, minutes_ago: i32, tokens: i64) {
    sqlx::query(
        "INSERT INTO session_token_usage (session_id, message_id, cache_read_tokens, created_at) \
         VALUES ($1, gen_random_uuid()::text, $3, now() - make_interval(mins => $2))",
    )
    .bind(id)
    .bind(minutes_ago)
    .bind(tokens)
    .execute(&f.pool)
    .await
    .unwrap();
}

fn daemon(f: &Fixture) -> Receiver<DaemonFrameDown> {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    rx
}

async fn send(f: &Fixture, to: &str, sender: &str) -> Delivery {
    let from = Origin { sender: Some(sender), source: "peer", ask: true };
    deliver(&f.state, to, "live", FROM_PEER.to_owned(), from).await
}

/// The holds of `target`: state and id, oldest first.
async fn holds(f: &Fixture, target: &str) -> Vec<(String, Uuid)> {
    sqlx::query_as(
        "SELECT state, id FROM cold_holds WHERE target_session_id = $1 ORDER BY created_at",
    )
    .bind(target)
    .fetch_all(&f.pool)
    .await
    .unwrap()
}

/// The notice is raised on a task of its own.
async fn notice_of(f: &Fixture, hold: Uuid) -> (Uuid, serde_json::Value) {
    for _ in 0..100 {
        let row: Option<(Uuid, serde_json::Value)> = sqlx::query_as(
            "SELECT id, actions FROM notifications \
             WHERE subject_kind = 'held_message' AND subject_id = $1",
        )
        .bind(hold.to_string())
        .fetch_optional(&f.pool)
        .await
        .unwrap();
        if let Some(row) = row {
            return row;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no notice was raised");
}

async fn choose(f: &Fixture, notice: Uuid, action: &str) {
    sqlx::query("UPDATE notifications SET state = 'acted', decision = $2 WHERE id = $1")
        .bind(notice)
        .bind(action)
        .execute(&f.pool)
        .await
        .unwrap();
    cold_hold::answered(&f.state).await;
}

async fn told(f: &Fixture, sender: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT e.body FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
         WHERE l.session_id = $1 AND e.source = 'approval' ORDER BY e.seq",
    )
    .bind(sender)
    .fetch_all(&f.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_message_to_a_cold_session_waits_for_one_decision() {
    let Some(f) = fixture("cold_hold_peer").await else { return };
    let sender = session(&f.pool, f.user, f.machine).await;
    turn(&f, &f.source, 66, 331_000).await;
    let mut frames = daemon(&f);

    assert_eq!(send(&f, &f.source, &sender).await, Delivery::HeldCold);
    assert_eq!(send(&f, &f.source, &sender).await, Delivery::HeldCold);
    assert!(frames.try_recv().is_err(), "the session takes no turn");
    let kept = holds(&f, &f.source).await;
    assert_eq!(kept.len(), 1, "the same message again is the same hold: {kept:?}");

    let (notice, actions) = notice_of(&f, kept[0].1).await;
    let ids: Vec<&str> =
        actions.as_array().unwrap().iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(ids, ["deliver", "followup", "drop"]);
    choose(&f, notice, "deliver").await;
    let sent = format!("{:?}", frames.try_recv().expect("the user had it delivered"));
    assert!(sent.contains("don't push"), "{sent}");
    assert_eq!(holds(&f, &f.source).await[0].0, "delivered");
    let told = told(&f, &sender).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("had it delivered"), "{told:?}");

    let warm = session(&f.pool, f.user, f.machine).await;
    turn(&f, &warm, 5, 331_000).await;
    assert_eq!(send(&f, &warm, &sender).await, Delivery::Delivered);
    cleanup(&f).await;
}

#[tokio::test]
async fn a_dropped_or_undecided_message_is_never_delivered() {
    let Some(f) = fixture("cold_hold_dropped").await else { return };
    let sender = session(&f.pool, f.user, f.machine).await;
    turn(&f, &f.source, 90, 50_000).await;
    let mut frames = daemon(&f);
    assert_eq!(send(&f, &f.source, &sender).await, Delivery::HeldCold);
    sqlx::query(
        "UPDATE cold_holds SET created_at = now() - interval '2 days' WHERE target_session_id = $1",
    )
    .bind(&f.source)
    .execute(&f.pool)
    .await
    .unwrap();
    cold_hold::sweep(&f.state).await;
    assert_eq!(holds(&f, &f.source).await[0].0, "dropped");
    assert!(told(&f, &sender).await[0].contains("not delivered"));
    assert!(
        !std::iter::from_fn(|| frames.try_recv().ok())
            .any(|frame| format!("{frame:?}").contains("don't push")),
        "nothing reached the session"
    );
    cleanup(&f).await;
}

#[tokio::test]
async fn a_held_message_goes_along_when_the_user_talks_to_the_session() {
    let Some(f) = fixture("cold_hold_folded").await else { return };
    let sender = session(&f.pool, f.user, f.machine).await;
    turn(&f, &f.source, 90, 50_000).await;
    assert_eq!(send(&f, &f.source, &sender).await, Delivery::HeldCold);

    let (command, taken) = cold_hold::fold(&f.state, &f.source, "/compact".into()).await;
    assert_eq!(command, "/compact");
    cold_hold::folded(&f.state, taken, true).await;
    assert_eq!(holds(&f, &f.source).await[0].0, "held", "a command carries nothing");

    let (text, taken) = cold_hold::fold(&f.state, &f.source, "carry on".into()).await;
    assert!(text.contains("don't push") && text.ends_with("carry on"), "{text}");
    cold_hold::folded(&f.state, taken, false).await;
    assert_eq!(holds(&f, &f.source).await[0].0, "held", "the turn was not sent");

    let (_, taken) = cold_hold::fold(&f.state, &f.source, "carry on".into()).await;
    cold_hold::folded(&f.state, taken, true).await;
    assert_eq!(holds(&f, &f.source).await[0].0, "folded");
    let (text, _) = cold_hold::fold(&f.state, &f.source, "and then".into()).await;
    assert_eq!(text, "and then", "it goes along once");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_parents_prompt_and_a_childs_result_wait_too() {
    let Some(f) = fixture("cold_hold_children").await else { return };
    let child = child_of(&f, &f.source, "idle", serde_json::json!({})).await;
    turn(&f, &child, 70, 90_000).await;
    turn(&f, &f.source, 70, 90_000).await;
    let mut frames = daemon(&f);

    let prompt = MessageChildRequest { session_id: child.clone(), prompt: "go on".into() };
    let held = child_exec::message_child(&f.state, f.user, &f.source, &prompt).await.unwrap();
    let held = held.expect("the child is cold");
    assert!(held.notice.contains("Don't send it again"), "{}", held.notice);
    let parent = child_exec::deliver_completion(&f.state, f.user, &child, "done").await.unwrap();
    assert_eq!(parent, f.source);
    assert_eq!(holds(&f, &child).await.len(), 1);
    assert_eq!(holds(&f, &f.source).await.len(), 1, "the result waits where the user sees it");
    assert!(frames.try_recv().is_err());
    cleanup(&f).await;
}
