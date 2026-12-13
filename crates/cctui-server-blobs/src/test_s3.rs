//! Does not verify signatures: `cctui-aws`' own fake covers signing.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;

use crate::blob_store::{BlobStore, Config, S3Config};

const BUCKET: &str = "blobs-test";
pub const PREFIX: &str = "blobs/";

type Objects = BTreeMap<String, (Vec<u8>, SystemTime)>;

#[derive(Clone, Default)]
pub struct FakeS3 {
    objects: Arc<Mutex<Objects>>,
}

impl FakeS3 {
    pub async fn start() -> (Self, BlobStore) {
        cctui_server_kernel::client::install_crypto_provider();
        let fake = Self::default();
        let app = Router::new().route("/{*path}", any(handle)).with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let store = BlobStore::from_config(Config::S3(S3Config {
            endpoint: format!("http://{addr}"),
            bucket: BUCKET.to_owned(),
            region: "us-east-1".to_owned(),
            access_key_id: "AKIDBLOBTEST".to_owned(),
            secret_access_key: "blob-test-secret".to_owned(),
            prefix: PREFIX.to_owned(),
        }))
        .unwrap();
        (fake, store)
    }

    pub fn age(&self, hash: &str, by: Duration) {
        self.objects
            .lock()
            .unwrap()
            .get_mut(&format!("{PREFIX}{hash}"))
            .expect("object stored")
            .1 = SystemTime::now() - by;
    }

    pub fn holds(&self, hash: &str) -> bool {
        self.objects.lock().unwrap().contains_key(&format!("{PREFIX}{hash}"))
    }
}

async fn handle(State(fake): State<FakeS3>, method: Method, uri: Uri, body: Bytes) -> Response {
    let path = uri.path();
    if method == Method::GET && path == format!("/{BUCKET}") {
        return list(&fake, &uri).into_response();
    }
    let Some(key) = path.strip_prefix(&format!("/{BUCKET}/")).map(str::to_owned) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut objects = fake.objects.lock().unwrap();
    let response = match method.as_str() {
        "PUT" => {
            objects.insert(key, (body.to_vec(), SystemTime::now()));
            StatusCode::OK.into_response()
        }
        "GET" => objects.get(&key).map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |(b, _)| b.clone().into_response(),
        ),
        "HEAD" => objects.get(&key).map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |(b, _)| ([(header::CONTENT_LENGTH, b.len())], ()).into_response(),
        ),
        "DELETE" => {
            objects.remove(&key);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    drop(objects);
    response
}

fn list(fake: &FakeS3, uri: &Uri) -> String {
    let param = |name: &str| {
        uri.query()?.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == name).then(|| percent_decode(v))
        })
    };
    let prefix = param("prefix").unwrap_or_default();
    let after = param("start-after").unwrap_or_default();
    let max: usize = param("max-keys").and_then(|m| m.parse().ok()).unwrap_or(1000);
    let listed: Vec<(String, SystemTime)> = fake
        .objects
        .lock()
        .unwrap()
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix) && **k > after)
        .take(max)
        .map(|(k, (_, modified))| (k.clone(), *modified))
        .collect();
    let mut body = String::from("<ListBucketResult>");
    for (key, modified) in listed {
        let at: sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc> = modified.into();
        let at = at.format("%Y-%m-%dT%H:%M:%S%.3fZ");
        let _ =
            write!(body, "<Contents><Key>{key}</Key><LastModified>{at}</LastModified></Contents>");
    }
    body.push_str("</ListBucketResult>");
    body
}

fn percent_decode(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push(u8::from_str_radix(&encoded[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}
