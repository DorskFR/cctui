//! Dispatcher heartbeat transitions and lifecycle audit.
use crate::context::DispatchCore;
use cctui_proto::models::MachineLiveness;
use cctui_server_kernel::events::{self, Actor, Event, kind};
use uuid::Uuid;

/// Record `tier` for an enrolled `dispatcher_id` and broadcast a
/// [`cctui_proto::ws::ServerEvent::DispatcherLiveness`] iff it changed. Peer of
/// the machine lifecycle service.
pub fn record_and_broadcast_dispatcher(
    state: &impl DispatchCore,
    dispatcher_id: Uuid,
    tier: MachineLiveness,
) {
    let changed =
        state.dispatcher_liveness().insert(dispatcher_id, tier).is_none_or(|prev| prev != tier);
    if changed {
        tracing::info!(%dispatcher_id, ?tier, "dispatcher liveness changed");
        state.bus().publish_server(cctui_proto::ws::ServerEvent::DispatcherLiveness {
            dispatcher_id,
            liveness: tier,
        });
        let logged = match tier {
            MachineLiveness::Online => {
                Some((kind::SYSTEM_DISPATCHER_ONLINE, events::Severity::Info))
            }
            MachineLiveness::Offline => {
                Some((kind::SYSTEM_DISPATCHER_OFFLINE, events::Severity::Warn))
            }
            MachineLiveness::Stale => None,
        };
        if let Some((event_kind, severity)) = logged {
            events::record(
                state.pool(),
                state.bus(),
                Event::new(event_kind, Actor::System)
                    .severity(severity)
                    .detail(serde_json::json!({ "dispatcher_id": dispatcher_id })),
            );
        }
    }
}
/// Re-derive every live dispatcher's tier from its persisted `last_seen_at` and
/// broadcast any transitions.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "sweep"))]
pub async fn sweep(state: &impl DispatchCore) {
    let rows: Vec<(Uuid, chrono::DateTime<chrono::Utc>)> = match sqlx::query_as(
        "SELECT id, last_seen_at FROM dispatchers WHERE deleted_at IS NULL AND revoked_at IS NULL",
    )
    .fetch_all(state.pool())
    .await
    {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(%err, "dispatcher liveness sweep query failed");
            return;
        }
    };
    for (id, last_seen_at) in rows {
        record_and_broadcast_dispatcher(state, id, crate::targets::derive_liveness(last_seen_at));
    }
}
