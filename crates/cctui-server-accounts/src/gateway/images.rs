//! The Codex backend accepts JSON edits only. OpenAI-compatible endpoints
//! receive the client's multipart representation, including its boundary.
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cctui_crypto::redact::{CompiledPatterns, redact_json};
use serde_json::{Map, Value};

use super::config::percent_decode;
use super::{Family, outbound_scrub};

/// Room for a 50 MiB image in base64, the prompt and a small mask.
/// This is an aggregate request cap, including for chunked uploads.
pub(super) const EDIT_LIMIT: usize = 72 * 1024 * 1024;

pub(super) fn is_edit(family: Family, method: &Method, tail: &str) -> bool {
    family == Family::Openai
        && method == Method::POST
        && matches!(percent_decode(tail).as_str(), "/images/edits" | "/images/edits/")
}

fn image(bytes: &[u8]) -> Result<Value, StatusCode> {
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    };
    let mut url = format!("data:{mime};base64,");
    STANDARD.encode_string(bytes, &mut url);
    Ok(Value::Object(Map::from_iter([("image_url".into(), Value::String(url))])))
}

fn parameter(name: &str, data: &[u8]) -> Result<Value, StatusCode> {
    let text = std::str::from_utf8(data).map_err(|_| StatusCode::BAD_REQUEST)?;
    match name {
        "n" | "partial_images" | "output_compression" => {
            text.parse::<u32>().map(Value::from).map_err(|_| StatusCode::BAD_REQUEST)
        }
        "stream" => text.parse::<bool>().map(Value::from).map_err(|_| StatusCode::BAD_REQUEST),
        _ => Ok(Value::String(text.to_owned())),
    }
}

