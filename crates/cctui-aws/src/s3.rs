use std::fmt;
use std::time::{Duration, SystemTime};

use reqwest::{Method, StatusCode};
use sha2::{Digest as _, Sha256};

use crate::AwsCredentials;
use crate::sigv4::{self, Request, Scope, UNSIGNED_PAYLOAD};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_TIMEOUT: Duration = Duration::from_mins(1);
/// A streamed object may be large and its other end slow.
const STREAM_TIMEOUT: Duration = Duration::from_hours(1);
const MAX_KEY_BYTES: usize = 1024;

pub struct S3Client {
    http: reqwest::Client,
    origin: String,
    host: String,
    bucket: String,
    region: String,
    creds: AwsCredentials,
}

impl fmt::Debug for S3Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Client")
            .field("origin", &self.origin)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("creds", &self.creds)
            .finish_non_exhaustive()
    }
}

impl S3Client {
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    #[must_use]
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn new(
        endpoint: &str,
        bucket: &str,
        region: &str,
        creds: AwsCredentials,
    ) -> anyhow::Result<Self> {
        Self::with_timeout(endpoint, bucket, region, creds, DEFAULT_TIMEOUT)
    }

    pub fn with_timeout(
        endpoint: &str,
        bucket: &str,
        region: &str,
        creds: AwsCredentials,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        let (origin, host) = parse_endpoint(endpoint)?;
        anyhow::ensure!(
            !bucket.is_empty() && !bucket.contains('/') && bucket != "." && bucket != "..",
            "invalid S3 bucket name {bucket:?}"
        );
        anyhow::ensure!(!region.is_empty(), "S3 region is empty");
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { http, origin, host, bucket: bucket.to_owned(), region: region.to_owned(), creds })
    }

    pub async fn put_object(
        &self,
        key: &str,
        bytes: &[u8],
        sha256_hex: &str,
    ) -> anyhow::Result<()> {
        let resp = self.send(Method::PUT, key, Some((bytes, sha256_hex))).await?;
        if resp.status().is_success() {
            return Ok(());
        }
        Err(failure(resp, "PUT", key).await)
    }

    pub async fn get_object(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let resp = self.send(Method::GET, key, None).await?;
        match resp.status() {
            StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => {
                let body = resp.bytes().await.map_err(|e| transport("GET", key, e))?;
                Ok(Some(body.to_vec()))
            }
            _ => Err(failure(resp, "GET", key).await),
        }
    }

    /// Opens an upload in parts. It stays, with every part it was given, until it
    /// is completed or aborted.
    pub async fn create_multipart(&self, key: &str) -> anyhow::Result<String> {
        let body = self.multipart(Method::POST, key, "uploads=", String::new()).await?;
        xml_element(&body, "UploadId")
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("s3 POST {key}: no upload id"))
    }

    /// Stores one part, of `size` bytes, as it arrives, never holding it.
    /// Yields its tag.
    pub async fn upload_part<S, E>(
        &self,
        key: &str,
        upload: &str,
        part: u32,
        size: u64,
        body: S,
    ) -> anyhow::Result<String>
    where
        S: futures_util::Stream<Item = Result<Vec<u8>, E>> + Send + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        let query = format!("partNumber={part}&uploadId={}", sigv4::uri_encode(upload, false));
        let path = self.object_path(key)?;
        let resp = self
            .signed(Method::PUT, &path, &query, UNSIGNED_PAYLOAD, None)
            .header(reqwest::header::CONTENT_LENGTH, size)
            .timeout(STREAM_TIMEOUT)
            .body(reqwest::Body::wrap_stream(body))
            .send()
            .await
            .map_err(|e| transport("PUT", key, e))?;
        if !resp.status().is_success() {
            return Err(failure(resp, "PUT", key).await);
        }
        resp.headers()
            .get(reqwest::header::ETAG)
            .and_then(|tag| tag.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("s3 PUT {key}: part without a tag"))
    }

    /// Makes one object of the parts, which have to be in order.
    pub async fn complete_multipart(
        &self,
        key: &str,
        upload: &str,
        parts: &[(u32, String)],
    ) -> anyhow::Result<()> {
        use fmt::Write as _;
        let mut body = String::from("<CompleteMultipartUpload>");
        for (number, tag) in parts {
            let tag = tag.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
            let _ =
                write!(body, "<Part><PartNumber>{number}</PartNumber><ETag>{tag}</ETag></Part>");
        }
        body.push_str("</CompleteMultipartUpload>");
        let query = format!("uploadId={}", sigv4::uri_encode(upload, false));
        self.multipart(Method::POST, key, &query, body).await.map(drop)
    }

    /// Removes an unfinished upload and its parts. One that is gone already
    /// counts as aborted.
    pub async fn abort_multipart(&self, key: &str, upload: &str) -> anyhow::Result<()> {
        let query = format!("uploadId={}", sigv4::uri_encode(upload, false));
        let path = self.object_path(key)?;
        let resp = self
            .signed(Method::DELETE, &path, &query, UNSIGNED_PAYLOAD, None)
            .send()
            .await
            .map_err(|e| transport("DELETE", key, e))?;
        if resp.status().is_success() || resp.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(failure(resp, "DELETE", key).await)
    }

    /// Up to 1000 unfinished uploads under `prefix`.
    pub async fn list_multipart(&self, prefix: &str) -> anyhow::Result<Vec<UnfinishedUpload>> {
        let query = format!("prefix={}&uploads=", sigv4::uri_encode(prefix, false));
        let path = sigv4::s3_canonical_uri(&format!("/{}", self.bucket));
        let resp = self.request(Method::GET, &path, &query, None, "LIST", prefix).await?;
        if !resp.status().is_success() {
            return Err(failure(resp, "LIST", prefix).await);
        }
        let body = resp.text().await.map_err(|e| transport("LIST", prefix, e))?;
        parse_unfinished(&body)
            .ok_or_else(|| anyhow::anyhow!("s3 LIST {prefix}: unreadable list of uploads"))
    }

    fn object_path(&self, key: &str) -> anyhow::Result<String> {
        check_key(key)?;
        Ok(sigv4::s3_canonical_uri(&format!("/{}/{key}", self.bucket)))
    }

    /// Sends a request about an upload as a whole; the answer may be a failure
    /// in spite of its 200.
    async fn multipart(
        &self,
        method: Method,
        key: &str,
        query: &str,
        body: String,
    ) -> anyhow::Result<String> {
        let path = self.object_path(key)?;
        let op = method.as_str().to_owned();
        let resp = self
            .signed(method, &path, query, &sha256_hex(body.as_bytes()), None)
            .header(reqwest::header::CONTENT_LENGTH, body.len())
            .timeout(STREAM_TIMEOUT)
            .body(body)
            .send()
            .await
            .map_err(|e| transport(&op, key, e))?;
        if !resp.status().is_success() {
            return Err(failure(resp, &op, key).await);
        }
        let body = resp.text().await.map_err(|e| transport(&op, key, e))?;
        anyhow::ensure!(
            !body.contains("<Error>"),
            "s3 {op} {key}: {}",
            xml_code(&body).unwrap_or("failed")
        );
        Ok(body)
    }

    /// Copies an object inside the bucket; the bytes never leave the store.
    pub async fn copy_object(&self, from: &str, to: &str) -> anyhow::Result<()> {
        check_key(from)?;
        check_key(to)?;
        let source = sigv4::s3_canonical_uri(&format!("/{}/{from}", self.bucket));
        let path = sigv4::s3_canonical_uri(&format!("/{}/{to}", self.bucket));
        let resp = self
            .signed(Method::PUT, &path, "", UNSIGNED_PAYLOAD, Some(&source))
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .timeout(STREAM_TIMEOUT)
            .send()
            .await
            .map_err(|e| transport("COPY", to, e))?;
        if !resp.status().is_success() {
            return Err(failure(resp, "COPY", to).await);
        }
        // S3 may answer 200 and report the failure in the body.
        let body = resp.text().await.map_err(|e| transport("COPY", to, e))?;
        anyhow::ensure!(
            !body.contains("<Error>"),
            "s3 COPY {to}: {}",
            xml_code(&body).unwrap_or("failed")
        );
        Ok(())
    }

    /// An object to be read piece by piece.
    pub async fn open_object(&self, key: &str) -> anyhow::Result<Option<ObjectBody>> {
        check_key(key)?;
        let path = sigv4::s3_canonical_uri(&format!("/{}/{key}", self.bucket));
        let resp = self
            .signed(Method::GET, &path, "", UNSIGNED_PAYLOAD, None)
            .timeout(STREAM_TIMEOUT)
            .send()
            .await
            .map_err(|e| transport("GET", key, e))?;
        match resp.status() {
            StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => Ok(Some(ObjectBody { resp, key: key.to_owned() })),
            _ => Err(failure(resp, "GET", key).await),
        }
    }

    pub async fn head_object(&self, key: &str) -> anyhow::Result<Option<u64>> {
        let resp = self.send(Method::HEAD, key, None).await?;
        match resp.status() {
            StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => resp
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Some)
                .ok_or_else(|| anyhow::anyhow!("s3 HEAD {key}: no content-length")),
            s => anyhow::bail!("s3 HEAD {key}: {s}"),
        }
    }

    pub async fn delete_object(&self, key: &str) -> anyhow::Result<()> {
        let resp = self.send(Method::DELETE, key, None).await?;
        let status = resp.status();
        if status.is_success() || status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(failure(resp, "DELETE", key).await)
    }

    /// One page of keys under `prefix` after `start_after`, in key order; S3
    /// caps `max_keys` at 1000.
    pub async fn list_objects(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: u16,
    ) -> anyhow::Result<Vec<ListedObject>> {
        let mut pairs = vec![
            ("list-type", "2".to_owned()),
            ("max-keys", max_keys.min(1000).to_string()),
            ("prefix", prefix.to_owned()),
        ];
        if let Some(after) = start_after {
            pairs.push(("start-after", after.to_owned()));
        }
        let query = pairs
            .iter()
            .map(|(k, v)| format!("{k}={}", sigv4::uri_encode(v, false)))
            .collect::<Vec<_>>()
            .join("&");
        let path = sigv4::s3_canonical_uri(&format!("/{}", self.bucket));
        let resp = self.request(Method::GET, &path, &query, None, "LIST", prefix).await?;
        if !resp.status().is_success() {
            return Err(failure(resp, "LIST", prefix).await);
        }
        let body = resp.text().await.map_err(|e| transport("LIST", prefix, e))?;
        parse_listing(&body).ok_or_else(|| anyhow::anyhow!("s3 LIST {prefix}: unreadable listing"))
    }

    async fn send(
        &self,
        method: Method,
        key: &str,
        body: Option<(&[u8], &str)>,
    ) -> anyhow::Result<reqwest::Response> {
        check_key(key)?;
        let path = sigv4::s3_canonical_uri(&format!("/{}/{key}", self.bucket));
        let op = method.as_str().to_owned();
        self.request(method, &path, "", body, &op, key).await
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        query: &str,
        body: Option<(&[u8], &str)>,
        op: &str,
        key: &str,
    ) -> anyhow::Result<reqwest::Response> {
        let payload_hash = body.map_or(UNSIGNED_PAYLOAD, |(_, hash)| hash);
        let mut builder = self.signed(method, path, query, payload_hash, None);
        if let Some((bytes, _)) = body {
            builder = builder.body(bytes.to_vec());
        }
        builder.send().await.map_err(|e| transport(op, key, e))
    }

    fn signed(
        &self,
        method: Method,
        path: &str,
        query: &str,
        payload_hash: &str,
        copy_source: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut headers = vec![("x-amz-content-sha256", payload_hash)];
        headers.extend(copy_source.map(|source| ("x-amz-copy-source", source)));
        let req = Request {
            method: method.as_str(),
            host: &self.host,
            path,
            query,
            headers: &headers,
            body: b"",
        };
        let scope = Scope { region: &self.region, service: "s3" };
        let now = SystemTime::now();
        let signed = sigv4::sign_with_payload_hash(&self.creds, scope, &req, payload_hash, now);
        let url = if query.is_empty() {
            format!("{}{path}", self.origin)
        } else {
            format!("{}{path}?{query}", self.origin)
        };
        let mut builder = self.http.request(method, url);
        for (k, v) in headers {
            builder = builder.header(k, v);
        }
        for (k, v) in signed {
            builder = builder.header(k, v);
        }
        builder
    }
}

