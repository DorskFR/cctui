//! Upload caps shared by the spawn-bootstrap and attachment routes.

/// Built-in upload caps, used when the instance has none stored.
///
/// They hold however a file comes in: inside the multipart body of the route that uses it, which
/// stays below that route's `DefaultBodyLimit`, or ahead of it in parts through `/uploads`, which are
/// not limited by it.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_FILES: u32 = 10;

/// Files up to this size may ride in a multipart body, as long as all of them together stay under
/// [`INLINE_TOTAL_BYTES`]. Larger ones are uploaded in parts first.
pub const INLINE_FILE_BYTES: u64 = 1024 * 1024;
pub const INLINE_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

/// Name of the multipart part that stands for a file uploaded ahead, an [`UploadedFile`] as JSON.
pub const UPLOADED_PART: &str = "uploaded";

/// Header of an uploaded part: its sha256 in hex, for the server to compare. Optional.
pub const PART_HASH_HEADER: &str = "x-cctui-part-sha256";

/// Body of `POST /uploads`: a file about to be sent in parts.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct UploadRequest {
    pub name: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// An upload under way. Part `n`, counted from 1, is the raw body of `PUT /uploads/{id}/parts/{n}`:
/// `part_bytes` from offset `(n - 1) * part_bytes`, the last one shorter.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct UploadState {
    pub id: uuid::Uuid,
    pub name: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub part_bytes: u64,
    /// Parts the server has.
    pub received: Vec<u32>,
    /// Set once it is finished.
    pub hash: Option<String>,
}

/// What `POST /uploads/{id}/finish` answers, and what names that file in a later request of the
/// same user.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct UploadedFile {
    pub name: String,
    /// sha256 of the content, in hex.
    pub hash: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
// The names are the JSON wire format and the exported TS binding.
#[allow(clippy::struct_field_names)]
pub struct UploadCaps {
    pub max_files: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_file_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_total_bytes: u64,
}

impl Default for UploadCaps {
    fn default() -> Self {
        Self {
            max_files: MAX_FILES,
            max_file_bytes: MAX_FILE_BYTES,
            max_total_bytes: MAX_TOTAL_BYTES,
        }
    }
}
