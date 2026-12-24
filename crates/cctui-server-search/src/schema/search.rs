use cctui_server_kernel::migration;
use cctui_server_kernel::schema::{Compat, Migration};

pub const SEARCH_PACKAGE: &str = "workspace_search";

/// Verdicts for the migrations below that drop, rename or tighten; any other is
/// [`Compat::Additive`]. Declare each new one that does: see [`Compat`].
pub const SEARCH_COMPAT: &[(i64, Compat)] = &[(2, Compat::Additive)];

pub const SEARCH: &[Migration] = &[
    migration!(version: 1, include_str!("../../schema/search/0001_transcript_search.sql")),
    migration!(version: 2, include_str!("../../schema/search/0002_retire_search_text_index.sql")),
    migration!(version: 3, include_str!("../../schema/search/0003_phrase_junction_index.sql")),
];
