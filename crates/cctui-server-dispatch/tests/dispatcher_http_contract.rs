//! The extracted HTTP dispatcher retains its external request/reply contract.
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use cctui_server_dispatch::dispatchers::http::HttpDispatcher;
use cctui_server_dispatch::dispatchers::{DispatchError, DispatchSpec, Dispatcher};
use serde_json::{Value, json};

type RecordedRequests = tokio::sync::mpsc::UnboundedReceiver<(HeaderMap, Value)>;

async fn fixture(
    status: StatusCode,
    response: Value,
) -> (HttpDispatcher, RecordedRequests, tokio::task::JoinHandle<()>) {
    cctui_server_kernel::client::install_crypto_provider();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new().route(
        "/dispatch",
        axum::routing::post(move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
            let response = response.clone();
            tx.send((headers, body)).unwrap();
            async move { (status, axum::Json(response)) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/dispatch", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client =
        reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
    (HttpDispatcher::new("remote", url, Some("fixture-token".into()), client), rx, server)
}

#[tokio::test]
async fn http_dispatch_preserves_payload_auth_and_queue_status() {
    let (dispatcher, mut rx, server) = fixture(StatusCode::OK, json!({
        "handle": "job/worker", "namespace": "automation", "status": "deduplicated", "queue_position": 3
    })).await;
    let payload = json!({"prompt_file": "review", "env": {"TEST_SECRET": "fixture"}});
    let reply = dispatcher
        .dispatch(&DispatchSpec {
            session_id: "run-http",
            timeout_minutes: Some(15),
            reply_url: Some("https://example.invalid/reply"),
            dedup_key: Some("worker-dedup"),
            payload: &payload,
        })
        .await
        .unwrap();
    let (headers, body) = rx.recv().await.unwrap();
    assert_eq!(headers["authorization"], "Bearer fixture-token");
    assert_eq!(
        body,
        json!({"session_id": "run-http", "timeout_minutes": 15,
        "reply_url": "https://example.invalid/reply", "payload": payload})
    );
    assert_eq!(reply.handle, "job/worker");
    assert_eq!(reply.namespace.as_deref(), Some("automation"));
    assert_eq!(reply.status.as_deref(), Some("deduplicated"));
    assert_eq!(reply.queue_position, Some(3));
    server.abort();
}

const fn spec<'a>(
    session_id: &'a str,
    dedup_key: Option<&'a str>,
    payload: &'a Value,
) -> DispatchSpec<'a> {
    DispatchSpec { session_id, timeout_minutes: None, reply_url: None, dedup_key, payload }
}

#[tokio::test]
async fn repeats_of_one_dispatch_carry_the_same_dedup_header() {
    let (dispatcher, mut rx, server) = fixture(StatusCode::OK, json!({"handle": "job/w"})).await;
    let payload = json!({});
    let mut keys = Vec::new();
    for (session_id, dedup_key) in [
        ("run-1", Some("triage: Überprüfung\n1")),
        ("run-2", Some("triage: Überprüfung\n1")),
        ("run-3", Some("triage-2")),
        ("run-4", None),
        ("run-5", Some("run-4")),
    ] {
        dispatcher.dispatch(&spec(session_id, dedup_key, &payload)).await.unwrap();
        let (headers, _) = rx.recv().await.unwrap();
        keys.push(headers["x-cctui-dedup-key"].to_str().unwrap().to_owned());
    }
    assert_eq!(keys[0], keys[1], "two deliveries of one task are one run");
    assert_ne!(keys[0], keys[2]);
    assert_ne!(keys[2], keys[3]);
    assert_eq!(keys[3], keys[4], "a retry naming the session id joins the run without a key");
    server.abort();
}

#[tokio::test]
async fn a_dispatch_the_endpoint_may_have_placed_is_unconfirmed() {
    let payload = json!({});
    for (status, response) in [
        (StatusCode::OK, json!({"accepted": true})),
        (StatusCode::GATEWAY_TIMEOUT, json!({"error": "upstream timed out"})),
    ] {
        let (dispatcher, _rx, server) = fixture(status, response).await;
        let error = dispatcher.dispatch(&spec("run", None, &payload)).await.unwrap_err();
        assert!(matches!(error, DispatchError::Unconfirmed(_)), "{status}: {error}");
        server.abort();
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/dispatch", listener.local_addr().unwrap());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let dispatcher = HttpDispatcher::new("remote", url, None, client);
    let hang_up = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 1024];
        let _ = socket.read(&mut request).await.unwrap();
    });
    let lost = dispatcher.dispatch(&spec("run", None, &payload)).await.unwrap_err();
    assert!(matches!(lost, DispatchError::Unconfirmed(_)), "the answer was lost: {lost}");
    hang_up.await.unwrap();
    let offline = dispatcher.dispatch(&spec("run", None, &payload)).await.unwrap_err();
    assert!(matches!(offline, DispatchError::Backend(_)), "nobody was listening: {offline}");
}

#[tokio::test]
async fn older_http_dispatchers_can_omit_status_and_optional_fields() {
    let (dispatcher, mut rx, server) =
        fixture(StatusCode::OK, json!({"handle": "legacy/worker"})).await;
    let reply = dispatcher
        .dispatch(&DispatchSpec {
            session_id: "run-legacy",
            timeout_minutes: None,
            reply_url: None,
            dedup_key: None,
            payload: &json!({}),
        })
        .await
        .unwrap();
    assert_eq!(rx.recv().await.unwrap().1, json!({"session_id": "run-legacy", "payload": {}}));
    assert_eq!(reply.status, None);
    assert_eq!(reply.queue_position, None);
    assert_eq!(reply.namespace, None);
    server.abort();
}

#[tokio::test]
async fn http_dispatch_distinguishes_invalid_input_from_backend_failure() {
    for status in [StatusCode::BAD_REQUEST, StatusCode::SERVICE_UNAVAILABLE] {
        let (dispatcher, _rx, server) = fixture(status, json!({"error": "refused"})).await;
        let error = dispatcher
            .dispatch(&DispatchSpec {
                session_id: "run-refused",
                timeout_minutes: None,
                reply_url: None,
                dedup_key: None,
                payload: &json!({}),
            })
            .await
            .unwrap_err();
        assert_eq!(
            matches!(error, DispatchError::InvalidIntent(_)),
            status == StatusCode::BAD_REQUEST
        );
        assert_eq!(matches!(error, DispatchError::Backend(_)), status != StatusCode::BAD_REQUEST);
        server.abort();
    }
}
