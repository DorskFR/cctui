//! cctui-daemon: per-machine agent supervisor.
//!
//! Authenticates to a cctui-server with a long-lived machine key, opens a
//! bidirectional WS, instantiates compiled-in adapter modules, and bridges
//! adapter events ↔ server frames.
//!
//! See `crates/cctui-daemon/src/main.rs` for the CLI entry point.

/// `reqwest` has no built-in provider: a `Client` built before this panics.
pub fn install_crypto_provider() {
    cctui_tls::install_crypto_provider();
}

pub mod adapter_probe;
pub mod adapter_runtime;
pub mod adapters;
pub mod agenttool;
pub mod askhook;
pub mod blobs;
pub mod bus;
pub mod callrepeat;
pub mod childenv;
pub mod childwatch;
pub mod client;
pub mod config;
pub mod configsweep;
pub mod counters;
pub mod dangerous_rm;
pub mod dispatch;
pub mod dispatch_codex;
pub mod doctor;
pub mod early_prompts;
pub mod enroll;
pub mod fatal;
pub mod first_prompt;
pub mod followledger;
pub mod framegate;
pub mod git;
pub mod guardwatch;
pub mod harden;
pub mod harness_update;
pub mod hook_policy;
pub mod imagepost;
mod jsonfile;
pub mod launcher;
pub mod launchgate;
pub mod lent_tool;
pub mod listdirs;
pub mod loopwatch;
pub mod machine_health;
pub mod maintenance;
pub mod mcp;
pub mod mcpready;
pub mod offsets;
pub mod ownchild;
pub mod plugins;
pub mod preamble;
pub mod preflight;
pub mod preview;
pub mod promptids;
pub mod readfile;
pub mod replyledger;
pub mod resources;
pub mod runlock;
pub mod runtime;
#[cfg(test)]
mod scratch;
pub mod selfupdate;
pub mod sendguard;
pub mod servercaps;
pub mod serverfeatures;
pub mod service;
pub mod signin_link;
pub mod supervisor;
pub mod telemetry;
pub mod text_deltas;
pub mod toolblock_followup;
pub mod transcript_scrub;
pub mod updatehook;
pub mod user_redact;
pub mod whipstop;
