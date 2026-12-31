//! Delivery and early acknowledgment for a prepared, authorized machine spawn.

use crate::context::DispatchCore;
use cctui_proto::adapter::AdapterCommand;
use cctui_proto::models::MachineLiveness;
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::accounts_types::PolicyError;
use cctui_server_kernel::store::chosen_mode;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use uuid::Uuid;

use cctui_server_kernel::bus::{Answered, Bus, BusError, PATIENT_ANSWER_TIMEOUT};
use cctui_server_kernel::commands::{
    CommandWaiters, EARLY_VERDICT_WAIT, PendingCommand, await_early_verdict, track_command,
    wait_for_verdict,
};

pub use cctui_server_kernel::dispatch_types::{
    DAEMON_OFFLINE, LaunchError, MachineSpawn, spawn_ids,
};

struct LaunchWaiter<'a> {
    waiters: &'a CommandWaiters,
    command_id: Uuid,
}

impl Drop for LaunchWaiter<'_> {
    fn drop(&mut self) {
        self.waiters.remove(&self.command_id);
    }
}

/// Whether the machine is there to take a start. A connection that died counts as open for
/// another minute, and what is sent into it is lost.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
async fn line(
    bus: &Bus,
    machine: Uuid,
    session: Option<&str>,
    within: std::time::Duration,
) -> Result<Answered, LaunchError> {
    bus.daemon_answers(machine, session, within).await.map_err(|error| match error {
        BusError::NoDaemon(_) => LaunchError::Delivery(error),
        error => {
            tracing::info!(machine_id = %machine, %error, "the machine does not answer");
            LaunchError::NoAnswer
        }
    })
}

/// Waits until `until` for a connection that answers and is `fit`.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
pub async fn wait_for_line(
    bus: &Bus,
    machine: Uuid,
    session: Option<&str>,
    until: tokio::time::Instant,
    fit: impl Fn(&Answered) -> bool,
) -> bool {
    loop {
        if line(bus, machine, session, PATIENT_ANSWER_TIMEOUT)
            .await
            .is_ok_and(|answered| fit(&answered))
        {
            return true;
        }
        if tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// Track, deliver and await an immediate refusal using the shared deadline.
///
/// Delivered means that the daemon answered on the same connection before and after the
/// start: see [`cctui_server_kernel::bus::DaemonRequest::Answer`].
///
/// The host authorizes and prepares inputs before calling this service. A send
/// failure removes pending metadata; after delivery it remains for daemon event
/// handling, including when the caller stops waiting. Cancellation abandons the
/// reply waiter, not work already sent to the machine.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(machine_id = %spawn.machine_id, command_id = %spawn.command_id)
)]
pub async fn launch_machine(
    bus: &Bus,
    pending: &DashMap<Uuid, PendingCommand>,
    waiters: &CommandWaiters,
    spawn: MachineSpawn,
) -> Result<(), LaunchError> {
    let MachineSpawn {
        machine_id,
        command_id,
        token_key,
        spec,
        failed,
        route_session,
        answer_within,
    } = spawn;
    let frame = DaemonFrameDown::Command {
        adapter_id: spec.adapter_id.as_str().to_owned(),
        command: Box::new(AdapterCommand::Spawn {
            spec,
            command_id: Some(command_id),
            session_id: Some(token_key),
        }),
        trace: None,
    };
    let route = route_session.as_deref();
    let before = line(bus, machine_id, route, answer_within).await?;
    let verdict = wait_for_verdict(waiters, command_id);
    let registration = LaunchWaiter { waiters, command_id };
    track_command(pending, command_id, None, Some(failed));
    let delivered = match route {
        Some(session) => bus.command_daemon_for_session(machine_id, session, frame).await,
        None => bus.command_daemon(machine_id, frame).await,
    };
    if let Err(error) = delivered {
        pending.remove(&command_id);
        return Err(LaunchError::Delivery(error));
    }
    let (refusal, after) = tokio::join!(
        await_early_verdict(waiters, command_id, verdict, EARLY_VERDICT_WAIT),
        line(bus, machine_id, route, answer_within),
    );
    drop(registration);
    match refusal {
        Some(detail) => Err(LaunchError::Refused(detail)),
        None if after.is_ok_and(|after| after.conn == before.conn || !after.conn.is_nil()) => Ok(()),
        None => Err(LaunchError::Unconfirmed),
    }
}

