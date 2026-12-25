use std::collections::HashSet;

use cctui_proto::adapter::AdapterEvent;
use cctui_proto::ws::DaemonFrameUp;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    Mine,
    Foreign,
    Absent,
}

const MAX_CACHED_OWNERS: usize = 10_000;

/// Which sessions a daemon connection's machine owns.
///
/// The row's `machine_uuid` and `user_id` must both match; a NULL on either is
/// foreign. A connection opened
/// with a session-bound worker key owns only that session and the ones it
/// spawned. Only settled answers are cached; an absent row may be created by
/// this connection's next upsert.
pub struct SessionOwners {
    machine_id: Uuid,
    user_id: Uuid,
    bound: Option<String>,
    known: std::collections::HashMap<String, bool>,
    warned: HashSet<String>,
}

impl SessionOwners {
    #[must_use]
    pub fn new(machine_id: Uuid, user_id: Uuid) -> Self {
        Self {
            machine_id,
            user_id,
            bound: None,
            known: std::collections::HashMap::new(),
            warned: HashSet::new(),
        }
    }

    /// Confine this connection to `root`'s spawn tree.
    #[must_use]
    pub fn bound_to(mut self, root: Option<String>) -> Self {
        self.bound = root;
        self
    }

    /// Whether a bound connection may act on `local_id` at all; always true
    /// for an unbound one. A lookup failure refuses.
    pub async fn reaches(&self, pool: &sqlx::PgPool, local_id: &str) -> bool {
        self.in_tree(pool, local_id).await.unwrap_or_else(|err| {
            tracing::warn!(%err, %local_id, "worker session lineage lookup failed; frame dropped");
            false
        })
    }

    async fn in_tree(&self, pool: &sqlx::PgPool, local_id: &str) -> Result<bool, sqlx::Error> {
        match &self.bound {
            None => Ok(true),
            Some(root) if root == local_id => Ok(true),
            Some(root) => {
                cctui_server_kernel::auth::session_descends_from(pool, local_id, root).await
            }
        }
    }

    /// Codex and opencode announce a native id, not the spawn key the server granted.
    pub async fn adopt(&self, pool: &sqlx::PgPool, local_id: &str, anchors: &[&str]) -> bool {
        let Some(root) = &self.bound else { return false };
        if local_id == root || !matches!(self.in_tree(pool, local_id).await, Ok(false)) {
            return false;
        }
        let mut anchor = None;
        for &candidate in anchors.iter().filter(|a| !a.is_empty() && **a != local_id) {
            if matches!(self.in_tree(pool, candidate).await, Ok(true)) {
                anchor = Some(candidate);
                break;
            }
        }
        let Some(anchor) = anchor else { return false };
        let added = sqlx::query(
            "INSERT INTO spawn_tree_grants (root_id, parent_id, child_id, budget_usd) \
             SELECT $1, $2, $3, 0 WHERE NOT EXISTS (SELECT 1 FROM sessions WHERE id = $3) \
             ON CONFLICT (child_id) DO NOTHING",
        )
        .bind(root)
        .bind(anchor)
        .bind(local_id)
        .execute(pool)
        .await;
        match added {
            Ok(done) if done.rows_affected() > 0 => {
                tracing::info!(%root, %anchor, %local_id, "worker session joined its spawn tree");
                true
            }
            Ok(_) => false,
            Err(err) => {
                tracing::warn!(%err, %local_id, "worker session adoption failed");
                false
            }
        }
    }

    pub async fn resolve(
        &mut self,
        pool: &sqlx::PgPool,
        local_id: &str,
    ) -> Result<Ownership, sqlx::Error> {
        if let Some(&mine) = self.known.get(local_id) {
            return Ok(if mine { Ownership::Mine } else { Ownership::Foreign });
        }
        if !self.in_tree(pool, local_id).await? {
            return Ok(Ownership::Foreign);
        }
        let row: Option<(Option<Uuid>, Option<Uuid>)> =
            sqlx::query_as("SELECT machine_uuid, user_id FROM sessions WHERE id = $1")
                .bind(local_id)
                .fetch_optional(pool)
                .await?;
        let Some((machine, user)) = row else { return Ok(Ownership::Absent) };
        let mine = machine == Some(self.machine_id) && user == Some(self.user_id);
        if self.known.len() >= MAX_CACHED_OWNERS {
            self.known.clear();
            self.warned.clear();
        }
        self.known.insert(local_id.to_owned(), mine);
        Ok(if mine { Ownership::Mine } else { Ownership::Foreign })
    }
}