/// The body of an object, handed out in the pieces it arrives in.
#[derive(Debug)]
pub struct ObjectBody {
    resp: reqwest::Response,
    key: String,
}

impl ObjectBody {
    pub async fn chunk(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        let chunk = self.resp.chunk().await.map_err(|e| transport("GET", &self.key, e))?;
        Ok(chunk.map(|c| c.to_vec()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedObject {
    pub key: String,
    pub last_modified: SystemTime,
}

/// An upload in parts that was neither completed nor aborted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedUpload {
    pub key: String,
    pub id: String,
    pub initiated: SystemTime,
}

fn parse_unfinished(xml: &str) -> Option<Vec<UnfinishedUpload>> {
    if !xml.contains("<ListMultipartUploadsResult") {
        return None;
    }
    let mut uploads = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Upload>") {
        let tail = &rest[start + "<Upload>".len()..];
        let end = tail.find("</Upload>")?;
        let entry = &tail[..end];
        let initiated = chrono::DateTime::parse_from_rfc3339(xml_element(entry, "Initiated")?);
        uploads.push(UnfinishedUpload {
            key: xml_unescape(xml_element(entry, "Key")?)?,
            id: xml_unescape(xml_element(entry, "UploadId")?)?,
            initiated: initiated.ok()?.into(),
        });
        rest = &tail[end..];
    }
    Some(uploads)
}

fn parse_listing(xml: &str) -> Option<Vec<ListedObject>> {
    if !xml.contains("<ListBucketResult") {
        return None;
    }
    let mut objects = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Contents>") {
        let tail = &rest[start + "<Contents>".len()..];
        let end = tail.find("</Contents>")?;
        let entry = &tail[..end];
        let key = xml_unescape(xml_element(entry, "Key")?)?;
        let modified = chrono::DateTime::parse_from_rfc3339(xml_element(entry, "LastModified")?);
        objects.push(ListedObject { key, last_modified: modified.ok()?.into() });
        rest = &tail[end..];
    }
    Some(objects)
}

pub(crate) fn xml_element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let len = xml[start..].find(&format!("</{name}>"))?;
    Some(&xml[start..start + len])
}