/// Persist a safe launch identity before delivering work. A lost HTTP waiter
/// does not remove the durable record or authorize an automatic resubmission.
///
/// A start may come again under its `command_id` as long as its daemon was not heard on it:
/// only for a daemon that [knows repeats](Answered::knows_repeats).
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %actor, machine_id = %spawn.machine_id, command_id = %spawn.command_id)
)]
pub async fn launch_durable(
    state: &(impl DispatchCore + crate::hooks::DispatchAccountStore),
    actor: Uuid,
    mut spawn: MachineSpawn,
) -> Result<(), LaunchError> {
    let command = spawn.command_id;
    let rules = crate::hooks::DispatchAccountStore::account_rules(state, &spawn.failed.session_id)
        .await
        .map_err(|error| match error {
            PolicyError::Db(error) => LaunchError::Storage(error),
            PolicyError::Rejected(reason) => LaunchError::Policy(reason),
        })?;
    let carried = cctui_server_kernel::accounts_types::attach(&mut spawn.spec, rules)
        .map_err(LaunchError::Policy)?;
    if !crate::machine_launches::prepare(state.pool(), command, actor, &spawn.failed).await? {
        return Ok(());
    }
    if let Some(mode) = spawn.spec.permission_mode {
        chosen_mode::keep(state.pool(), &spawn.failed.session_id, mode).await?;
    }
    crate::hooks::DispatchAccountStore::record_hook_policy(state, command, &carried).await?;
    let result =
        launch_machine(state.bus(), state.pending_commands(), state.command_waiters(), spawn).await;
    match &result {
        Ok(()) | Err(LaunchError::Unconfirmed) => {
            crate::machine_launches::delivered(state.pool(), command).await?;
        }
        Err(error @ (LaunchError::Delivery(_) | LaunchError::NoAnswer)) => {
            crate::machine_launches::delivery_failed(state.pool(), command, &error.to_string())
                .await?;
        }
        Err(LaunchError::Refused(_) | LaunchError::Storage(_) | LaunchError::Policy(_)) => {}
    }
    result
}

/// What a launch tells the user when the machine is online but no replica
/// reached its daemon connection.
pub const DAEMON_REPLICA_UNREACHABLE: &str =
    "could not reach the daemon's replica — the machine is online, try again";

/// The no-daemon message for a machine in `liveness`.
#[must_use]
pub const fn no_daemon_message(liveness: Option<MachineLiveness>) -> &'static str {
    match liveness {
        Some(MachineLiveness::Online) => DAEMON_REPLICA_UNREACHABLE,
        Some(MachineLiveness::Stale | MachineLiveness::Offline) | None => DAEMON_OFFLINE,
    }
}

/// [`no_daemon_message`] for `machine`'s heartbeat as stored.
///
/// A heartbeat inside the online window means a live daemon some replica
/// holds, so the miss is cross-replica routing, not the daemon being down.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
pub async fn no_daemon_detail(pool: &sqlx::PgPool, machine: Uuid) -> &'static str {
    let last_seen =
        sqlx::query_scalar::<_, DateTime<Utc>>("SELECT last_seen_at FROM machines WHERE id = $1")
            .bind(machine)
            .fetch_optional(pool)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(%err, %machine, "machine liveness read failed");
                None
            });
    no_daemon_message(last_seen.map(crate::targets::derive_liveness))
}

/// What a launch tells the user when its command never reached the daemon.
pub const DAEMON_DISCONNECTED: &str = "daemon disconnected mid-dispatch";

/// The detail for a delivery to `machine` that failed with `error`.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
pub async fn delivery_detail(pool: &sqlx::PgPool, machine: Uuid, error: &BusError) -> &'static str {
    match error {
        BusError::NoDaemon(_) => no_daemon_detail(pool, machine).await,
        _ => DAEMON_DISCONNECTED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_online_machine_is_never_called_offline() {
        assert_eq!(no_daemon_message(Some(MachineLiveness::Online)), DAEMON_REPLICA_UNREACHABLE);
        assert!(!DAEMON_REPLICA_UNREACHABLE.contains("offline"));
        assert!(DAEMON_REPLICA_UNREACHABLE.contains("could not reach the daemon's replica"));
        for tier in [Some(MachineLiveness::Stale), Some(MachineLiveness::Offline), None] {
            assert_eq!(no_daemon_message(tier), DAEMON_OFFLINE);
        }
    }

    #[tokio::test]
    async fn the_stored_heartbeat_picks_the_message() {
        let Some(url) = cctui_server_kernel::test_support::db_url("no_daemon_detail") else {
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user)
            .bind(format!("no-daemon-{user}"))
            .bind(format!("kh-{user}"))
            .execute(&pool)
            .await
            .unwrap();
        let seed = async |age: chrono::Duration| {
            let machine = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO machines (id, user_id, name, key_hash, last_seen_at) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(machine)
            .bind(user)
            .bind(format!("m-{machine}"))
            .bind(format!("mk-{machine}"))
            .bind(Utc::now() - age)
            .execute(&pool)
            .await
            .unwrap();
            machine
        };
        let online = seed(chrono::Duration::seconds(10)).await;
        let gone = seed(chrono::Duration::hours(2)).await;

        assert_eq!(no_daemon_detail(&pool, online).await, DAEMON_REPLICA_UNREACHABLE);
        assert_eq!(no_daemon_detail(&pool, gone).await, DAEMON_OFFLINE);
        assert_eq!(no_daemon_detail(&pool, Uuid::new_v4()).await, DAEMON_OFFLINE);
    }
}
