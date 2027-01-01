//! Errors of the web page, written to this server's log.

use std::sync::LazyLock;
use std::time::Instant;

use axum::extract::DefaultBodyLimit;
use axum::http::{Method, StatusCode};
use axum::routing::post;
use axum::{Extension, Json};
use serde::Deserialize;

use crate::authz::Routes;
use cctui_server_extras::routes::peer::Limiter;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Human;

const BODY_LIMIT: usize = 4 * 1024;
const PER_USER_PER_MIN: usize = 10;

/// Of each text, in characters.
const TEXT_LIMIT: usize = 200;
const PLACES_LIMIT: usize = 8;

static BY_USER: LazyLock<Limiter> = LazyLock::new(Limiter::default);

#[derive(Deserialize)]
struct PageError {
    kind: String,
    message: String,
    at: Vec<String>,
    route: String,
    version: String,
}

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::POST],
        "/page-errors",
        post(log).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        Authn::Bearer,
        Human,
    )
}

fn short(text: &str) -> String {
    text.chars().take(TEXT_LIMIT).collect()
}

#[tracing::instrument(skip_all)]
async fn log(Extension(ctx): Extension<AuthContext>, Json(e): Json<PageError>) -> StatusCode {
    if !BY_USER.admit(&ctx.user_id.to_string(), PER_USER_PER_MIN, Instant::now()) {
        return StatusCode::TOO_MANY_REQUESTS;
    }
    let places: Vec<String> = e.at.iter().take(PLACES_LIMIT).map(|at| short(at)).collect();
    tracing::warn!(
        user_id = %ctx.user_id,
        kind = ?short(&e.kind),
        error = ?short(&e.message),
        at = ?places,
        route = ?short(&e.route),
        version = ?short(&e.version),
        "the web page reported an error"
    );
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::header;
    use axum::middleware::{self, Next};
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::*;
    use crate::state::AppState;
    use cctui_server_kernel::auth::Scope;

    fn app(ctx: Option<AuthContext>) -> Router {
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        let routes = register(Routes::new()).into_parts().0;
        let routes = match ctx {
            Some(ctx) => routes.layer(middleware::from_fn(move |mut req: Request, next: Next| {
                let ctx = ctx.clone();
                async move {
                    req.extensions_mut().insert(ctx);
                    next.run(req).await
                }
            })),
            None => routes,
        };
        routes.with_state(AppState::for_test(pool))
    }

    fn user(machine_id: Option<Uuid>) -> AuthContext {
        AuthContext {
            user_id: Uuid::new_v4(),
            key_id: Uuid::new_v4(),
            machine_id,
            scopes: std::iter::once(Scope::Read).collect(),
            expires_at: None,
        }
    }

    async fn send(app: &Router, message: &str) -> StatusCode {
        let body = serde_json::json!({
            "kind": "Error", "message": message, "at": ["a.js:1:2"], "route": "/", "version": "1"
        });
        let request = Request::builder()
            .method(Method::POST)
            .uri("/page-errors")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn only_a_signed_in_person_reports() {
        assert_eq!(send(&app(None), "x").await, StatusCode::UNAUTHORIZED);
        let machine = user(Some(Uuid::new_v4()));
        assert_eq!(send(&app(Some(machine)), "x").await, StatusCode::FORBIDDEN);
        assert_eq!(send(&app(Some(user(None))), "x").await, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn a_long_report_and_too_many_are_refused() {
        let app = app(Some(user(None)));
        assert_eq!(send(&app, &"x".repeat(BODY_LIMIT)).await, StatusCode::PAYLOAD_TOO_LARGE);
        for _ in 0..PER_USER_PER_MIN {
            assert_eq!(send(&app, "x").await, StatusCode::NO_CONTENT);
        }
        assert_eq!(send(&app, "x").await, StatusCode::TOO_MANY_REQUESTS);
    }

    #[test]
    fn texts_are_cut_between_characters() {
        assert_eq!(short(&"é".repeat(500)).chars().count(), TEXT_LIMIT);
    }
}
