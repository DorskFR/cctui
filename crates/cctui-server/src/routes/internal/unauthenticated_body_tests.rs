//! The body never ends, so a route that reads it first never answers.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode, header};
use cctui_proto::features::FeatureSet;
use futures_util::StreamExt;
use tower::ServiceExt;

use crate::state::AppState;

const MIB: usize = 1024 * 1024;

fn endless_body(polled: Arc<AtomicUsize>) -> Body {
    let first = futures_util::stream::once(async {
        Ok::<_, std::io::Error>(Bytes::from(vec![b'{'; 64 * 1024]))
    });
    Body::from_stream(first.chain(futures_util::stream::pending()).inspect(move |_| {
        polled.fetch_add(1, Ordering::SeqCst);
    }))
}

async fn refuse_unauthenticated(method: &str, uri: &str, declared_len: usize) {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://u:p@127.0.0.1:1/none")
        .unwrap();
    let mut state = AppState::for_test(pool);
    state.internal_secret = Some(Arc::from("internal-bus-secret"));
    let app = crate::outer_routes(FeatureSet::none()).router.with_state(state);
    let polled = Arc::new(AtomicUsize::new(0));
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, declared_len)
        .body(endless_body(polled.clone()))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(30), app.oneshot(request))
        .await
        .unwrap_or_else(|_| panic!("{method} {uri} waited for the body instead of answering 401"))
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{method} {uri}");
    assert_eq!(polled.load(Ordering::SeqCst), 0, "{method} {uri} read the body before the 401");
}

#[tokio::test(start_paused = true)]
async fn an_unauthenticated_blob_upload_is_refused_before_its_body_is_read() {
    refuse_unauthenticated("PUT", &format!("/api/v1/daemon/blobs/{}", "a".repeat(64)), 30 * MIB)
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_unauthenticated_bus_route_is_refused_before_its_body_is_read() {
    refuse_unauthenticated("POST", "/internal/bus/route", 30 * MIB).await;
}

#[tokio::test(start_paused = true)]
async fn an_unauthenticated_image_upload_is_refused_before_its_body_is_read() {
    refuse_unauthenticated("POST", "/api/v1/daemon/sessions/s1/images", 5 * MIB).await;
}
