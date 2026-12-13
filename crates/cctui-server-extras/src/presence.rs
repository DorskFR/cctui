//! Replica-aware WS presence + pod discovery.
//!
//! The daemon/dispatcher connection registries in the host state
//! are per-pod in-memory maps, so with multiple server replicas an HTTP request
//! that needs a live WS can land on a pod that doesn't hold it. Each replica
//! records the WS connections it terminates in the `ws_presence` table; a pod
//! that misses locally consults the table and, when a live peer owns the
//! connection, the host's `PeerHttpTransport` forwards the frame
//! to that peer over the internal bus endpoints.
//!
//! `pods` is the pod-level twin of `ws_presence`: each replica registers its
//! own (name, IP) row and heartbeats it, so event publish can fan out to every
//! live peer replica.
//!
//! Registration only happens when the pod knows its own routable IP
//! (`CCTUI_POD_IP`, injected via the k8s downward API). Without it — local dev,
//! single-replica deployments — nothing is written and behavior is exactly the
//! single-pod model; lookups still work so such a pod can forward
//! *to* registered peers.

use dashmap::DashMap;
use sqlx::PgPool;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

use crate::context::ExtrasContext;

pub use cctui_server_kernel::extras_types::{Kind, LIVE_WITHIN_SECS};

/// Cadence of the per-pod heartbeat task.
const HEARTBEAT_SECS: u64 = 15;
/// Rows a crashed peer never deleted are reaped past this age. Far beyond
/// [`LIVE_WITHIN_SECS`] so a reap never races a slow-but-alive heartbeat.
const REAP_AFTER_SECS: i32 = 600;

/// This pod's identity for presence rows. Built once at boot.
pub struct PodIdentity {
    /// Pod (host) name — unique per replica; scopes our own rows.
    pub pod: String,
    /// Routable IP peers can reach this pod's HTTP port on. `None` disables
    /// registration (this pod never OWNS forwardable rows).
    pub ip: Option<String>,
    /// The `ws_presence` rows this pod currently owns, with the connection
    /// that registered each. The heartbeat re-upserts them, so a row reaped
    /// while the DB was unreachable comes back on the next tick instead of
    /// staying gone until the WS reconnects.
    pub owned: DashMap<(Kind, Uuid), Uuid>,
    /// Set by [`withdraw`] on shutdown: the heartbeat must not resurrect rows
    /// peers are meant to stop routing to.
    withdrawn: AtomicBool,
}

impl PodIdentity {
    /// `CCTUI_POD_IP` (downward API) + `HOSTNAME`. No IP ⇒ registration off.
    pub fn from_env() -> Self {
        let pod = std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".into());
        let ip = std::env::var("CCTUI_POD_IP").ok().filter(|s| !s.trim().is_empty());
        match &ip {
            Some(ip) => tracing::info!(pod, ip, "WS presence registration enabled"),
            None => {
                tracing::info!(pod, "CCTUI_POD_IP unset — WS presence registration disabled");
            }
        }
        Self { pod, ip, owned: DashMap::new(), withdrawn: AtomicBool::new(false) }
    }

