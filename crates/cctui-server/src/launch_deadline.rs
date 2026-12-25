//! Deadline for machine launches the daemon took and never answered.
use cctui_server_dispatch::machine_launches::{NEVER_ANSWERED, expire_delivered};
use cctui_server_sessions::inbox::preset::REGISTER_WAIT_SECS;
use cctui_server_sessions::routes::daemon::events::lost_launch;

use crate::state::AppState;

/// The spawn timeout every other waiter on a launch already uses: the inbox
/// stops counting an unregistered launch as live and a follow-up op fails
/// after it, so a launch still `delivered` past it is lost for everyone.
const DEADLINE_SECS: i64 = REGISTER_WAIT_SECS;

pub async fn sweep(state: &AppState) {
    let lost = match expire_delivered(&state.pool, DEADLINE_SECS, NEVER_ANSWERED).await {
        Ok(lost) => lost,
        Err(e) => {
            tracing::warn!(error = %e, "machine launch deadline sweep failed");
            return;
        }
    };
    for launch in &lost {
        lost_launch::surface(state, launch, NEVER_ANSWERED).await;
    }
}

#[cfg(test)]
#[path = "launch_deadline_tests.rs"]
mod tests;
