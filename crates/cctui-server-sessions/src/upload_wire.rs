//! How a file reaches the machine.
//!
//! A frame of the daemon's connection holds 16 MiB at most, and a larger one
//! ends the connection for every session of that machine. So a daemon that can
//! fetch gets the name of a large file only, and one that cannot gets what fits
//! a frame or a refusal, never more.

use axum::http::StatusCode;
use base64::Engine;
use cctui_proto::adapter::{BlobRef, BootstrapFile};
use cctui_proto::api::uploads::{INLINE_FILE_BYTES, INLINE_TOTAL_BYTES};
use uuid::Uuid;

use crate::error::AppError;
use crate::ports::SessionsBlobs;
use crate::routes::attachments::SessionAttachment;

/// Files of one frame, before base64 adds its third: 14.7 MiB of the 16, which
/// leaves room for a long prompt beside them.
pub const FRAME_FILES: u64 = 11 * 1024 * 1024;

fn size(row: &SessionAttachment) -> u64 {
    u64::try_from(row.size).unwrap_or(0)
}

/// What a caller that cannot wait says when [`for_machine`] does not know yet.
pub const NOT_KNOWN_YET: &str = "this machine has just connected; try again in a moment";

/// `files` as `machine` can take them.
///
/// `recorded` are their rows, in the same order. `None` when they are too many for a frame and its daemon has not said
/// yet whether it can fetch them, which it does as soon as it is connected.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
pub async fn for_machine<B: SessionsBlobs>(
    pool: &sqlx::PgPool,
    machine: Uuid,
    files: Vec<BootstrapFile>,
    recorded: &[SessionAttachment],
) -> Result<Option<Vec<BootstrapFile>>, AppError> {
    let fetches: Option<bool> = sqlx::query_scalar("SELECT blob_fetch FROM machines WHERE id = $1")
        .bind(machine)
        .fetch_optional(pool)
        .await?
        .flatten();
    match fetches {
        Some(true) => Ok(Some(named(files, recorded))),
        None if recorded.iter().map(size).sum::<u64>() > FRAME_FILES => Ok(None),
        _ => whole::<B>(pool, files, recorded).await.map(Some),
    }
}

/// Small files as they are, the others by name.
fn named(files: Vec<BootstrapFile>, recorded: &[SessionAttachment]) -> Vec<BootstrapFile> {
    let mut inline = 0;
    files
        .into_iter()
        .zip(recorded)
        .map(|(file, row)| {
            let size = size(row);
            if file.blob.is_none()
                && size <= INLINE_FILE_BYTES
                && inline + size <= INLINE_TOTAL_BYTES
            {
                inline += size;
                return file;
            }
            let blob = BlobRef { session: row.session_id.clone(), hash: row.hash.clone(), size };
            BootstrapFile { name: file.name, content_b64: String::new(), blob: Some(blob) }
        })
        .collect()
}

#[tracing::instrument(target = "otel", skip_all)]
async fn whole<B: SessionsBlobs>(
    pool: &sqlx::PgPool,
    files: Vec<BootstrapFile>,
    recorded: &[SessionAttachment],
) -> Result<Vec<BootstrapFile>, AppError> {
    let total: u64 = recorded.iter().map(size).sum();
    if total > FRAME_FILES {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            format!(
                "The cctui on this machine is too old for so much at once: it takes {} MB of \
                 files together, these are {} MB. Update it, or send fewer files.",
                FRAME_FILES / 1024 / 1024,
                total.div_ceil(1024 * 1024),
            ),
        ));
    }
    let mut out = Vec::with_capacity(files.len());
    for (mut file, row) in files.into_iter().zip(recorded) {
        if file.blob.take().is_some() {
            let (_, bytes) = B::fetch_session_blob(pool, &row.session_id, &row.hash)
                .await?
                .ok_or_else(|| crate::uploads::gone(&file.name))?;
            file.content_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        }
        out.push(file);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, size: u64) -> SessionAttachment {
        serde_json::from_value(serde_json::json!({
            "id": Uuid::nil(), "session_id": "s1", "message_id": null, "name": name,
            "hash": format!("hash of {name}"), "size": size, "content_type": null,
            "created_at": 0, "machine_id": null,
        }))
        .unwrap()
    }

    fn file(name: &str) -> BootstrapFile {
        BootstrapFile { name: name.to_owned(), content_b64: "eA==".to_owned(), blob: None }
    }

    #[test]
    fn only_small_files_travel_in_the_frame() {
        let mb = 1024 * 1024;
        let sent =
            named(vec![file("small"), file("large")], &[row("small", mb), row("large", mb + 1)]);
        assert!(sent[0].blob.is_none() && !sent[0].content_b64.is_empty());
        assert!(sent[1].content_b64.is_empty());
        let want = BlobRef { session: "s1".into(), hash: "hash of large".into(), size: mb + 1 };
        assert_eq!(sent[1].blob, Some(want));
    }

    #[test]
    fn many_small_files_fill_a_frame_no_further_than_its_budget() {
        let names: Vec<String> = (0..50).map(|n| n.to_string()).collect();
        let rows: Vec<_> = names.iter().map(|n| row(n, INLINE_FILE_BYTES)).collect();
        let sent = named(names.iter().map(|n| file(n)).collect(), &rows);
        let inline = sent.iter().filter(|f| f.blob.is_none()).count() as u64;
        assert_eq!(sent.len(), 50);
        assert_eq!(inline * INLINE_FILE_BYTES, INLINE_TOTAL_BYTES);
    }
}
