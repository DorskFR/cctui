use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_sessions::routes::daemon::gateway_env::gateway_env_for;
use cctui_server_sessions::routes::session_settings::{get_session_settings, put_session_settings};
use serde_json::{Value, json};

use super::tests::{Fixture, cleanup, fixture, session};

async fn change(f: &Fixture, who: &AuthContext, body: Value) -> Result<(), StatusCode> {
    put_session_settings(
        State(f.state.clone()),
        Extension(who.clone()),
        Path(f.source.clone()),
        axum::Json(body),
    )
    .await
    .map(drop)
    .map_err(|e| e.status())
}

async fn denied_at_launch(f: &Fixture, id: &str) -> Value {
    let pull = gateway_env_for(&f.state, f.user, f.machine, id, true).await.expect("pull");
    for rule in pull.deny_rules.expect("the daemon keeps them") {
        assert!(pull.settings.as_ref().unwrap().to_string().contains(&rule), "{rule}");
    }
    pull.settings.map_or(Value::Null, |s| s["permissions"]["deny"].clone())
}

#[tokio::test]
async fn only_a_person_changes_a_session_and_never_its_safety_settings() {
    let Some(f) = fixture("session_settings_locked").await else { return };
    let read = |id: String| get_session_settings(State(f.state.clone()), Path(id));
    let before = read(f.source.clone()).await.unwrap().0;
    for key in ["hook_policy", "soft_limits", "secret_scrubbing"] {
        let body = json!({ key: false, "skip_rules": true });
        assert_eq!(change(&f, &f.ctx, body).await, Err(StatusCode::FORBIDDEN), "{key}");
    }
    let machine = AuthContext { machine_id: Some(f.machine), ..f.ctx.clone() };
    for body in [json!({ "skip_rules": true }), json!({ "allow_worktrees": true })] {
        assert_eq!(change(&f, &machine, body).await, Err(StatusCode::FORBIDDEN), "its own key");
    }
    assert_eq!(read(f.source.clone()).await.unwrap().0, before, "nothing changed so far");

    change(&f, &f.ctx, json!({ "skip_rules": true })).await.unwrap();
    assert!(read(f.source.clone()).await.unwrap().0.skip_rules);
    let other = session(&f.pool, f.user, f.machine).await;
    assert!(!read(other).await.unwrap().0.skip_rules, "another session is not touched");
    cleanup(&f).await;
}

#[tokio::test]
async fn the_users_deny_rules_reach_every_launch_and_only_when_switched_on() {
    let Some(f) = fixture("deny_rules_at_launch").await else { return };
    assert_eq!(denied_at_launch(&f, &f.source).await, Value::Null, "no list, nothing new");
    sqlx::query(
        "INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2) \
         ON CONFLICT (user_id) DO UPDATE SET data = EXCLUDED.data",
    )
    .bind(f.user)
    .bind(json!({ "denyRules": [
        { "rule": "Read(~/.aws/**)", "on": true },
        { "rule": "Bash(rm *)", "on": false },
    ] }))
    .execute(&f.pool)
    .await
    .unwrap();
    let other = session(&f.pool, f.user, f.machine).await;
    for id in [&f.source, &other] {
        assert_eq!(denied_at_launch(&f, id).await, json!(["Read(~/.aws/**)"]));
    }
    change(&f, &f.ctx, json!({ "allow_worktrees": true, "skip_rules": true })).await.unwrap();
    assert_eq!(denied_at_launch(&f, &f.source).await, json!(["Read(~/.aws/**)"]));
    sqlx::query("DELETE FROM session_overrides WHERE session_key = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .ok();
    cleanup(&f).await;
}