    /// Pass `entity_id`'s row from connection `from` to `to`, if `from` still
    /// owns it, so the row goes with whichever connection closes last.
    pub fn hand_off(&self, kind: Kind, entity_id: Uuid, from: Uuid, to: Uuid) -> bool {
        self.owned
            .get_mut(&(kind, entity_id))
            .filter(|owner| **owner == from)
            .map(|mut owner| *owner = to)
            .is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn for_test(pod: &str, ip: &str) -> Self {
        Self {
            pod: pod.into(),
            ip: Some(ip.into()),
            owned: DashMap::new(),
            withdrawn: AtomicBool::new(false),
        }
    }
}

/// Record this pod as the owner of `entity_id`'s live WS.
///
/// Upsert: on a
/// cross-pod reconnect the newest connection wins, exactly like the in-memory
/// registries. No-op without a pod IP. Best-effort — a presence write failure
/// must never break the WS itself.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "register", kind = ?kind, entity_id = %entity_id))]
pub async fn register(state: &impl ExtrasContext, kind: Kind, entity_id: Uuid) {
    register_conn(state, kind, entity_id, Uuid::nil()).await;
}

/// [`register`] on behalf of connection `conn`, which alone may unregister it.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "register_conn", kind = ?kind, entity_id = %entity_id))]
pub async fn register_conn(state: &impl ExtrasContext, kind: Kind, entity_id: Uuid, conn: Uuid) {
    let Some(ip) = state.presence().ip.as_deref() else { return };
    state.presence().owned.insert((kind, entity_id), conn);
    upsert(state, kind, entity_id, ip).await;
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "upsert", kind = ?kind, entity_id = %entity_id))]
async fn upsert(state: &impl ExtrasContext, kind: Kind, entity_id: Uuid, ip: &str) {
    if let Err(err) = sqlx::query(
        "INSERT INTO ws_presence (kind, entity_id, pod, pod_ip, connected_at, heartbeat_at) \
         VALUES ($1, $2, $3, $4, now(), now()) \
         ON CONFLICT (kind, entity_id) DO UPDATE SET \
           pod = EXCLUDED.pod, pod_ip = EXCLUDED.pod_ip, \
           connected_at = now(), heartbeat_at = now()",
    )
    .bind(kind.as_str())
    .bind(entity_id)
    .bind(&state.presence().pod)
    .bind(ip)
    .execute(state.pool())
    .await
    {
        tracing::warn!(%err, %entity_id, kind = kind.as_str(), "ws_presence register failed");
    }
}

/// Drop this pod's presence row for `entity_id`.
///
/// Guarded by `pod = self`: if
/// the entity already reconnected to a peer (which upserted the row over to
/// itself), our late disconnect cleanup must not delete the new owner's row —
/// the cross-pod twin of the `remove_if(same_channel)` guard.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "unregister", kind = ?kind, entity_id = %entity_id))]
pub async fn unregister(state: &impl ExtrasContext, kind: Kind, entity_id: Uuid) {
    unregister_conn(state, kind, entity_id, Uuid::nil()).await;
}

/// [`unregister`] by connection `conn`:
///
/// a no-op once another connection on
/// this pod registered the entity, so a late close never deletes a
/// reconnect's row. A registration landing while the delete is in flight is
/// written back after it.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "unregister_conn", kind = ?kind, entity_id = %entity_id))]
pub async fn unregister_conn(state: &impl ExtrasContext, kind: Kind, entity_id: Uuid, conn: Uuid) {
    let Some(ip) = state.presence().ip.as_deref() else { return };
    let key = (kind, entity_id);
    if state.presence().owned.remove_if(&key, |_, owner| *owner == conn).is_none() {
        return;
    }
    if let Err(err) =
        sqlx::query("DELETE FROM ws_presence WHERE kind = $1 AND entity_id = $2 AND pod = $3")
            .bind(kind.as_str())
            .bind(entity_id)
            .bind(&state.presence().pod)
            .execute(state.pool())
            .await
    {
        tracing::warn!(%err, %entity_id, kind = kind.as_str(), "ws_presence unregister failed");
    }
    if state.presence().owned.contains_key(&key) {
        upsert(state, kind, entity_id, ip).await;
    }
}

/// Drop the owner row for `entity_id` only while it still names `pod_ip`:
///
/// a
/// router that found the owner unreachable forgets it without clobbering a
/// reconnect that has since moved the row to another pod. Returns whether a
/// row was dropped.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "forget_owner", kind = ?kind, entity_id = %entity_id))]
pub async fn forget_owner(pool: &PgPool, kind: Kind, entity_id: Uuid, pod_ip: &str) -> bool {
    sqlx::query("DELETE FROM ws_presence WHERE kind = $1 AND entity_id = $2 AND pod_ip = $3")
        .bind(kind.as_str())
        .bind(entity_id)
        .bind(pod_ip)
        .execute(pool)
        .await
        .map_err(|err| tracing::warn!(%err, %entity_id, "ws_presence forget failed"))
        .is_ok_and(|done| done.rows_affected() > 0)
}

/// Shutdown: remove every row naming this pod and mute its heartbeat, so peers
/// stop routing here the moment the listener closes instead of after the
/// heartbeat window expires. No-op without a pod IP.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "withdraw", pod = %me.pod))]
pub async fn withdraw(pool: &PgPool, me: &PodIdentity) {
    if me.ip.is_none() {
        return;
    }
    me.withdrawn.store(true, Ordering::SeqCst);
    for sql in ["DELETE FROM ws_presence WHERE pod = $1", "DELETE FROM pods WHERE pod = $1"] {
        if let Err(err) = sqlx::query(sql).bind(&me.pod).execute(pool).await {
            tracing::warn!(%err, pod = me.pod, "presence withdraw failed");
        }
    }
}

