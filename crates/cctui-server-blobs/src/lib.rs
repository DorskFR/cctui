/// [`blob_store`]'s reference check, over a `daemon_blobs b` row.
macro_rules! unreferenced_blob {
    () => {
        "NOT EXISTS (SELECT 1 FROM plugins p WHERE p.archive_hash = b.hash) \
         AND NOT EXISTS (SELECT 1 FROM session_attachments a WHERE a.hash = b.hash) \
         AND NOT EXISTS (SELECT 1 FROM session_blob_links l WHERE l.hash = b.hash)"
    };
}
pub(crate) use unreferenced_blob;

pub mod blob_move;
pub mod blob_orphans;
pub mod blob_owner;
pub mod blob_store;
pub mod files;
pub mod image_blobs;
pub mod routes;
#[cfg(test)]
mod test_db;
#[cfg(test)]
mod test_s3;