fn xml_unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let semi = rest[amp..].find(';')? + amp;
        let entity = &rest[amp + 1..semi];
        let ch = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = entity.strip_prefix("#x").map_or_else(
                    || entity.strip_prefix('#').and_then(|d| d.parse().ok()),
                    |h| u32::from_str_radix(h, 16).ok(),
                )?;
                char::from_u32(code)?
            }
        };
        out.push(ch);
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    Some(out)
}

fn parse_endpoint(endpoint: &str) -> anyhow::Result<(String, String)> {
    let url = reqwest::Url::parse(endpoint.trim())
        .map_err(|e| anyhow::anyhow!("S3 endpoint is not a URL: {e}"))?;
    anyhow::ensure!(matches!(url.scheme(), "http" | "https"), "S3 endpoint must use http or https");
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none(),
        "S3 endpoint must not carry credentials"
    );
    anyhow::ensure!(
        url.query().is_none() && url.fragment().is_none() && url.path() == "/",
        "S3 endpoint must be scheme://host[:port] with no path"
    );
    let name = url.host_str().ok_or_else(|| anyhow::anyhow!("S3 endpoint has no host"))?;
    let host = url.port().map_or_else(|| name.to_owned(), |port| format!("{name}:{port}"));
    Ok((format!("{}://{host}", url.scheme()), host))
}