/// The IP of a live PEER pod owning `entity_id`'s WS, if any.
///
/// `None` means
/// "no live peer owns it" — either truly offline, or a stale row (crashed pod),
/// or we own it ourselves (callers check the in-memory registry first, so a
/// self-row here still means the connection is gone locally → offline).
///
/// Pool-level (the bus transport holds a pool + pod name, not the whole
/// `AppState` — the bus is built before it).
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "peer_owner_ip", kind = ?kind, entity_id = %entity_id))]
pub async fn peer_owner_ip(
    pool: &PgPool,
    self_pod: &str,
    kind: Kind,
    entity_id: Uuid,
) -> Option<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT pod_ip FROM ws_presence \
         WHERE kind = $1 AND entity_id = $2 AND pod <> $3 \
           AND heartbeat_at > now() - make_interval(secs => $4)",
    )
    .bind(kind.as_str())
    .bind(entity_id)
    .bind(self_pod)
    .bind(f64::from(LIVE_WITHIN_SECS))
    .fetch_optional(pool)
    .await
    .map_err(|err| tracing::warn!(%err, %entity_id, "ws_presence lookup failed"))
    .ok()
    .flatten()
}

/// The peer pod holding a preview's daemon link:
///
/// the pod that announced the
/// session, else the pod owning the machine (a machine id can be shared by
/// several daemons, so the session row is the precise answer).
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "preview_owner_ip", preview_id = %preview.id))]
pub async fn preview_owner_ip(
    state: &impl ExtrasContext,
    preview: &crate::preview::Preview,
) -> Option<String> {
    let pod = &state.presence().pod;
    if let Ok(session) = Uuid::parse_str(&preview.session_id)
        && let Some(ip) = peer_owner_ip(state.pool(), pod, Kind::Session, session).await
    {
        return Some(ip);
    }
    peer_owner_ip(state.pool(), pod, Kind::Daemon, preview.machine_id).await
}

/// IPs of every live PEER pod (excluding this one), for event fan-out.
///
/// Best-effort: a lookup failure logs and returns empty — DB
/// persistence remains the source of truth for refetch, so a missed relay
/// degrades to today's single-pod visibility rather than an error.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "live_peer_pods"))]
pub async fn live_peer_pods(pool: &PgPool, self_pod: &str) -> Vec<String> {
    read_live_peer_pods(pool, self_pod)
        .await
        .map_err(|err| tracing::warn!(%err, "pods lookup failed"))
        .unwrap_or_default()
}

/// [`live_peer_pods`], failing instead of reading as no peers.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "read_live_peer_pods"))]
pub async fn read_live_peer_pods(
    pool: &PgPool,
    self_pod: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT pod_ip FROM pods \
         WHERE pod <> $1 AND heartbeat_at > now() - make_interval(secs => $2)",
    )
    .bind(self_pod)
    .bind(f64::from(LIVE_WITHIN_SECS))
    .fetch_all(pool)
    .await
}

/// Boot cleanup + heartbeat loop.
///
/// On start, drop any rows a previous
/// incarnation of THIS pod name left behind (a crashed process can't
/// unregister) and register this pod in `pods`; then re-upsert our rows every
/// [`HEARTBEAT_SECS`] and opportunistically reap long-dead rows from crashed
/// peers so the tables stay small. Spawned from `main` only when registration
/// is enabled (pod IP known).
pub async fn heartbeat_task(state: impl ExtrasContext) {
    boot_register(&state).await;
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(HEARTBEAT_SECS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        heartbeat_tick(state.pool(), state.presence()).await;
    }
}

