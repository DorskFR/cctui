//! Session lifecycle, daemon transport, spawn, follow-ups, presets, inbox and
//! the session-scoped routes. Depends only on the kernel: calls into other
//! domains go through the [`ports`] traits the host implements.

#![recursion_limit = "256"]

pub mod auto_archive;
pub mod auto_blocks;
pub mod auto_followup;
pub mod auto_resume;
pub mod bandwidth_watch;
pub mod brief;
pub mod cache_bust;
pub mod child_answers;
pub mod client_purge;
pub mod client_scope;
mod client_text;
pub mod cold_gate;
pub mod cold_hold;
pub mod context;
pub mod context_full;
pub mod daemon_checkpoints;
pub mod deny_rules;
pub mod detach;
pub mod followup;
pub mod followup_op;
pub mod guard_step;
pub mod handover;
pub mod hooks;
pub mod inbox;
pub mod keepalive;
pub mod lending;
pub mod lifecycle;
pub mod live_sessions;
pub mod macro_seal;
pub mod open_prompts;
pub mod outbox;
pub mod outcome;
pub mod owed_stops;
mod own_secrets;
pub mod ports;
pub mod preset_runs;
pub mod presets;
pub mod results;
pub mod revival;
pub mod room_intents;
pub mod routes;
pub mod schedule_tool;
pub mod scheduled_messages;
pub mod scheduled_spawns;
pub mod sealed_env;
pub mod session_emoji;
pub mod session_overrides;
pub mod session_viewers;
pub mod session_voice;
pub mod spawn_labels;
pub mod store;
pub mod targets;
pub mod transcript_md;
pub mod turn_dedupe;
pub mod unanswered;
pub mod undo_window;
pub mod upload_wire;
pub mod uploads;
pub mod waiting;
pub mod ws;

use cctui_proto::api::soft_limit;
use cctui_server_kernel::{
    auth, authz, bus, commands, cost, crypto, ended_signals, error, execution_settings, http_cache,
    live_sessions_predicate, normalize, registry, state_events as events,
};
