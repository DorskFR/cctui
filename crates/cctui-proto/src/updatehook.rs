//! The deterministic update hook: the shapes a daemon and the server exchange
//! while a deployment updates *itself*, without an agent in the loop.
//!
//! The contract is deliberately thin. The server knows nothing about how this
//! deployment is updated; the machine does, as one shell command it was
//! configured with (`CCTUI_UPDATE_COMMAND`). The server asks for a run, the
//! daemon reports the phases it goes through, and the answer is durable
//! because the server it reports to is usually a *different process* than the
//! one that asked (the update restarts it).
//!
//! See `docs/update-hook.md` for the deployment-side contract.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

/// Tail of the hook's merged stdout/stderr kept for the UI. Enough to see why
/// a `kubectl`/`compose` invocation failed, small enough to store per run.
pub const OUTPUT_TAIL_BYTES: usize = 8 * 1024;

/// Where a hook run got to.
///
/// The happy path is `Running` → `Verifying` → `Succeeded`. Any failure goes
/// to `RollingBack` → `RolledBack` when a rollback command is configured, and
/// straight to `Failed` when none is (or when the rollback itself failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UpdateHookPhase {
    /// The daemon accepted the run and the update command is executing.
    Running,
    /// The update command exited 0; the daemon is polling the health endpoint
    /// until it reports the target version.
    Verifying,
    /// The health check saw the target version. Terminal, and the only phase
    /// that means the deployment actually updated.
    Succeeded,
    /// The run failed and the rollback command is executing.
    RollingBack,
    /// The rollback command finished. Terminal.
    RolledBack,
    /// The run failed with no rollback to fall back on. Terminal.
    Failed,
}

impl UpdateHookPhase {
    /// Whether no further report is expected for this run.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::RolledBack | Self::Failed)
    }

    /// Whether the deployment ended up on the version it was asked to deploy.
    #[must_use]
    pub const fn is_success(self) -> bool {
        matches!(self, Self::Succeeded)
    }

    /// Wire form, also what the server stores in `self_update_runs.phase`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Verifying => "verifying",
            Self::Succeeded => "succeeded",
            Self::RollingBack => "rolling_back",
            Self::RolledBack => "rolled_back",
            Self::Failed => "failed",
        }
    }

    /// Parse the stored form back; unknown strings read as [`Self::Failed`]
    /// rather than poisoning a listing (a run we cannot interpret is not a
    /// run that succeeded).
    #[must_use]
    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "verifying" => Self::Verifying,
            "succeeded" => Self::Succeeded,
            "rolling_back" => Self::RollingBack,
            "rolled_back" => Self::RolledBack,
            _ => Self::Failed,
        }
    }
}

/// One progress report from the daemon about a hook run, the body of
/// `POST /api/v1/daemon/update-hook/{run_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UpdateHookReport {
    pub phase: UpdateHookPhase,
    /// Exit status of the command this phase ran, once it has exited.
    pub exit_code: Option<i32>,
    /// One line for the UI: what just happened, in plain words.
    pub detail: String,
    /// Tail of the merged stdout/stderr, capped at [`OUTPUT_TAIL_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
}

/// Keep only the last [`OUTPUT_TAIL_BYTES`] of `out`, cut on a char boundary
/// and prefixed with an ellipsis when truncated.
#[must_use]
pub fn tail(out: &str) -> String {
    if out.len() <= OUTPUT_TAIL_BYTES {
        return out.to_owned();
    }
    let mut cut = out.len() - OUTPUT_TAIL_BYTES;
    while cut < out.len() && !out.is_char_boundary(cut) {
        cut += 1;
    }
    format!("…\n{}", &out[cut..])
}

#[cfg(test)]
mod every_case;
