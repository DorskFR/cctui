//! Execution-target connectivity snapshot.
use crate::context::DispatchCore;
use axum::Json;
use axum::extract::{Path, State};
use cctui_server_kernel::error::AppError;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

/// Connectivity snapshot used by daemon enrollment verification.
///
/// Hosts enforce read scope and resource access before serving this snapshot.
#[derive(Serialize)]
pub struct MachineStatusResponse {
    pub machine_id: Uuid,
    pub name: String,
    /// A daemon WS for this machine is currently connected. Stronger than `liveness`,
    /// which a just-inserted row satisfies before any daemon ever connects.
    pub connected: bool,
    pub bound_permission_requests: bool,
    pub liveness: cctui_proto::models::MachineLiveness,
    pub last_seen_at: DateTime<Utc>,
    pub revoked: bool,
    /// Last-known per-subsystem daemon bandwidth. `None` until the
    /// machine's daemon has sent a heartbeat carrying counters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bandwidth: Option<MachineBandwidth>,
}

/// Persisted per-subsystem byte totals for one machine.
#[derive(Serialize, sqlx::FromRow)]
pub struct MachineBandwidth {
    pub forward: i64,
    pub retransmit: i64,
    pub backfill: i64,
    pub self_update: i64,
    pub blob_put: i64,
    pub heartbeat: i64,
    pub updated_at: DateTime<Utc>,
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "machine_status", machine_id = %machine_id),
)]
pub async fn machine_status<S: DispatchCore>(
    State(state): State<S>,
    Path(machine_id): Path<Uuid>,
) -> Result<Json<MachineStatusResponse>, AppError> {
    let row: Option<(String, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT name, last_seen_at, revoked_at FROM machines \
         WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(machine_id)
    .fetch_optional(state.pool())
    .await?;
    let Some((name, last_seen_at, revoked_at)) = row else {
        return Err(AppError::not_found("machine not found"));
    };
    let connected = state.bus().daemon_connected(machine_id);
    Ok(Json(MachineStatusResponse {
        machine_id,
        name,
        connected,
        bound_permission_requests: state.bus().has_bound_permission_requests(machine_id),
        liveness: crate::targets::derive_liveness(last_seen_at),
        last_seen_at,
        revoked: revoked_at.is_some(),
        bandwidth: None,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::extract::{Path, State};
    use cctui_proto::models::MachineLiveness;
    use cctui_server_kernel::auth::AuthConfig;
    use cctui_server_kernel::bus::Bus;
    use cctui_server_kernel::commands::{CommandWaiters, PendingCommand};
    use cctui_server_kernel::test_support::spans::SpanCapture;
    use cctui_server_kernel::test_support::{TestHost, unreachable_pool};
    use dashmap::DashMap;
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::context::DispatchCore;
    use crate::dispatchers::Registry;

    #[derive(Clone)]
    struct Host {
        kernel: TestHost,
        registry: Arc<Registry>,
        dispatcher_liveness: Arc<DashMap<Uuid, MachineLiveness>>,
        machine_liveness: Arc<DashMap<Uuid, MachineLiveness>>,
    }

    impl DispatchCore for Host {
        fn pool(&self) -> &PgPool {
            &self.kernel.pool
        }
        fn bus(&self) -> &Bus {
            &self.kernel.bus
        }
        fn auth_config(&self) -> &AuthConfig {
            &self.kernel.auth_config
        }
        fn http_client(&self) -> &reqwest::Client {
            &self.kernel.http_client
        }
        fn pending_commands(&self) -> &DashMap<Uuid, PendingCommand> {
            &self.kernel.pending_commands
        }
        fn command_waiters(&self) -> &CommandWaiters {
            &self.kernel.command_waiters
        }
        fn spawn_capabilities(&self) -> &DashMap<String, cctui_proto::api::SpawnCapability> {
            &self.kernel.spawn_capabilities
        }
        fn session_usd_budgets(&self) -> &DashMap<String, f64> {
            &self.kernel.session_usd_budgets
        }
        fn dispatcher_registry(&self) -> &Arc<Registry> {
            &self.registry
        }
        fn dispatcher_liveness(&self) -> &DashMap<Uuid, MachineLiveness> {
            &self.dispatcher_liveness
        }
        fn machine_liveness(&self) -> &DashMap<Uuid, MachineLiveness> {
            &self.machine_liveness
        }
    }

    #[tokio::test]
    async fn machine_status_emits_an_otel_span() {
        let capture = SpanCapture::default();
        let _guard = capture.install();
        let state = Host {
            kernel: TestHost::new(unreachable_pool()),
            registry: Arc::new(Registry::new()),
            dispatcher_liveness: Arc::new(DashMap::new()),
            machine_liveness: Arc::new(DashMap::new()),
        };
        let machine_id = Uuid::new_v4();
        let _ = super::machine_status(State(state), Path(machine_id)).await;
        let span = capture.find("machine_status").expect("span emitted");
        assert_eq!(span.target, "otel");
        assert_eq!(span.field("code.function.name"), Some("machine_status"));
        assert_eq!(span.field("machine_id"), Some(machine_id.to_string().as_str()));
    }
}