#[must_use]
pub fn announced(frame: &DaemonFrameUp) -> Option<(&str, Vec<&str>)> {
    let DaemonFrameUp::Event { event: AdapterEvent::SessionStarted { local_id, meta }, .. } = frame
    else {
        return None;
    };
    let extra = |key| meta.extra.get(key).and_then(serde_json::Value::as_str);
    let anchors = [extra("spawn_key"), meta.parent_local_id.as_deref(), extra("dispatch_session")]
        .into_iter()
        .flatten()
        .collect();
    Some((local_id, anchors))
}

/// [`try_admit`] where a lookup failure refuses.
pub async fn admit(owners: &mut SessionOwners, pool: &sqlx::PgPool, local_id: &str) -> bool {
    try_admit(owners, pool, local_id).await.unwrap_or_else(|err| {
        tracing::warn!(%err, %local_id, "session ownership lookup failed; frame dropped");
        false
    })
}

/// Whether a frame scoped to `local_id` may be processed for this connection.
pub async fn try_admit(
    owners: &mut SessionOwners,
    pool: &sqlx::PgPool,
    local_id: &str,
) -> sqlx::Result<bool> {
    Ok(match owners.resolve(pool, local_id).await? {
        Ownership::Mine | Ownership::Absent => true,
        Ownership::Foreign => {
            if owners.warned.insert(local_id.to_owned()) {
                tracing::warn!(
                    machine_id = %owners.machine_id,
                    %local_id,
                    "dropping daemon frames for a session another machine owns",
                );
            } else {
                tracing::debug!(%local_id, "dropping daemon frame for a foreign session");
            }
            false
        }
    })
}

/// Settle an announcement once its upsert ran: keep the session bound to this
/// connection only if the row is now this machine's, otherwise release the
/// binding.
pub async fn claim_announced(
    owners: &mut SessionOwners,
    pool: &sqlx::PgPool,
    bus: &crate::bus::Bus,
    conn_id: Uuid,
    local_id: &str,
) -> bool {
    if matches!(owners.resolve(pool, local_id).await, Ok(Ownership::Mine)) {
        bus.bind_session_conn(local_id, conn_id);
        true
    } else {
        bus.unbind_session_conn(local_id, conn_id);
        false
    }
}

#[cfg(test)]
mod tests {
    use cctui_proto::adapter::{AdapterEvent, SessionMeta};
    use cctui_proto::ws::DaemonFrameUp;
    use serde_json::json;
    use uuid::Uuid;

    use super::{SessionOwners, admit, announced, claim_announced};
    use crate::routes::daemon::test_support::{drop_machines, seed_machine, seed_owned_session};

    async fn grant(pool: &sqlx::PgPool, root: &str, parent: &str, child: &str) {
        sqlx::query(
            "INSERT INTO spawn_tree_grants (root_id, parent_id, child_id, budget_usd) \
             VALUES ($1, $2, $3, 0)",
        )
        .bind(root)
        .bind(parent)
        .bind(child)
        .execute(pool)
        .await
        .expect("seed grant");
    }

    #[tokio::test]
    async fn a_bound_worker_connection_owns_only_its_own_session_tree() {
        let name = "a_bound_worker_connection_owns_only_its_own_session_tree";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "dispatch").await;
        let own = seed_owned_session(&pool, uid, mid).await;
        let child = seed_owned_session(&pool, uid, mid).await;
        let sibling = seed_owned_session(&pool, uid, mid).await;
        let unborn_child = Uuid::new_v4().to_string();
        grant(&pool, &own, &own, &child).await;
        grant(&pool, &own, &child, &unborn_child).await;

        let mut worker = SessionOwners::new(mid, uid).bound_to(Some(own.clone()));
        assert!(admit(&mut worker, &pool, &own).await, "its own session");
        assert!(admit(&mut worker, &pool, &child).await, "a session it spawned");
        assert!(admit(&mut worker, &pool, &unborn_child).await, "a descendant not yet upserted");
        assert!(
            !admit(&mut worker, &pool, &sibling).await,
            "another dispatched session of the same user on the shared machine"
        );
        assert!(!admit(&mut worker, &pool, &Uuid::new_v4().to_string()).await);
        assert!(worker.reaches(&pool, &child).await);
        assert!(!worker.reaches(&pool, &sibling).await);

