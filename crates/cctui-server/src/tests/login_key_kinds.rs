use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cctui_server_kernel::auth::{AuthContext, ClientGrant, KeyKind, Principal, Scope, sha256_hex};
use cctui_server_kernel::context::KernelContext;
use tower::ServiceExt;
use uuid::Uuid;

use crate::state::AppState;

fn principal(kind: KeyKind) -> Principal {
    let machine_id = (kind == KeyKind::Machine).then(Uuid::new_v4);
    let ctx = AuthContext {
        user_id: Uuid::new_v4(),
        key_id: Uuid::new_v4(),
        machine_id,
        scopes: Scope::all().into_iter().collect(),
        expires_at: None,
    };
    let bound = (kind == KeyKind::Worker).then(|| "sess-1".to_owned());
    Principal { ctx, bound, kind }
}

async fn login(state: &AppState, token: &str) -> (StatusCode, bool) {
    let app = axum::Router::new()
        .route(
            "/api/v1/auth/login",
            axum::routing::post(cctui_server_accounts::routes::auth::login::<AppState>),
        )
        .with_state(state.clone());
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::json!({ "token": token }).to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    (response.status(), response.headers().contains_key(header::SET_COOKIE))
}

#[tokio::test]
async fn login_sets_a_cookie_only_for_a_human_key() {
    let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
    pool.close().await;
    let state = AppState::for_test(pool);
    let kinds = [
        ("human", KeyKind::Human),
        ("machine", KeyKind::Machine),
        ("dispatcher", KeyKind::Dispatcher),
        ("worker", KeyKind::Worker),
        ("plugin", KeyKind::Plugin("ghreview".to_owned())),
        (
            "client",
            KeyKind::Client(ClientGrant {
                key_id: Uuid::nil(),
                label: None,
                profile_id: Uuid::nil(),
                machine_id: Uuid::nil(),
                working_dir: "/w".to_owned(),
            }),
        ),
    ];
    for (token, kind) in &kinds {
        state.auth_config().seed_principal(&sha256_hex(token), principal(kind.clone()));
    }
    let mut outcomes = Vec::new();
    for (token, _) in kinds {
        outcomes.push((token, login(&state, token).await));
    }
    assert_eq!(
        outcomes,
        [
            ("human", (StatusCode::NO_CONTENT, true)),
            ("machine", (StatusCode::FORBIDDEN, false)),
            ("dispatcher", (StatusCode::FORBIDDEN, false)),
            ("worker", (StatusCode::FORBIDDEN, false)),
            ("plugin", (StatusCode::FORBIDDEN, false)),
            ("client", (StatusCode::FORBIDDEN, false)),
        ]
    );
    assert_eq!(login(&state, "unknown").await, (StatusCode::UNAUTHORIZED, false));
}
