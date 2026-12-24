//! Why a session looks silent, as codes rather than sentences.
//!
//! Both clients need the same answer, so the rules live here and the
//! rendering (wording, pluralisation, age formatting) stays client-side.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

use crate::diagnose::{CodexDiagnose, OpenCodeDiagnose};

/// How long an outstanding request may go without a frame before it stalls.
pub const STALLED_RPC_MS: i64 = 60_000;

/// One independent reason a session can look silent.
///
/// Each variant carries the numbers its message needs; the client owns the
/// wording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SilenceReason {
    /// Requests outstanding with no frame for longer than [`STALLED_RPC_MS`].
    CodexStalledRpc {
        count: u32,
        age_ms: i64,
    },
    /// A shared-connection drop failed every in-flight request on that socket.
    CodexSharedDropped {
        count: u32,
        age_ms: i64,
    },
    /// Frames on the stdio child but none on the shared socket.
    CodexSharedNoFrames,
    CodexNoTurn,
    CodexAuth {
        state: String,
    },
    CodexRegistryMismatch {
        detail: String,
    },
    CodexNotLive,
    OpencodeSseDown,
    OpencodeSseStalled {
        age_ms: i64,
    },
    /// HTTP frames with no SSE frame — every turn observation rides the stream.
    OpencodeSseNoFrames,
    OpencodeHttpErrors {
        count: u32,
        age_ms: i64,
        message: String,
    },
    OpencodeAwaitingPermission {
        count: u32,
    },
    OpencodeIdle,
    OpencodeNotLive,
}

#[allow(clippy::cast_possible_truncation)]
const fn len_u32(n: usize) -> u32 {
    n as u32
}

/// Derived from the codex facts alone, with no extra sensing.
#[must_use]
pub fn codex_silence_reasons(cx: &CodexDiagnose, generated_at_ms: i64) -> Vec<SilenceReason> {
    let mut out = Vec::new();
    let frames = &cx.rpc_tail;
    let idle_ms = frames.last().map(|f| generated_at_ms - f.ts_ms);
    if let Some(age_ms) = idle_ms
        && cx.pending_rpc_count > 0
        && age_ms > STALLED_RPC_MS
    {
        out.push(SilenceReason::CodexStalledRpc { count: cx.pending_rpc_count, age_ms });
    }
    let dropped: Vec<_> = cx
        .protocol_errors
        .iter()
        .filter(|e| e.transport == "shared" && e.message.contains("connection dropped"))
        .collect();
    if let Some(last) = dropped.last() {
        out.push(SilenceReason::CodexSharedDropped {
            count: len_u32(dropped.len()),
            age_ms: generated_at_ms - last.ts_ms,
        });
    }
    if !frames.is_empty() && !frames.iter().any(|f| f.transport == "shared") {
        out.push(SilenceReason::CodexSharedNoFrames);
    }
    if cx.active_turn_id.is_none() {
        out.push(SilenceReason::CodexNoTurn);
    }
    if let Some(state) = &cx.auth_state
        && !state.starts_with("gateway env present")
    {
        out.push(SilenceReason::CodexAuth { state: state.clone() });
    }
    if let Some(detail) = &cx.registry_live_mismatch {
        out.push(SilenceReason::CodexRegistryMismatch { detail: detail.clone() });
    }
    if !cx.live {
        out.push(SilenceReason::CodexNotLive);
    }
    out
}

/// The same question for opencode.
///
/// Its transports are HTTP and SSE, and the asymmetry matters: a
/// request/response call failing is loud (the caller sees the status), while
/// the event stream going down is completely silent.
#[must_use]
pub fn opencode_silence_reasons(oc: &OpenCodeDiagnose, generated_at_ms: i64) -> Vec<SilenceReason> {
    let mut out = Vec::new();
    let frames = &oc.rpc_tail;
    let working = oc.turn_status == "working";
    if !oc.sse_connected {
        out.push(SilenceReason::OpencodeSseDown);
    }
    if let Some(last_event) = oc.last_sse_event_ms
        && working
        && oc.sse_connected
    {
        let age_ms = generated_at_ms - last_event;
        if age_ms > STALLED_RPC_MS {
            out.push(SilenceReason::OpencodeSseStalled { age_ms });
        }
    }
    if !frames.is_empty() && !frames.iter().any(|f| f.transport == "sse") {
        out.push(SilenceReason::OpencodeSseNoFrames);
    }
    let rejected: Vec<_> = oc.protocol_errors.iter().filter(|e| e.transport == "http").collect();
    if let Some(last) = rejected.last() {
        out.push(SilenceReason::OpencodeHttpErrors {
            count: len_u32(rejected.len()),
            age_ms: generated_at_ms - last.ts_ms,
            message: last.message.clone(),
        });
    }
    if !oc.pending_permissions.is_empty() {
        out.push(SilenceReason::OpencodeAwaitingPermission {
            count: len_u32(oc.pending_permissions.len()),
        });
    }
    if !working {
        out.push(SilenceReason::OpencodeIdle);
    }
    if !oc.live {
        out.push(SilenceReason::OpencodeNotLive);
    }
    out
}

#[cfg(test)]
mod every_case;
