//! Audit events for changes that steer which account a session runs on.
//!
//! Written on the transaction that makes the change, so a change never commits
//! without its record and a failed record rolls the change back.

use cctui_server_kernel::events::{self, Actor, Event};
use serde_json::Value;
use uuid::Uuid;

pub const POOL_CREATED: &str = "account_pool.created";
pub const POOL_UPDATED: &str = "account_pool.updated";
pub const POOL_DELETED: &str = "account_pool.deleted";
pub const REDIRECT_SET: &str = "account_redirect.set";
pub const REDIRECT_DELETED: &str = "account_redirect.deleted";
pub const PROVIDER_MOVED: &str = "account.provider_moved";

/// Insert a `kind` event owned by `owner` on `tx`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "record", kind = %kind, owner = %owner))]
pub async fn record(
    pool: &sqlx::PgPool,
    tx: &mut sqlx::PgConnection,
    kind: &str,
    actor: &Actor,
    owner: Uuid,
    detail: Value,
) -> Result<(), sqlx::Error> {
    let event = Event::new(kind, actor.clone()).user(owner).detail(detail);
    events::insert(pool, tx, event).await.map(|_| ())
}