/// URL parsing drops `.` and `..` segments, which would send a path other than
/// the one signed.
fn check_key(key: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !key.is_empty()
            && key.len() <= MAX_KEY_BYTES
            && key.split('/').all(|segment| segment != "." && segment != ".."),
        "invalid S3 object key {key:?}"
    );
    Ok(())
}

fn transport(op: &str, key: &str, e: reqwest::Error) -> anyhow::Error {
    anyhow::Error::new(e.without_url()).context(format!("s3 {op} {key}"))
}

async fn failure(resp: reqwest::Response, op: &str, key: &str) -> anyhow::Error {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    xml_code(&body).map_or_else(
        || anyhow::anyhow!("s3 {op} {key}: {status}"),
        |code| anyhow::anyhow!("s3 {op} {key}: {status} {code}"),
    )
}

fn xml_code(xml: &str) -> Option<&str> {
    let code = xml_element(xml, "Code")?.trim();
    (!code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(code)
}

#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::{Body, Bytes};
    use axum::extract::State;
    use axum::http::{HeaderMap, Uri, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;

    const KEY_ID: &str = "AKIDS3TEST";
    const SECRET: &str = "s3-secret-never-shown";
    const BUCKET: &str = "cctui-1";

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Seen {
        method: String,
        path: String,
        content_sha256: String,
    }

    #[derive(Clone, Default)]
    struct Fake {
        objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
        headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
    }

    /// Recomputes the signature from what arrived on the wire, so a path that
    /// differs from the signed one is rejected like a real S3 would.
    fn signature_matches(method: &str, path: &str, query: &str, headers: &HeaderMap) -> bool {
        let amz_date = header_str(headers, "x-amz-date");
        let Ok(date) = chrono::NaiveDateTime::parse_from_str(amz_date, "%Y%m%dT%H%M%SZ") else {
            return false;
        };
        let now: SystemTime = date.and_utc().into();
        let payload = header_str(headers, "x-amz-content-sha256");
        let signed_headers = [("x-amz-content-sha256", payload)];
        let req = Request {
            method,
            host: header_str(headers, "host"),
            path,
            query: &sigv4::canonical_query(query),
            headers: &signed_headers,
            body: b"",
        };
        let creds = AwsCredentials::new(KEY_ID, SECRET);
        let scope = Scope { region: "us-east-1", service: "s3" };
        let want = sigv4::sign_with_payload_hash(&creds, scope, &req, payload, now);
        want.iter().any(|(k, v)| *k == "authorization" && v == header_str(headers, "authorization"))
    }

    async fn handle(
        State(fake): State<Fake>,
        method: axum::http::Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let path = uri.path().to_owned();
        let content_sha256 = header_str(&headers, "x-amz-content-sha256").to_owned();
        fake.seen.lock().unwrap().push(Seen {
            method: method.to_string(),
            path: path.clone(),
            content_sha256: content_sha256.clone(),
        });
        if !signature_matches(method.as_str(), &path, uri.query().unwrap_or(""), &headers) {
            return (StatusCode::FORBIDDEN, "<Error><Code>SignatureDoesNotMatch</Code></Error>")
                .into_response();
        }
        if method == axum::http::Method::GET && path == format!("/{BUCKET}") {
            return list(&fake, &uri).into_response();
        }
        let Some(key) = path.strip_prefix(&format!("/{BUCKET}/")).map(str::to_owned) else {
            return (StatusCode::NOT_FOUND, "<Error><Code>NoSuchBucket</Code></Error>")
                .into_response();
        };
        let mut objects = fake.objects.lock().unwrap();
        match method.as_str() {
            "PUT" => {
                if content_sha256 != sha256_hex(&body) {
                    return (StatusCode::BAD_REQUEST, "<Error><Code>BadDigest</Code></Error>")
                        .into_response();
                }
                objects.insert(key, body.to_vec());
                StatusCode::OK.into_response()
            }
            "GET" | "HEAD" if content_sha256 != UNSIGNED_PAYLOAD => {
                StatusCode::BAD_REQUEST.into_response()
            }
            "GET" => objects.get(&key).map_or_else(
                || (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code></Error>").into_response(),
                |bytes| bytes.clone().into_response(),
            ),
            "HEAD" => objects.get(&key).map_or_else(
                || StatusCode::NOT_FOUND.into_response(),
                |bytes| {
                    let mut resp = Response::new(Body::empty());
                    resp.headers_mut().insert(header::CONTENT_LENGTH, bytes.len().into());
                    resp
                },
            ),
            "DELETE" => {
                if objects.remove(&key).is_some() {
                    StatusCode::NO_CONTENT.into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    const LISTED_AT: &str = "2026-01-02T03:04:05.000Z";

    /// Stored keys are the encoded request paths; a listing shows them decoded,
    /// XML-escaped.
    fn list(fake: &Fake, uri: &Uri) -> String {
        let url = reqwest::Url::parse(&format!("http://fake{uri}")).unwrap();
        let param =
            |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
        let prefix = param("prefix").unwrap_or_default();
        let after = param("start-after").unwrap_or_default();
        let max: usize = param("max-keys").and_then(|m| m.parse().ok()).unwrap_or(1000);
        let mut keys: Vec<String> = fake
            .objects
            .lock()
            .unwrap()
            .keys()
            .map(|k| percent_decode(k))
            .filter(|k| k.starts_with(&prefix) && *k > after)
            .collect();
        keys.sort();
        let truncated = keys.len() > max;
        keys.truncate(max);
        let contents = keys.iter().fold(String::new(), |mut out, k| {
            use std::fmt::Write as _;
            let escaped = k.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            let _ = write!(
                out,
                "<Contents><Key>{escaped}</Key><LastModified>{LISTED_AT}</LastModified>\
                 <Size>1</Size></Contents>"
            );
            out
        });
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult>\
             <Name>{BUCKET}</Name><IsTruncated>{truncated}</IsTruncated>{contents}\
             </ListBucketResult>"
        )
    }

    fn percent_decode(encoded: &str) -> String {
        let bytes = encoded.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    async fn serve(fake: Fake) -> String {
        cctui_tls::install_crypto_provider();
        let app = Router::new().route("/{*path}", any(handle)).with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn client(endpoint: &str, secret: &str) -> S3Client {
        S3Client::new(endpoint, BUCKET, "us-east-1", AwsCredentials::new(KEY_ID, secret)).unwrap()
    }

    #[tokio::test]
    async fn put_head_get_delete_round_trip_against_a_fake_s3() {
        let fake = Fake::default();
        let endpoint = serve(fake.clone()).await;
        let s3 = client(&endpoint, SECRET);
        let bytes = b"blob bytes".to_vec();
        let key = sha256_hex(&bytes);

        assert_eq!(s3.head_object(&key).await.unwrap(), None);
        assert_eq!(s3.get_object(&key).await.unwrap(), None);
        s3.put_object(&key, &bytes, &key).await.unwrap();
        assert_eq!(s3.head_object(&key).await.unwrap(), Some(bytes.len() as u64));
        assert_eq!(s3.get_object(&key).await.unwrap(), Some(bytes));
        s3.delete_object(&key).await.unwrap();
        s3.delete_object(&key).await.unwrap();
        assert_eq!(s3.get_object(&key).await.unwrap(), None);

        let seen = fake.seen.lock().unwrap().clone();
        let path = format!("/{BUCKET}/{key}");
        let expect = |method: &str, sha: &str| Seen {
            method: method.to_owned(),
            path: path.clone(),
            content_sha256: sha.to_owned(),
        };
        assert_eq!(
            seen,
            vec![
                expect("HEAD", UNSIGNED_PAYLOAD),
                expect("GET", UNSIGNED_PAYLOAD),
                expect("PUT", &key),
                expect("HEAD", UNSIGNED_PAYLOAD),
                expect("GET", UNSIGNED_PAYLOAD),
                expect("DELETE", UNSIGNED_PAYLOAD),
                expect("DELETE", UNSIGNED_PAYLOAD),
                expect("GET", UNSIGNED_PAYLOAD),
            ]
        );
        assert_eq!(fake.objects.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn listing_pages_through_keys_under_a_prefix_in_order() {
        let fake = Fake::default();
        let s3 = client(&serve(fake.clone()).await, SECRET);
        for key in ["blobs/c", "blobs/a&b", "blobs/b", "other/a", "blobs/d e"] {
            s3.put_object(key, b"x", &sha256_hex(b"x")).await.unwrap();
        }

        let keys = |page: &[ListedObject]| page.iter().map(|o| o.key.clone()).collect::<Vec<_>>();
        let first = s3.list_objects("blobs/", None, 2).await.unwrap();
        assert_eq!(keys(&first), ["blobs/a&b", "blobs/b"]);
        let rest = s3.list_objects("blobs/", Some("blobs/b"), 1000).await.unwrap();
        assert_eq!(keys(&rest), ["blobs/c", "blobs/d e"]);
        assert!(s3.list_objects("blobs/", Some("blobs/d e"), 10).await.unwrap().is_empty());
        let at: SystemTime = chrono::DateTime::parse_from_rfc3339(LISTED_AT).unwrap().into();
        assert!(first.iter().all(|o| o.last_modified == at));

        let wrong = client(&serve(fake.clone()).await, "wrong-secret-value");
        let err = format!("{:#}", wrong.list_objects("blobs/", None, 10).await.unwrap_err());
        assert!(err.contains("SignatureDoesNotMatch") && !err.contains("wrong-secret"), "{err}");
    }

    #[tokio::test]
    async fn a_listing_query_is_part_of_the_signature() {
        let endpoint = serve(Fake::default()).await;
        let (_, host) = parse_endpoint(&endpoint).unwrap();
        let path = sigv4::s3_canonical_uri(&format!("/{BUCKET}"));
        let signed = "list-type=2&max-keys=10&prefix=blobs%2F";
        let content = [("x-amz-content-sha256", UNSIGNED_PAYLOAD)];
        let req = Request {
            method: "GET",
            host: &host,
            path: &path,
            query: signed,
            headers: &content,
            body: b"",
        };
        let creds = AwsCredentials::new(KEY_ID, SECRET);
        let scope = Scope { region: "us-east-1", service: "s3" };
        let headers =
            sigv4::sign_with_payload_hash(&creds, scope, &req, UNSIGNED_PAYLOAD, SystemTime::now());
        let send = |query: &str| {
            let mut builder = reqwest::Client::new()
                .get(format!("{endpoint}{path}?{query}"))
                .header("x-amz-content-sha256", UNSIGNED_PAYLOAD);
            for (k, v) in &headers {
                builder = builder.header(*k, v.as_str());
            }
            builder.send()
        };
        assert_eq!(send(signed).await.unwrap().status(), StatusCode::OK);
        let forged = send("list-type=2&max-keys=10&prefix=other%2F").await.unwrap();
        assert_eq!(forged.status(), StatusCode::FORBIDDEN, "a changed query breaks the signature");
    }

    #[test]
    fn a_listing_is_parsed_with_its_entities() {
        let xml = "<ListBucketResult><Contents><Key>p/a&amp;b&#x26;c&#38;d&lt;</Key>\
                   <LastModified>2026-01-02T03:04:05.000Z</LastModified></Contents>\
                   </ListBucketResult>";
        let listed = parse_listing(xml).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].key, "p/a&b&c&d<");
        assert!(parse_listing("<Error><Code>AccessDenied</Code></Error>").is_none());
        assert!(parse_listing("<ListBucketResult><Contents><Key>x</Key></Contents>").is_none());
        assert_eq!(parse_listing("<ListBucketResult></ListBucketResult>"), Some(vec![]));
    }

    #[tokio::test]
    async fn keys_with_reserved_bytes_are_signed_as_sent() {
        let fake = Fake::default();
        let s3 = client(&serve(fake.clone()).await, SECRET);
        let key = "prefix/a b+c%2Fd";
        s3.put_object(key, b"x", &sha256_hex(b"x")).await.unwrap();
        assert_eq!(s3.get_object(key).await.unwrap(), Some(b"x".to_vec()));
        assert!(fake.objects.lock().unwrap().contains_key("prefix/a%20b%2Bc%252Fd"));
        for bad in ["", "a/./b", "../escape", "a/.."] {
            assert!(s3.get_object(bad).await.is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn failures_never_leak_the_secret() {
        let fake = Fake::default();
        let endpoint = serve(fake.clone()).await;
        let wrong = client(&endpoint, "wrong-secret-value");
        let err = wrong.put_object("k", b"x", &sha256_hex(b"x")).await.unwrap_err();
        let shown = format!("{err:#} {err:?} {wrong:?}");
        assert!(shown.contains("403") && shown.contains("SignatureDoesNotMatch"), "{shown}");
        assert!(!shown.contains("wrong-secret-value"), "{shown}");
        assert!(!shown.contains("Signature="), "{shown}");

        let s3 = client(&endpoint, SECRET);
        let err = s3.put_object("k", b"x", &sha256_hex(b"y")).await.unwrap_err();
        assert!(format!("{err:#}").contains("BadDigest"), "{err:#}");
        assert!(fake.objects.lock().unwrap().is_empty());

        let down = S3Client::with_timeout(
            "http://127.0.0.1:1",
            BUCKET,
            "us-east-1",
            AwsCredentials::new(KEY_ID, SECRET),
            Duration::from_secs(2),
        )
        .unwrap();
        let err = format!("{:#}", down.head_object("k").await.unwrap_err());
        assert!(err.starts_with("s3 HEAD k"), "{err}");
        assert!(!err.contains(SECRET), "{err}");
    }

    #[test]
    fn endpoint_must_be_a_bare_origin() {
        let gw = "versitygw.storage.svc:7070";
        assert_eq!(
            parse_endpoint(&format!("http://{gw}")).unwrap(),
            (format!("http://{gw}"), gw.to_owned())
        );
        assert_eq!(
            parse_endpoint("https://s3.example.com:443/").unwrap(),
            ("https://s3.example.com".to_owned(), "s3.example.com".to_owned())
        );
        for bad in
            ["versitygw:7070", "ftp://h/", "http://user:pass@h/", "http://h/base", "http://h/?x=1"]
        {
            assert!(parse_endpoint(bad).is_err(), "{bad}");
        }
        let creds = AwsCredentials::new(KEY_ID, SECRET);
        assert!(S3Client::new("http://h", "a/b", "us-east-1", creds.clone()).is_err());
        assert!(S3Client::new("http://h", "", "us-east-1", creds).is_err());
    }
}