/// Keep binary data out of request traces. Return the model separately for
/// the same soft-limit and failover decisions as JSON inference calls.
pub(super) async fn prepare_edit(
    body: Body,
    headers: &mut HeaderMap,
    codex: bool,
    patterns: Option<&CompiledPatterns>,
) -> Result<(reqwest::Body, Option<String>), StatusCode> {
    let bytes =
        axum::body::to_bytes(body, EDIT_LIMIT).await.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let encoding =
        outbound_scrub::request_encoding(headers).map_err(outbound_scrub::Unreadable::status)?;
    let bytes = outbound_scrub::decode_body(bytes, encoding, EDIT_LIMIT)
        .map_err(outbound_scrub::Unreadable::status)?;
    headers.remove(header::CONTENT_ENCODING);
    let content_type =
        headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !content_type
        .split(';')
        .next()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("multipart/form-data"))
    {
        let bytes = outbound_scrub::scrub_request_body(bytes, patterns)
            .map_err(outbound_scrub::Unreadable::status)?;
        let model = super::proxy::request_shape(&bytes).and_then(|s| s.model);
        return Ok((bytes.into(), model));
    }
    let boundary = multer::parse_boundary(content_type).map_err(|_| StatusCode::BAD_REQUEST)?;
    let stream =
        futures_util::stream::once(std::future::ready(Ok::<_, std::io::Error>(bytes.clone())));
    let mut form = multer::Multipart::new(stream, boundary);
    let mut params = Map::new();
    let mut images = Vec::new();
    while let Some(field) = form.next_field().await.map_err(|_| StatusCode::BAD_REQUEST)? {
        if field.index() >= 64 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let name = field.name().ok_or(StatusCode::BAD_REQUEST)?.to_owned();
        let data = field.bytes().await.map_err(|_| StatusCode::BAD_REQUEST)?;
        match name.as_str() {
            "image" | "image[]" => {
                if codex {
                    images.push(image(&data)?);
                }
            }
            "mask" if codex => {
                params.insert(name, image(&data)?);
            }
            "mask" => (),
            _ if !codex && name != "model" && name != "prompt" => (),
            _ => {
                let mut value = parameter(&name, &data)?;
                if name == "prompt"
                    && let Some(patterns) = patterns
                    && redact_json(&mut value, patterns) > 0
                    && !codex
                {
                    // Never forward the original secret in a verbatim multipart body.
                    return Err(StatusCode::UNPROCESSABLE_ENTITY);
                }
                params.insert(name, value);
            }
        }
    }
    let model = params.get("model").and_then(Value::as_str).map(str::to_owned);
    if !codex {
        return Ok((bytes.into(), model));
    }
    if images.is_empty() || !params.contains_key("prompt") {
        return Err(StatusCode::BAD_REQUEST);
    }
    params.insert("images".into(), Value::Array(images));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    drop(form);
    drop(bytes);
    let json = serde_json::to_vec(&params).map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok((json.into(), model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;

    fn multipart() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=example"),
        );
        headers
    }

    #[tokio::test]
    async fn codex_receives_ordered_images_mask_and_typed_options() {
        let mut body = Vec::new();
        for (name, value) in [
            ("model", &b"fixture"[..]),
            ("prompt", b"Make it blue"),
            ("image[]", b"\x89PNG\r\n\x1a\n\0"),
            ("image[]", b"\xff\xd8\xff"),
            ("mask", b"RIFF1234WEBP"),
            ("stream", b"true"),
            ("partial_images", b"2"),
        ] {
            body.extend(
                format!("--example\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                    .as_bytes(),
            );
            body.extend(value);
            body.extend(b"\r\n");
        }
        body.extend(b"--example--\r\n");
        let mut headers = multipart();
        let (body, model) = prepare_edit(body.into(), &mut headers, true, None).await.unwrap();
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(model.as_deref(), Some("fixture"));
        let json: Value = serde_json::from_slice(body.as_bytes().unwrap()).unwrap();
        assert_eq!(json["images"][0]["image_url"], "data:image/png;base64,iVBORw0KGgoA");
        assert_eq!(json["images"][1]["image_url"], "data:image/jpeg;base64,/9j/");
        assert_eq!(json["mask"]["image_url"], "data:image/webp;base64,UklGRjEyMzRXRUJQ");
        assert_eq!(json["prompt"], "Make it blue");
        assert_eq!(json["stream"], true);
        assert_eq!(json["partial_images"], 2);
    }

    #[tokio::test]
    async fn edit_scrubbing_preserves_image_data_and_masks_prompts() {
        let patterns =
            cctui_crypto::redact::compile(true, &[("test".into(), "hide-me".into())], b"fixture");
        let body = Body::from(r#"{"prompt":"hide-me","images":[{"image_url":"hide-me"}]}"#);
        let (json, _) =
            prepare_edit(body, &mut HeaderMap::new(), true, Some(&patterns)).await.unwrap();
        let data: Value = serde_json::from_slice(json.as_bytes().unwrap()).unwrap();
        assert_ne!(data["prompt"], "hide-me");
        assert_eq!(data["images"][0]["image_url"], "hide-me");
        let form = b"--example\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nhide-me\r\n--example\r\nContent-Disposition: form-data; name=\"image\"\r\n\r\n\xff\xd8\xff\r\n--example--\r\n";
        let body = || Body::from(Bytes::from_static(form));
        let (json, _) =
            prepare_edit(body(), &mut multipart(), true, Some(&patterns)).await.unwrap();
        let data: Value = serde_json::from_slice(json.as_bytes().unwrap()).unwrap();
        assert_ne!(data["prompt"], "hide-me");
        assert_eq!(data["images"][0]["image_url"], "data:image/jpeg;base64,/9j/");
        let raw = prepare_edit(body(), &mut multipart(), false, Some(&patterns)).await;
        assert_eq!(raw.unwrap_err(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn invalid_and_oversized_edits_fail_before_forwarding() {
        let bad = prepare_edit(Body::from("broken"), &mut multipart(), true, None).await;
        assert_eq!(bad.unwrap_err(), StatusCode::BAD_REQUEST);
        let chunk = Bytes::from(vec![0; 1024 * 1024]);
        let chunks =
            (0..=EDIT_LIMIT / chunk.len()).map(move |_| Ok::<_, std::io::Error>(chunk.clone()));
        let body = Body::from_stream(futures_util::stream::iter(chunks));
        let result = prepare_edit(body, &mut multipart(), true, None).await;
        assert_eq!(result.unwrap_err(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}