/// Boot-time presence bookkeeping: drop stale `ws_presence` rows from a prior
/// incarnation of this pod name and self-register in `pods`.
/// Upsert: a restarted pod with the same name simply takes its row over.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "boot_register"))]
async fn boot_register(state: &impl ExtrasContext) {
    if let Err(err) = sqlx::query("DELETE FROM ws_presence WHERE pod = $1")
        .bind(&state.presence().pod)
        .execute(state.pool())
        .await
    {
        tracing::warn!(%err, "ws_presence boot cleanup failed");
    }
    if let Some(ip) = state.presence().ip.as_deref()
        && let Err(err) = sqlx::query(
            "INSERT INTO pods (pod, pod_ip, started_at, heartbeat_at) \
             VALUES ($1, $2, now(), now()) \
             ON CONFLICT (pod) DO UPDATE SET \
               pod_ip = EXCLUDED.pod_ip, started_at = now(), heartbeat_at = now()",
        )
        .bind(&state.presence().pod)
        .bind(ip)
        .execute(state.pool())
        .await
    {
        tracing::warn!(%err, "pods register failed");
    }
}

/// One heartbeat:
///
/// re-upsert this pod's `pods` row and every `ws_presence` row
/// it owns, then reap rows crashed PEERS never deleted. Upserts rather than
/// updates because a DB outage longer than [`REAP_AFTER_SECS`] lets a peer reap
/// our rows; an UPDATE would then match nothing forever and this replica would
/// silently vanish from fan-out until restarted. The reaps exclude our own rows
/// so a replica can never delete itself.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "heartbeat_tick", pod = %me.pod))]
pub async fn heartbeat_tick(pool: &PgPool, me: &PodIdentity) {
    let Some(ip) = me.ip.as_deref() else { return };
    if me.withdrawn.load(Ordering::SeqCst) {
        return;
    }
    match sqlx::query_scalar::<_, bool>(
        "INSERT INTO pods (pod, pod_ip, started_at, heartbeat_at) \
         VALUES ($1, $2, now(), now()) \
         ON CONFLICT (pod) DO UPDATE SET pod_ip = EXCLUDED.pod_ip, heartbeat_at = now() \
         RETURNING (xmax = 0)",
    )
    .bind(&me.pod)
    .bind(ip)
    .fetch_one(pool)
    .await
    {
        Ok(true) => tracing::warn!(pod = me.pod, "pods row was missing; re-registered"),
        Ok(false) => {}
        Err(err) => tracing::warn!(%err, "pods heartbeat failed"),
    }

    let owned: Vec<(Kind, Uuid)> = me.owned.iter().map(|r| *r.key()).collect();
    for (kind, entity_id) in owned {
        if let Err(err) = sqlx::query(
            "INSERT INTO ws_presence (kind, entity_id, pod, pod_ip, connected_at, heartbeat_at) \
             VALUES ($1, $2, $3, $4, now(), now()) \
             ON CONFLICT (kind, entity_id) DO UPDATE SET heartbeat_at = now() \
             WHERE ws_presence.pod = EXCLUDED.pod",
        )
        .bind(kind.as_str())
        .bind(entity_id)
        .bind(&me.pod)
        .bind(ip)
        .execute(pool)
        .await
        {
            tracing::warn!(%err, %entity_id, kind = kind.as_str(), "ws_presence heartbeat failed");
        }
    }

    for sql in [
        "DELETE FROM ws_presence \
         WHERE pod <> $1 AND heartbeat_at < now() - make_interval(secs => $2)",
        "DELETE FROM pods WHERE pod <> $1 AND heartbeat_at < now() - make_interval(secs => $2)",
    ] {
        let _ = sqlx::query(sql).bind(&me.pod).bind(f64::from(REAP_AFTER_SECS)).execute(pool).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> Option<PgPool> {
        let url = cctui_server_kernel::test_support::db_url("presence")?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    fn prefix(tag: &str) -> String {
        format!("cct1070-{tag}-{}-", Uuid::new_v4().simple())
    }

    /// `live_peer_pods` is unscoped by design — in production every `pods` row
    /// is a real peer — so on a shared test database it also returns other
    /// tests' pods. Assert against this test's own IPs only.
    async fn live_peer_ips(pool: &PgPool, self_pod: &str, prefix: &str) -> Vec<String> {
        let mut ips = live_peer_pods(pool, self_pod).await;
        ips.retain(|ip| ip.starts_with(prefix));
        ips
    }

    async fn wipe(pool: &PgPool, prefix: &str) {
        let like = format!("{prefix}%");
        sqlx::query("DELETE FROM pods WHERE pod LIKE $1").bind(&like).execute(pool).await.unwrap();
        sqlx::query("DELETE FROM ws_presence WHERE pod LIKE $1")
            .bind(&like)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn age_pod(pool: &PgPool, pod: &str, secs: i32) {
        sqlx::query(
            "UPDATE pods SET heartbeat_at = now() - make_interval(secs => $2) WHERE pod = $1",
        )
        .bind(pod)
        .bind(f64::from(secs))
        .execute(pool)
        .await
        .unwrap();
    }

    async fn pod_exists(pool: &PgPool, pod: &str) -> bool {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM pods WHERE pod = $1)")
            .bind(pod)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn ws_owner(pool: &PgPool, kind: Kind, id: Uuid) -> Option<String> {
        sqlx::query_scalar::<_, String>(
            "SELECT pod FROM ws_presence WHERE kind = $1 AND entity_id = $2",
        )
        .bind(kind.as_str())
        .bind(id)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    /// A DB outage past the reap window lets a peer delete our `pods` row. The
    /// next heartbeat must bring it back so fan-out resumes without a restart.
    #[tokio::test]
    async fn heartbeat_re_registers_a_reaped_pods_row() {
        let Some(pool) = pool().await else { return };
        let prefix = prefix("rereg");
        let ip_a = format!("{prefix}10.0.0.1");
        let a = PodIdentity::for_test(&format!("{prefix}a"), &ip_a);
        let b = PodIdentity::for_test(&format!("{prefix}b"), &format!("{prefix}10.0.0.2"));

        heartbeat_tick(&pool, &a).await;
        assert!(pod_exists(&pool, &a.pod).await);
        sqlx::query("DELETE FROM pods WHERE pod = $1").bind(&a.pod).execute(&pool).await.unwrap();
        assert!(live_peer_ips(&pool, &b.pod, &prefix).await.is_empty());

        heartbeat_tick(&pool, &a).await;
        assert_eq!(live_peer_ips(&pool, &b.pod, &prefix).await, vec![ip_a]);
        wipe(&pool, &prefix).await;
    }

    /// The reap deletes stale peers but never this pod's own row, even when
    /// our own heartbeat is older than the reap window.
    #[tokio::test]
    async fn reap_skips_self_and_removes_stale_peers() {
        let Some(pool) = pool().await else { return };
        let prefix = prefix("reap");
        let ip_a = format!("{prefix}10.0.1.1");
        let a = PodIdentity::for_test(&format!("{prefix}a"), &ip_a);
        let b = PodIdentity::for_test(&format!("{prefix}b"), &format!("{prefix}10.0.1.2"));
        let c = PodIdentity::for_test(&format!("{prefix}c"), &format!("{prefix}10.0.1.3"));
        for p in [&a, &b, &c] {
            heartbeat_tick(&pool, p).await;
        }
        age_pod(&pool, &a.pod, REAP_AFTER_SECS + 60).await;
        age_pod(&pool, &b.pod, REAP_AFTER_SECS + 60).await;

        heartbeat_tick(&pool, &a).await;
        assert!(pod_exists(&pool, &a.pod).await, "a must never reap itself");
        assert!(!pod_exists(&pool, &b.pod).await, "stale peer b is reaped");
        assert!(pod_exists(&pool, &c.pod).await, "live peer c is kept");
        assert_eq!(live_peer_ips(&pool, &c.pod, &prefix).await, vec![ip_a]);
        wipe(&pool, &prefix).await;
    }

    /// Owned `ws_presence` rows are re-upserted on every tick, so a reaped row
    /// returns; a row a peer has since taken over is left alone.
    #[tokio::test]
    async fn heartbeat_restores_owned_ws_rows_without_stealing_peer_rows() {
        let Some(pool) = pool().await else { return };
        let prefix = prefix("ws");
        let ip_a = format!("{prefix}10.0.2.1");
        let a = PodIdentity::for_test(&format!("{prefix}a"), &ip_a);
        let reaped = Uuid::new_v4();
        let moved = Uuid::new_v4();
        a.owned.insert((Kind::Daemon, reaped), Uuid::nil());
        a.owned.insert((Kind::Session, moved), Uuid::nil());
        sqlx::query(
            "INSERT INTO ws_presence (kind, entity_id, pod, pod_ip) VALUES ('session', $1, $2, $3)",
        )
        .bind(moved)
        .bind(format!("{prefix}b"))
        .bind(format!("{prefix}10.0.2.2"))
        .execute(&pool)
        .await
        .unwrap();

        heartbeat_tick(&pool, &a).await;
        assert_eq!(ws_owner(&pool, Kind::Daemon, reaped).await.as_deref(), Some(a.pod.as_str()));
        assert_eq!(
            ws_owner(&pool, Kind::Session, moved).await.as_deref(),
            Some(format!("{prefix}b").as_str())
        );
        assert_eq!(
            peer_owner_ip(&pool, &format!("{prefix}b"), Kind::Daemon, reaped).await.as_deref(),
            Some(ip_a.as_str())
        );
        wipe(&pool, &prefix).await;
    }

    /// A router that found an owner unreachable drops its row, but only while
    /// the row still names that IP: a reconnect that moved it stays.
    #[tokio::test]
    async fn forget_owner_only_drops_the_row_still_naming_that_ip() {
        let Some(pool) = pool().await else { return };
        let prefix = prefix("forget");
        let ip_a = format!("{prefix}10.0.3.1");
        let ip_b = format!("{prefix}10.0.3.2");
        let a = PodIdentity::for_test(&format!("{prefix}a"), &ip_a);
        let machine = Uuid::new_v4();
        a.owned.insert((Kind::Daemon, machine), Uuid::nil());
        heartbeat_tick(&pool, &a).await;

        assert!(!forget_owner(&pool, Kind::Daemon, machine, &ip_b).await);
        assert_eq!(ws_owner(&pool, Kind::Daemon, machine).await.as_deref(), Some(a.pod.as_str()));
        assert!(forget_owner(&pool, Kind::Daemon, machine, &ip_a).await);
        assert_eq!(ws_owner(&pool, Kind::Daemon, machine).await, None);
        assert!(!forget_owner(&pool, Kind::Daemon, machine, &ip_a).await);
        wipe(&pool, &prefix).await;
    }

    /// Withdrawing removes this pod's `pods` and `ws_presence` rows and keeps
    /// a late heartbeat tick from bringing them back.
    #[tokio::test]
    async fn withdraw_drops_this_pods_rows_and_mutes_its_heartbeat() {
        let Some(pool) = pool().await else { return };
        let prefix = prefix("withdraw");
        let ip_a = format!("{prefix}10.0.4.1");
        let a = PodIdentity::for_test(&format!("{prefix}a"), &ip_a);
        let b = PodIdentity::for_test(&format!("{prefix}b"), &format!("{prefix}10.0.4.2"));
        let machine = Uuid::new_v4();
        a.owned.insert((Kind::Daemon, machine), Uuid::nil());
        heartbeat_tick(&pool, &a).await;
        assert_eq!(
            peer_owner_ip(&pool, &b.pod, Kind::Daemon, machine).await.as_deref(),
            Some(ip_a.as_str())
        );

        withdraw(&pool, &a).await;
        assert!(!pod_exists(&pool, &a.pod).await);
        assert_eq!(peer_owner_ip(&pool, &b.pod, Kind::Daemon, machine).await, None);

        heartbeat_tick(&pool, &a).await;
        assert!(!pod_exists(&pool, &a.pod).await, "a withdrawn pod stays gone");
        assert_eq!(ws_owner(&pool, Kind::Daemon, machine).await, None);
        wipe(&pool, &prefix).await;
    }

    #[test]
    fn a_hand_off_moves_only_a_row_the_closing_connection_owns() {
        let me = PodIdentity::for_test("pod", "10.0.5.1");
        let (machine, closing, survivor, other) =
            (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        me.owned.insert((Kind::Daemon, machine), closing);
        assert!(me.hand_off(Kind::Daemon, machine, closing, survivor));
        assert_eq!(me.owned.get(&(Kind::Daemon, machine)).map(|r| *r), Some(survivor));
        assert!(!me.hand_off(Kind::Daemon, machine, closing, other));
        assert_eq!(me.owned.get(&(Kind::Daemon, machine)).map(|r| *r), Some(survivor));
        assert!(!me.hand_off(Kind::Daemon, Uuid::new_v4(), closing, survivor));
    }
}
