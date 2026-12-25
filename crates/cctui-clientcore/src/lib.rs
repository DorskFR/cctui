//! Client-side interaction logic shared by the webui and the TUI.
//!
//! Pure functions only: no IO, no async, no clock, no randomness. Anything
//! ambient is a parameter, so the same case table in `fixtures/parity/` can be
//! replayed against this crate and against the `TypeScript` originals.

pub mod account_switch;
pub mod age;
pub mod format;
pub mod git;
pub mod history_nav;
pub mod images;
pub mod labels;
pub mod mention;
pub mod search;
pub mod spawn;
pub mod spawn_accounts;
pub mod spend;
pub mod uploads;
pub mod usage;