        let bus =
            cctui_server_kernel::bus::Bus::new(Box::new(cctui_server_kernel::bus::NoopTransport));
        let conn = Uuid::new_v4();
        assert!(!claim_announced(&mut worker, &pool, &bus, conn, &sibling).await);
        assert!(claim_announced(&mut worker, &pool, &bus, conn, &own).await);

        let mut daemon = SessionOwners::new(mid, uid);
        assert!(admit(&mut daemon, &pool, &sibling).await, "an unbound key keeps machine scope");
        assert!(daemon.reaches(&pool, &sibling).await);

        sqlx::query("DELETE FROM spawn_tree_grants WHERE root_id = $1")
            .bind(&own)
            .execute(&pool)
            .await
            .ok();
        drop_machines(&pool, &[own, child, sibling], &[(uid, mid)]).await;
    }

    fn started(local_id: &str, parent: Option<&str>, extra: serde_json::Value) -> DaemonFrameUp {
        DaemonFrameUp::Event {
            adapter_id: "codex".into(),
            event: AdapterEvent::SessionStarted {
                local_id: local_id.into(),
                meta: SessionMeta {
                    working_dir: None,
                    parent_local_id: parent.map(Into::into),
                    extra,
                },
            },
        }
    }

    async fn admit_announced(
        owners: &mut SessionOwners,
        pool: &sqlx::PgPool,
        f: DaemonFrameUp,
    ) -> bool {
        let (local_id, anchors) = announced(&f).expect("a session start");
        owners.adopt(pool, local_id, &anchors).await;
        admit(owners, pool, local_id).await
    }

    #[tokio::test]
    async fn a_bound_worker_adopts_native_ids_announced_under_its_tree() {
        let name = "a_bound_worker_adopts_native_ids_announced_under_its_tree";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "dispatch").await;
        let own = seed_owned_session(&pool, uid, mid).await;
        let sibling = seed_owned_session(&pool, uid, mid).await;
        let spawn_key = Uuid::new_v4().to_string();
        grant(&pool, &own, &own, &spawn_key).await;
        let mut worker = SessionOwners::new(mid, uid).bound_to(Some(own.clone()));

        let thread = Uuid::new_v4().to_string();
        let child = started(&thread, None, json!({ "spawn_key": spawn_key }));
        assert!(admit_announced(&mut worker, &pool, child).await, "a codex child's own thread id");
        assert!(worker.reaches(&pool, &thread).await, "its later frames and routes");

        let exec = Uuid::new_v4().to_string();
        let exec_thread = started(&exec, None, json!({ "dispatch_session": own }));
        assert!(
            admit_announced(&mut worker, &pool, exec_thread).await,
            "the dispatch's exec thread"
        );

        let nested = Uuid::new_v4().to_string();
        assert!(
            admit_announced(&mut worker, &pool, started(&nested, Some(&thread), json!({}))).await
        );

        let hijack = started(&sibling, None, json!({ "spawn_key": spawn_key }));
        assert!(
            !admit_announced(&mut worker, &pool, hijack).await,
            "a sibling's registered session"
        );
        let stray = started(&Uuid::new_v4().to_string(), None, json!({}));
        assert!(!admit_announced(&mut worker, &pool, stray).await, "no anchor");
        let outside = started(&Uuid::new_v4().to_string(), None, json!({ "spawn_key": sibling }));
        assert!(!admit_announced(&mut worker, &pool, outside).await, "an anchor outside its tree");

        let daemon = SessionOwners::new(mid, uid);
        let free = Uuid::new_v4().to_string();
        assert!(!daemon.adopt(&pool, &free, &[&own]).await, "an unbound key keeps machine scope");

        sqlx::query("DELETE FROM spawn_tree_grants WHERE root_id = $1")
            .bind(&own)
            .execute(&pool)
            .await
            .ok();
        drop_machines(&pool, &[own, sibling], &[(uid, mid)]).await;
    }
}
