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

/// Key and parts.
type Unfinished = (String, BTreeMap<u32, Vec<u8>>);
type Objects = BTreeMap<String, (Vec<u8>, SystemTime)>;

#[derive(Clone, Default)]
pub struct FakeS3 {
    objects: Arc<Mutex<Objects>>,
    /// Unfinished uploads: key and parts by id.
    uploads: Arc<Mutex<BTreeMap<String, Unfinished>>>,
}

impl FakeS3 {
    pub async fn start() -> (Self, BlobStore) {
        cctui_server_kernel::client::install_crypto_provider();
        let fake = Self::default();
        let app = Router::new()
            .route("/{*path}", any(handle).layer(axum::extract::DefaultBodyLimit::disable()))
            .with_state(fake.clone());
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

    pub fn unfinished(&self) -> usize {
        self.uploads.lock().unwrap().len()
    }

    /// The requests about an upload in parts; `None` for every other one.
    #[allow(clippy::significant_drop_tightening)]
    fn multipart(&self, method: &Method, key: &str, query: &str, body: &[u8]) -> Option<Response> {
        let param = |name: &str| {
            query
                .split('&')
                .find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
                .map(percent_decode)
        };
        let mut uploads = self.uploads.lock().unwrap();
        if *method == Method::POST && query.starts_with("uploads") {
            let id = uuid::Uuid::new_v4().to_string();
            uploads.insert(id.clone(), (key.to_owned(), BTreeMap::new()));
            return Some(format!("<R><UploadId>{id}</UploadId></R>").into_response());
        }
        let id = param("uploadId")?;
        let Some((_, parts)) = uploads.get_mut(&id) else {
            return Some(StatusCode::NOT_FOUND.into_response());
        };
        Some(match *method {
            Method::PUT => {
                let part = param("partNumber")?.parse().unwrap();
                parts.insert(part, body.to_vec());
                ([(header::ETAG, format!("\"{part}\""))], ()).into_response()
            }
            Method::POST => {
                let whole = parts.values().flatten().copied().collect();
                self.objects.lock().unwrap().insert(key.to_owned(), (whole, SystemTime::now()));
                uploads.remove(&id);
                "<CompleteMultipartUploadResult></CompleteMultipartUploadResult>".into_response()
            }
            _ => {
                uploads.remove(&id);
                StatusCode::NO_CONTENT.into_response()
            }
        })
    }

    fn list_unfinished(&self) -> String {
        let mut body = String::from("<ListMultipartUploadsResult>");
        for (id, (key, _)) in self.uploads.lock().unwrap().iter() {
            let _ = write!(
                body,
                "<Upload><Key>{key}</Key><UploadId>{id}</UploadId>\
                 <Initiated>2020-01-01T00:00:00.000Z</Initiated></Upload>"
            );
        }
        body + "</ListMultipartUploadsResult>"
    }

    pub fn count(&self) -> usize {
        self.objects.lock().unwrap().len()
    }

    pub fn holds(&self, hash: &str) -> bool {
        self.objects.lock().unwrap().contains_key(&format!("{PREFIX}{hash}"))
    }
}

async fn handle(
    State(fake): State<FakeS3>,
    method: Method,
    uri: Uri,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    let query = uri.query().unwrap_or_default();
    if method == Method::GET && path == format!("/{BUCKET}") && query.contains("uploads=") {
        return fake.list_unfinished().into_response();
    }
    if method == Method::GET && path == format!("/{BUCKET}") {
        return list(&fake, &uri).into_response();
    }
    let Some(key) = path.strip_prefix(&format!("/{BUCKET}/")).map(str::to_owned) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(answer) = fake.multipart(&method, &key, query, &body) {
        return answer;
    }
    let mut objects = fake.objects.lock().unwrap();
    let response = match method.as_str() {
        "PUT" if headers.contains_key("x-amz-copy-source") => {
            let source = headers["x-amz-copy-source"].to_str().unwrap();
            let source = source.strip_prefix(&format!("/{BUCKET}/")).unwrap();
            let Some((bytes, _)) = objects.get(source).cloned() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            objects.insert(key, (bytes, SystemTime::now()));
            "<CopyObjectResult></CopyObjectResult>".into_response()
        }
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
