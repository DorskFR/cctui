use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cctui_proto::api::{AgentAnswersRequest, AnswerChildRequest};
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::auth::KeyKind;
use cctui_server_sessions::child_answers::{answer, granted, put_grant};
use uuid::Uuid;

use super::tests::{child_of, cleanup, fixture, session};

fn grant(enabled: bool) -> axum::Json<AgentAnswersRequest> {
    axum::Json(AgentAnswersRequest { enabled })
}

#[tokio::test]
async fn a_parent_sees_a_childs_prompt_and_answers_it_only_when_allowed_twice() {
    let Some(f) = fixture("child_answers").await else { return };
    sqlx::query("UPDATE sessions SET permission_mode = 'yolo' WHERE id = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    let child = child_of(&f, &f.source, "blocked", serde_json::json!({})).await;
    let raise = ServerEvent::PermissionRequest {
        session_id: child.clone(),
        request_id: "r1".into(),
        tool_name: "Bash".into(),
        description: "run it".into(),
        input_preview: "{\"command\":\"cargo test\"}".into(),
        options: Vec::new(),
    };
    cctui_server_sessions::open_prompts::raise(&f.state, raise).await;
    let seen =
        cctui_server_extras::peer_policy::waiting_on(&f.pool, std::slice::from_ref(&child)).await;
    let seen = seen.unwrap().remove(&child).expect("the parent sees what it waits for");
    assert!(seen.contains("cargo test") && seen.contains("request_id r1"), "{seen}");

    let (tx, mut frames) = tokio::sync::mpsc::channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    let yes =
        AnswerChildRequest { session_id: child.clone(), request_id: "r1".into(), allow: true };
    let refused = answer(&f.state, (f.user, f.machine), &f.source, &yes).await.unwrap_err();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN, "off by default");
    sqlx::query(
        "INSERT INTO user_settings (user_id, data) VALUES ($1, $2) \
         ON CONFLICT (user_id) DO UPDATE SET data = EXCLUDED.data",
    )
    .bind(f.user)
    .bind(serde_json::json!({ "agentAnswers": { "permission": true } }))
    .execute(&f.pool)
    .await
    .unwrap();
    let refused = answer(&f.state, (f.user, f.machine), &f.source, &yes).await.unwrap_err();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN, "this session has no grant");

    let path = || Path(f.source.clone());
    for kind in [None, Some(Extension(KeyKind::Machine))] {
        let own = put_grant(State(f.state.clone()), kind, path(), grant(true)).await;
        assert_eq!(own.unwrap_err().status(), StatusCode::FORBIDDEN, "no agent grants itself");
    }
    sqlx::query("UPDATE sessions SET metadata = '{\"answers_children\": true}' WHERE id = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    let refused = answer(&f.state, (f.user, f.machine), &f.source, &yes).await.unwrap_err();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN, "a machine's key writes the metadata");
    let person = Some(Extension(KeyKind::Human));
    put_grant(State(f.state.clone()), person, path(), grant(true)).await.unwrap();
    let stranger = session(&f.pool, f.user, f.machine).await;
    let foreign = answer(&f.state, (f.user, f.machine), &stranger, &yes).await.unwrap_err();
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND, "only its own parent");
    let elsewhere = answer(&f.state, (f.user, Uuid::new_v4()), &f.source, &yes).await.unwrap_err();
    assert_eq!(elsewhere.status(), StatusCode::NOT_FOUND, "the key of another machine");
    let ids = [f.source.clone(), stranger];
    let allowed = granted(&f.pool, &ids).await.unwrap();
    assert!(allowed.len() == 1 && allowed.contains(&f.source), "{allowed:?}");
    let heir = Uuid::new_v4().to_string();
    cctui_server_sessions::session_overrides::claim(&f.pool, &heir, Some(&f.source)).await;
    let none = granted(&f.pool, &[heir]).await.unwrap();
    assert!(none.is_empty(), "naming a granted session as launch key passes nothing on");
    assert!(frames.try_recv().is_err(), "nothing was answered so far");

    answer(&f.state, (f.user, f.machine), &f.source, &yes).await.unwrap();
    let sent = format!("{:?}", frames.try_recv().expect("the answer goes to the child"));
    assert!(sent.contains("PermissionResponse") && sent.contains("allow: true"), "{sent}");
    let marked: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'text' FROM stream_events \
         WHERE session_id = $1 AND payload->>'role' = 'system_marker'",
    )
    .bind(&child)
    .fetch_optional(&f.pool)
    .await
    .unwrap();
    assert!(marked.is_some_and(|m| m.contains(&f.source)), "the transcript says who answered");
    let again = answer(&f.state, (f.user, f.machine), &f.source, &yes).await.unwrap_err();
    assert_eq!(again.status(), StatusCode::CONFLICT);
    cleanup(&f).await;
}
