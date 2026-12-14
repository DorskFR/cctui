//! A key is always a subset of the credential that issued it. [`Grant`] is the
//! only input [`crate::auth::register_key`] accepts.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use sqlx::PgExecutor;
use uuid::Uuid;

use crate::auth::{AuthContext, KeyKind, Scope, credential_ceiling, worker_key_scopes};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    scopes: BTreeSet<Scope>,
    expires_at: Option<DateTime<Utc>>,
}

/// The earlier of two expiries, where `None` never expires.
fn earliest(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, None) => a,
        (None, b) => b,
    }
}

impl Grant {
    /// A key the caller's credential issues for `owner`, whose ceiling is
    /// `ceiling`.
    ///
    /// Scopes: requested ∩ ceiling ∩ issuer; an admin issuing for another
    /// owner is held to that owner's ceiling only. Expiry: the requested one,
    /// never the issuer's: a key outlives the sign-in that created it.
    #[must_use]
    pub fn delegated(
        issuer: &LockedCaller,
        owner: Uuid,
        ceiling: &BTreeSet<Scope>,
        requested: impl IntoIterator<Item = Scope>,
        expires_at: Option<DateTime<Utc>>,
    ) -> Self {
        let for_another = issuer.person && issuer.is_admin() && issuer.user_id != owner;
        let scopes = requested
            .into_iter()
            .filter(|s| ceiling.contains(s) && (for_another || issuer.has(*s)))
            .collect();
        Self { scopes, expires_at }
    }

    /// The env admin tokens seeded at startup.
    pub(crate) fn bootstrap_admin() -> Self {
        Self { scopes: Scope::all().into_iter().collect(), expires_at: None }
    }

    /// A user's primary key, on creation or rotation by an admin.
    #[must_use]
    pub const fn primary(ceiling: BTreeSet<Scope>) -> Self {
        Self { scopes: ceiling, expires_at: None }
    }

    /// The session key an interactive browser sign-in opens.
    #[must_use]
    pub const fn browser_login(ceiling: BTreeSet<Scope>, expires_at: DateTime<Utc>) -> Self {
        Self { scopes: ceiling, expires_at: Some(expires_at) }
    }

    /// The key a device login receives: what its approver authorized, within
    /// the owner's current ceiling.
    #[must_use]
    pub fn device_login(
        approver: &LockedCaller,
        ceiling: &BTreeSet<Scope>,
        expires_at: DateTime<Utc>,
    ) -> Self {
        Self {
            scopes: approver.scopes.intersection(ceiling).copied().collect(),
            expires_at: Some(expires_at),
        }
    }

    /// A permanent machine key for the enroller's own account, delegated by a
    /// person's credential holding `enroll`.
    #[must_use]
    pub fn machine_enrollment(enroller: &LockedCaller, ceiling: BTreeSet<Scope>) -> Option<Self> {
        let ceiling = credential_ceiling(&KeyKind::Machine, ceiling);
        let owner = enroller.user_id;
        (enroller.person && enroller.has(Scope::Enroll))
            .then(|| Self::delegated(enroller, owner, &ceiling, ceiling.iter().copied(), None))
    }

    /// A permanent dispatcher key for the enroller's own account, delegated by
    /// a person's credential holding `enroll`.
    #[must_use]
    pub fn dispatcher_enrollment(
        enroller: &LockedCaller,
        ceiling: &BTreeSet<Scope>,
    ) -> Option<Self> {
        let kind = Enrollee::Dispatcher.kind_set(ceiling);
        let owner = enroller.user_id;
        (enroller.person && enroller.has(Scope::Enroll))
            .then(|| Self::delegated(enroller, owner, ceiling, kind.iter().copied(), None))
    }

    /// A machine's replacement key, rotated by an admin.
    #[must_use]
    pub fn machine_rotation(ceiling: BTreeSet<Scope>, expires_at: Option<DateTime<Utc>>) -> Self {
        Self { scopes: credential_ceiling(&KeyKind::Machine, ceiling), expires_at }
    }

    /// A plugin backend's host token: `read`, the one scope its proxy route asks
    /// for, if the owner holds it.
    #[must_use]
    pub fn plugin_host(ceiling: &BTreeSet<Scope>) -> Self {
        Self {
            scopes: ceiling.intersection(&[Scope::Read].into()).copied().collect(),
            expires_at: None,
        }
    }

    /// A dispatched worker's session-bound key.
    #[must_use]
    pub fn ephemeral_dispatch(
        requester: &DispatchIssuer,
        runner_expires_at: Option<DateTime<Utc>>,
        ceiling: &BTreeSet<Scope>,
        deadline: DateTime<Utc>,
    ) -> Self {
        let expires_at =
            earliest(earliest(Some(deadline), requester.expires_at), runner_expires_at);
        let held = ceiling.intersection(&requester.scopes).copied().collect();
        Self { scopes: worker_key_scopes(&held), expires_at }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn fixture(
        scopes: impl IntoIterator<Item = Scope>,
        expires_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self { scopes: scopes.into_iter().collect(), expires_at }
    }

    #[must_use]
    pub const fn scopes(&self) -> &BTreeSet<Scope> {
        &self.scopes
    }

    #[must_use]
    pub const fn expires_at(&self) -> Option<DateTime<Utc>> {
        self.expires_at
    }
}

/// The `auth_keys.kind` of a passkey sign-in's session key.
pub const PASSKEY_SESSION_KIND: &str = "passkey";
/// The `auth_keys.kind` of a Cloudflare Access browser session.
pub const CF_ACCESS_SESSION_KIND: &str = "cf-access";
/// The `auth_keys.kind` of a device login's key.
pub const DEVICE_LOGIN_KIND: &str = "device";
/// The `auth_keys.kind` of an environment admin token, the root credential.
pub const ENV_ADMIN_KIND: &str = "admin";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enrollee {
    Machine,
    Dispatcher,
}

impl Enrollee {
    /// The scopes a key of this kind may hold, within `ceiling`.
    #[must_use]
    pub fn kind_set(self, ceiling: &BTreeSet<Scope>) -> BTreeSet<Scope> {
        match self {
            Self::Machine => credential_ceiling(&KeyKind::Machine, ceiling.clone()),
            Self::Dispatcher => ceiling
                .iter()
                .copied()
                .filter(|s| matches!(s, Scope::Read | Scope::Spawn | Scope::Dispatch))
                .collect(),
        }
    }
}

/// Proof that a person's credential holds its own account's whole ceiling.
///
/// Creating a user, rotating a primary key, registering a passkey, changing
/// one's own ceiling, raising a ceiling and re-enabling a user need it.
#[derive(Debug)]
pub struct Provisioner(());

impl Provisioner {
    /// Check `caller`, narrowed and locked by [`lock_caller`], against the
    /// ceiling of its own account.
    #[allow(clippy::unused_async)]
    pub async fn verify(
        _conn: &mut sqlx::PgConnection,
        caller: &LockedCaller,
        ceiling: &BTreeSet<Scope>,
    ) -> Result<Option<Self>, sqlx::Error> {
        Ok((caller.person && ceiling.is_subset(&caller.scopes)).then_some(Self(())))
    }
}

/// `auth_keys` rows a person holds: never a machine's, dispatcher's, worker's
/// or plugin's, including plugin tokens backfilled as `user` rows.
macro_rules! person_key {
    () => {
        "(k.kind IN ('user', 'admin', 'passkey', 'device', 'cf-access') \
         AND k.machine_id IS NULL AND k.dispatcher_id IS NULL \
         AND COALESCE(k.label, '') NOT LIKE 'plugin:%')"
    };
}

/// Whether the credential hashing to `hash` is a person's, classified as
/// [`lock_caller`] does but without locking.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "is_person_credential", user_id = %user_id))]
pub async fn is_person_credential(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    hash: &str,
) -> Result<bool, sqlx::Error> {
    let keyed: Option<bool> = sqlx::query_scalar(concat!(
        "SELECT ",
        person_key!(),
        " FROM auth_keys k WHERE k.key_hash = $1 AND k.user_id = $2"
    ))
    .bind(hash)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(person) = keyed {
        return Ok(person);
    }
    Ok(matches!(legacy_kind(conn, user_id, hash, false).await?, Some((KeyKind::Human, ..))))
}

/// Write the legacy `user_tokens` row beside a person's token.
///
/// The token listing, rename and revoke paths still read it. Call it in the
/// transaction that registers `key` with `grant`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "mirror_user_token", user_id = %key.user_id))]
pub async fn mirror_user_token(
    exec: impl PgExecutor<'_>,
    key: &crate::auth::NewKey<'_>,
    grant: &Grant,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO user_tokens (user_id, token_hash, label, token_preview, expires_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(key.user_id)
    .bind(key.key_hash)
    .bind(key.label)
    .bind(key.key_preview)
    .bind(grant.expires_at())
    .execute(exec)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ManagedKey {
    pub id: Uuid,
    pub user_id: Uuid,
    /// Its grant ∩ its owner's ceiling.
    pub scopes: BTreeSet<Scope>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// A caller re-read and locked inside the current transaction: the only issuer
/// a `Grant` accepts. Only the kernel's locking functions build one.
#[derive(Debug, Clone)]
pub struct LockedCaller {
    ctx: AuthContext,
    person: bool,
}

impl std::ops::Deref for LockedCaller {
    type Target = AuthContext;

    fn deref(&self) -> &AuthContext {
        &self.ctx
    }
}

impl LockedCaller {
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn fixture(ctx: AuthContext) -> Self {
        let person = ctx.machine_id.is_none();
        Self { ctx, person }
    }

    /// A person's credential: never a machine's, dispatcher's, worker's or
    /// plugin's, whatever scopes it holds.
    #[must_use]
    pub const fn is_person(&self) -> bool {
        self.person
    }
}

/// The server dispatching for a user with no credential of its own (inbox
/// presets). Only [`Grant::ephemeral_dispatch`] accepts it.
#[derive(Debug, Clone)]
pub struct ServerIssuer(AuthContext);

impl ServerIssuer {
    /// `acting`'s scopes within its user's current ceiling, none once that user
    /// is revoked or disabled; the user's row locked until `conn`'s transaction ends.
    #[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "ServerIssuer::lock", user_id = %acting.user_id))]
    pub async fn lock(
        conn: &mut sqlx::PgConnection,
        acting: &AuthContext,
    ) -> Result<Self, sqlx::Error> {
        let live: Option<bool> = sqlx::query_scalar(
            "SELECT revoked_at IS NULL AND disabled_at IS NULL FROM users WHERE id = $1 FOR UPDATE",
        )
        .bind(acting.user_id)
        .fetch_optional(&mut *conn)
        .await?;
        let ceiling = if live == Some(true) {
            crate::store::acls::user_ceiling(&mut *conn, acting.user_id).await?
        } else {
            std::collections::BTreeSet::new()
        };
        Ok(Self(AuthContext {
            scopes: acting.scopes.intersection(&ceiling).copied().collect(),
            ..acting.clone()
        }))
    }
}

/// Who mints a dispatched worker's key.
#[derive(Debug, Clone)]
pub enum DispatchIssuer {
    Caller(LockedCaller),
    Server(ServerIssuer),
}

impl std::ops::Deref for DispatchIssuer {
    type Target = AuthContext;

    fn deref(&self) -> &AuthContext {
        match self {
            Self::Caller(caller) => &caller.ctx,
            Self::Server(ServerIssuer(ctx)) => ctx,
        }
    }
}

/// The key that approved a device login; `None` once it or its owner no longer
/// authenticates.
///
/// Share-locked after its owner's row until `conn`'s transaction ends, it holds
/// what it `authorized` that it still holds.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "lock_approver", user_id = %user_id, key_id = %key_id))]
pub async fn lock_approver(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    key_id: Uuid,
    authorized: &BTreeSet<Scope>,
) -> Result<Option<LockedCaller>, sqlx::Error> {
    let owner_live: Option<bool> = sqlx::query_scalar(
        "SELECT revoked_at IS NULL AND disabled_at IS NULL FROM users WHERE id = $1 FOR SHARE",
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    if owner_live != Some(true) {
        return Ok(None);
    }
    let live: Option<(Option<Uuid>, Option<DateTime<Utc>>, bool)> = sqlx::query_as(concat!(
        "SELECT k.machine_id, k.expires_at, ",
        person_key!(),
        " FROM auth_keys k WHERE k.id = $1 AND k.user_id = $2 AND k.revoked_at IS NULL \
             AND (k.expires_at IS NULL OR k.expires_at > now()) FOR SHARE"
    ))
    .bind(key_id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((machine_id, expires_at, person)) = live else { return Ok(None) };
    let held = crate::store::acls::key_grant(&mut *conn, key_id).await?;
    let ctx = AuthContext {
        user_id,
        key_id,
        machine_id,
        scopes: authorized.intersection(&held).copied().collect(),
        expires_at,
    };
    Ok(Some(LockedCaller { ctx, person }))
}

#[derive(Debug, Clone)]
pub enum Locked {
    /// The caller's credential, or its owner, was revoked or expired since it authenticated.
    CallerGone,
    Missing,
    /// `caller` is the authenticated context narrowed to its credential's current grant.
    Target {
        target: ManagedKey,
        caller: LockedCaller,
    },
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: Uuid,
    user_id: Uuid,
    expires_at: Option<DateTime<Utc>>,
    revoked: bool,
    live: bool,
    person: bool,
}

struct Standing {
    scopes: BTreeSet<Scope>,
    expires_at: Option<DateTime<Utc>>,
    person: bool,
}

impl ManagedKey {
    #[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "ManagedKey::lock", user_id = %user_id, key_id = %key_id))]
    pub async fn lock(
        conn: &mut sqlx::PgConnection,
        caller: &AuthContext,
        credential_hash: &str,
        user_id: Uuid,
        key_id: Uuid,
    ) -> Result<Locked, sqlx::Error> {
        let (caller, rows) = lock_rows(conn, caller, credential_hash, user_id, &[key_id]).await?;
        let Some(caller) = caller else { return Ok(Locked::CallerGone) };
        let Some(row) =
            rows.into_iter().find(|r| r.id == key_id && r.user_id == user_id && !r.revoked)
        else {
            return Ok(Locked::Missing);
        };
        let grant = crate::store::acls::key_grant(&mut *conn, key_id).await?;
        let ceiling = crate::store::acls::user_ceiling(&mut *conn, user_id).await?;
        let scopes = grant.intersection(&ceiling).copied().collect();
        let target = Self { id: key_id, user_id, scopes, expires_at: row.expires_at };
        Ok(Locked::Target { target, caller })
    }

    /// [`Self::lock`] for every unrevoked key of `key_ids` owned by `user_id`;
    /// `None` once the caller no longer authenticates.
    #[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "ManagedKey::lock_all", user_id = %user_id))]
    pub async fn lock_all(
        conn: &mut sqlx::PgConnection,
        caller: &AuthContext,
        credential_hash: &str,
        user_id: Uuid,
        key_ids: &[Uuid],
    ) -> Result<Option<(LockedCaller, Vec<Self>)>, sqlx::Error> {
        let (caller, rows) = lock_rows(conn, caller, credential_hash, user_id, key_ids).await?;
        let Some(caller) = caller else { return Ok(None) };
        let ceiling = crate::store::acls::user_ceiling(&mut *conn, user_id).await?;
        let mut keys = Vec::new();
        for row in rows {
            if !key_ids.contains(&row.id) || row.user_id != user_id || row.revoked {
                continue;
            }
            let grant = crate::store::acls::key_grant(&mut *conn, row.id).await?;
            let scopes = grant.intersection(&ceiling).copied().collect();
            keys.push(Self { id: row.id, user_id, scopes, expires_at: row.expires_at });
        }
        Ok(Some((caller, keys)))
    }

    /// One of `user_id`'s tokens by its `user_tokens` id, revoked or not: its
    /// `auth_keys` grant, or what its legacy row holds when it has none.
    #[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "ManagedKey::lock_token", user_id = %user_id, token_id = %token_id))]
    pub async fn lock_token(
        conn: &mut sqlx::PgConnection,
        caller: &AuthContext,
        credential_hash: &str,
        user_id: Uuid,
        token_id: Uuid,
    ) -> Result<Locked, sqlx::Error> {
        let hash: Option<String> =
            sqlx::query_scalar("SELECT token_hash FROM user_tokens WHERE id = $1 AND user_id = $2")
                .bind(token_id)
                .bind(user_id)
                .fetch_optional(&mut *conn)
                .await?;
        let Some(hash) = hash else { return Ok(Locked::Missing) };
        let key_id: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1 AND user_id = $2")
                .bind(&hash)
                .bind(user_id)
                .fetch_optional(&mut *conn)
                .await?;
        let (caller, rows) =
            lock_rows(conn, caller, credential_hash, user_id, key_id.as_slice()).await?;
        let Some(caller) = caller else { return Ok(Locked::CallerGone) };
        let ceiling = crate::store::acls::user_ceiling(&mut *conn, user_id).await?;
        let keyed = key_id.and_then(|id| rows.into_iter().find(|r| r.id == id));
        let target = if let Some(row) = keyed {
            let grant = crate::store::acls::key_grant(&mut *conn, row.id).await?;
            let scopes = grant.intersection(&ceiling).copied().collect();
            Self { id: row.id, user_id, scopes, expires_at: row.expires_at }
        } else {
            let legacy: Option<(Option<String>, Option<DateTime<Utc>>)> = sqlx::query_as(
                "SELECT label, expires_at FROM user_tokens \
                 WHERE id = $1 AND user_id = $2 FOR UPDATE",
            )
            .bind(token_id)
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?;
            let Some((label, expires_at)) = legacy else { return Ok(Locked::Missing) };
            let kind = crate::auth::plugin_of_label(label.as_deref())
                .map_or(KeyKind::Human, |id| KeyKind::Plugin(id.to_owned()));
            Self { id: token_id, user_id, scopes: legacy_scopes(&kind, ceiling), expires_at }
        };
        Ok(Locked::Target { target, caller })
    }
}

/// The caller acting on `owner`'s keys, narrowed to its credential's current
/// grant, or `None` once that credential, or its owner, no longer authenticates.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "lock_caller", user_id = %owner))]
pub async fn lock_caller(
    conn: &mut sqlx::PgConnection,
    caller: &AuthContext,
    credential_hash: &str,
    owner: Uuid,
) -> Result<Option<LockedCaller>, sqlx::Error> {
    Ok(lock_rows(conn, caller, credential_hash, owner, &[]).await?.0)
}

/// Lock the caller's and the owner's `users` rows, then the caller's and the
/// target's `auth_keys` rows by id, until `conn`'s transaction ends; this order
/// is shared with every ceiling change. `credential_hash` is the presented
/// secret's: legacy credentials carry no `auth_keys` id.
async fn lock_rows(
    conn: &mut sqlx::PgConnection,
    caller: &AuthContext,
    credential_hash: &str,
    owner: Uuid,
    targets: &[Uuid],
) -> Result<(Option<LockedCaller>, Vec<KeyRow>), sqlx::Error> {
    let users: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, revoked_at IS NULL AND disabled_at IS NULL FROM users \
         WHERE id = ANY($1) ORDER BY id FOR UPDATE",
    )
    .bind([caller.user_id, owner].as_slice())
    .fetch_all(&mut *conn)
    .await?;
    let caller_user_live = users.iter().any(|&(id, live)| id == caller.user_id && live);
    let caller_key: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
            .bind(credential_hash)
            .fetch_optional(&mut *conn)
            .await?;
    let ids: Vec<Uuid> = targets.iter().copied().chain(caller_key).collect();
    let rows: Vec<KeyRow> = sqlx::query_as(concat!(
        "SELECT k.id, k.user_id, k.expires_at, k.revoked_at IS NOT NULL AS revoked, \
         k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > now()) \
         AND u.revoked_at IS NULL AND u.disabled_at IS NULL AS live, ",
        person_key!(),
        " AS person FROM auth_keys k JOIN users u ON u.id = k.user_id \
         WHERE k.id = ANY($1) ORDER BY k.id FOR UPDATE OF k"
    ))
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;

    let standing = if !caller_user_live {
        None
    } else if let Some(id) = caller_key {
        let presented = caller.key_id == id || caller.key_id.is_nil();
        match rows.iter().find(|r| r.id == id) {
            Some(row) if presented && row.live && row.user_id == caller.user_id => {
                let grant = crate::store::acls::key_grant(&mut *conn, id).await?;
                let ceiling = crate::store::acls::user_ceiling(&mut *conn, caller.user_id).await?;
                let scopes = grant.intersection(&ceiling).copied().collect();
                Some(Standing { scopes, expires_at: row.expires_at, person: row.person })
            }
            _ => None,
        }
    } else {
        legacy_standing(conn, caller.user_id, credential_hash).await?
    };
    let caller = standing.map(|standing| LockedCaller {
        ctx: AuthContext {
            key_id: caller_key.unwrap_or(caller.key_id),
            scopes: caller.scopes.intersection(&standing.scopes).copied().collect(),
            expires_at: earliest(caller.expires_at, standing.expires_at),
            ..caller.clone()
        },
        person: standing.person && caller.machine_id.is_none(),
    });
    Ok((caller, rows))
}

type Legacy = (KeyKind, bool, Option<DateTime<Utc>>);

/// A credential that predates `auth_keys`, classified as authentication does:
/// machine key, then the user's primary hash, then a user token (a plugin's
/// when its label names one). Returns its kind, whether it is live, and its
/// expiry; `lock` share-locks the row read.
async fn legacy_kind(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    hash: &str,
    lock: bool,
) -> Result<Option<Legacy>, sqlx::Error> {
    macro_rules! machine {
        () => {
            "SELECT revoked_at IS NULL FROM machines \
             WHERE key_hash = $1 AND user_id = $2 AND kind <> 'dispatch'"
        };
    }
    macro_rules! token {
        () => {
            "SELECT revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now()), \
             label, expires_at FROM user_tokens WHERE token_hash = $1 AND user_id = $2"
        };
    }
    let (machine, token) = if lock {
        (concat!(machine!(), " FOR SHARE"), concat!(token!(), " FOR SHARE"))
    } else {
        (machine!(), token!())
    };
    let machine: Option<bool> =
        sqlx::query_scalar(machine).bind(hash).bind(user_id).fetch_optional(&mut *conn).await?;
    if let Some(live) = machine {
        return Ok(Some((KeyKind::Machine, live, None)));
    }
    let primary: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND key_hash = $2)")
            .bind(user_id)
            .bind(hash)
            .fetch_one(&mut *conn)
            .await?;
    if primary {
        return Ok(Some((KeyKind::Human, true, None)));
    }
    let token: Option<(bool, Option<String>, Option<DateTime<Utc>>)> =
        sqlx::query_as(token).bind(hash).bind(user_id).fetch_optional(&mut *conn).await?;
    Ok(token.map(|(live, label, expires_at)| {
        let kind = crate::auth::plugin_of_label(label.as_deref())
            .map_or(KeyKind::Human, |id| KeyKind::Plugin(id.to_owned()));
        (kind, live, expires_at)
    }))
}

fn legacy_scopes(kind: &KeyKind, ceiling: BTreeSet<Scope>) -> BTreeSet<Scope> {
    match kind {
        KeyKind::Plugin(_) => worker_key_scopes(&ceiling),
        kind => credential_ceiling(kind, ceiling),
    }
}

async fn legacy_standing(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    hash: &str,
) -> Result<Option<Standing>, sqlx::Error> {
    let Some((kind, true, expires_at)) = legacy_kind(conn, user_id, hash, true).await? else {
        return Ok(None);
    };
    let ceiling = crate::store::acls::user_ceiling(&mut *conn, user_id).await?;
    let scopes = legacy_scopes(&kind, ceiling);
    Ok(Some(Standing { scopes, expires_at, person: kind.is_human() }))
}

/// Create a user whose primary key's secret hashes to `key_hash`. The key's
/// `auth_keys` row is registered beside it, in the same transaction.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "insert_user", user_id = %id))]
pub async fn insert_user(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    name: &str,
    key_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(name)
        .bind(key_hash)
        .execute(conn)
        .await
        .map(drop)
}

/// Point a user's primary key at `key_hash`, in the transaction that retires
/// the old one and registers the new `auth_keys` row.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "set_primary_hash", user_id = %user_id))]
pub async fn set_primary_hash(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    key_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE users SET key_hash = $1 WHERE id = $2")
        .bind(key_hash)
        .bind(user_id)
        .execute(conn)
        .await
        .map(drop)
}

/// Point a machine's row at its rotated key, in the transaction that registers
/// the new `auth_keys` row.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "set_machine_hash", machine_id = %machine_id))]
pub async fn set_machine_hash(
    conn: &mut sqlx::PgConnection,
    machine_id: Uuid,
    key_hash: &str,
    key_preview: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE machines SET key_hash = $1, key_preview = $2 WHERE id = $3")
        .bind(key_hash)
        .bind(key_preview)
        .bind(machine_id)
        .execute(conn)
        .await
        .map(drop)
}

/// Retire `hash` from the rows auth falls back on when it has no `auth_keys`
/// row: `user_tokens`, `machines` and `users.key_hash`. Returns how many rows
/// stopped being usable.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "retire_legacy_hash"))]
pub(crate) async fn retire_legacy_hash(
    conn: &mut sqlx::PgConnection,
    hash: &str,
) -> Result<u64, sqlx::Error> {
    let mut rows = 0;
    for (table, sql) in [
        (
            "user_tokens",
            "UPDATE user_tokens SET revoked_at = now() \
             WHERE token_hash = $1 AND revoked_at IS NULL",
        ),
        (
            "machines",
            "UPDATE machines SET revoked_at = now() WHERE key_hash = $1 AND revoked_at IS NULL",
        ),
        // `users.key_hash` is NOT NULL: rotate it to a value no sha256 can equal.
        (
            "users",
            "UPDATE users SET key_hash = 'revoked-' || gen_random_uuid()::text WHERE key_hash = $1",
        ),
    ] {
        rows += sqlx::query(sql)
            .bind(hash)
            .execute(&mut *conn)
            .await
            .inspect_err(|e| tracing::error!(table, error = %e, "retiring a key failed"))?
            .rows_affected();
    }
    Ok(rows)
}

#[derive(Debug, sqlx::FromRow)]
pub struct MachineKey {
    pub id: Uuid,
    pub key_hash: String,
    pub expires_at: Option<DateTime<Utc>>,
    /// Not yet expired.
    pub live: bool,
}

#[derive(Debug)]
pub struct LockedMachine {
    pub owner: Uuid,
    pub name: String,
    pub kind: String,
    pub key_hash: String,
    pub revoked: bool,
    pub deleted: bool,
    /// Its unrevoked `auth_keys` rows.
    pub keys: Vec<MachineKey>,
    /// It has `auth_keys` rows, revoked or not: false only for a machine
    /// enrolled before them.
    pub keyed: bool,
}

/// Lock a machine's owner, then its unrevoked `auth_keys` rows by id, then its
/// own row, until `conn`'s transaction ends: the users → `auth_keys` → others
/// order every key transaction takes.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "lock_machine", machine_id = %machine_id))]
pub async fn lock_machine(
    conn: &mut sqlx::PgConnection,
    machine_id: Uuid,
) -> Result<Option<LockedMachine>, sqlx::Error> {
    let owner: Option<Uuid> = sqlx::query_scalar("SELECT user_id FROM machines WHERE id = $1")
        .bind(machine_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(owner) = owner else { return Ok(None) };
    sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(owner)
        .execute(&mut *conn)
        .await?;
    let keys: Vec<MachineKey> = sqlx::query_as(
        "SELECT id, key_hash, expires_at, (expires_at IS NULL OR expires_at > now()) AS live \
         FROM auth_keys WHERE machine_id = $1 AND revoked_at IS NULL ORDER BY id FOR UPDATE",
    )
    .bind(machine_id)
    .fetch_all(&mut *conn)
    .await?;
    let keyed: bool = !keys.is_empty()
        || sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM auth_keys WHERE machine_id = $1)")
            .bind(machine_id)
            .fetch_one(&mut *conn)
            .await?;
    let row: Option<(String, String, String, bool, bool)> = sqlx::query_as(
        "SELECT name, kind, key_hash, revoked_at IS NOT NULL, deleted_at IS NOT NULL \
         FROM machines WHERE id = $1 FOR UPDATE",
    )
    .bind(machine_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|(name, kind, key_hash, revoked, deleted)| LockedMachine {
        owner,
        name,
        kind,
        key_hash,
        revoked,
        deleted,
        keys,
        keyed,
    }))
}

/// Revoke a machine's live keys; returns their hashes.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "revoke_machine_keys", machine_id = %machine_id))]
pub async fn revoke_machine_keys(
    exec: impl PgExecutor<'_>,
    machine_id: Uuid,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE auth_keys SET revoked_at = now() \
         WHERE machine_id = $1 AND revoked_at IS NULL RETURNING key_hash",
    )
    .bind(machine_id)
    .fetch_all(exec)
    .await
}

/// Revoke a dispatcher's live keys; returns their hashes.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "revoke_dispatcher_keys", dispatcher_id = %dispatcher_id))]
pub async fn revoke_dispatcher_keys(
    exec: impl PgExecutor<'_>,
    dispatcher_id: Uuid,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE auth_keys SET revoked_at = now() \
         WHERE dispatcher_id = $1 AND revoked_at IS NULL RETURNING key_hash",
    )
    .bind(dispatcher_id)
    .fetch_all(exec)
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relabel {
    Done,
    Missing,
    /// The new label would turn a plugin's token into a person's, or back.
    CrossesPlugin,
}

/// The `user_tokens` id behind `id`: itself, or the token sharing the secret of
/// `user_id`'s `auth_keys` row `id`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "token_id_of", user_id = %user_id, id = %id))]
pub async fn token_id_of(
    exec: impl PgExecutor<'_>,
    user_id: Uuid,
    id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT t.id FROM user_tokens t WHERE t.user_id = $2 AND (t.id = $1 OR t.token_hash = \
         (SELECT key_hash FROM auth_keys WHERE id = $1 AND user_id = $2)) \
         ORDER BY t.id = $1 DESC LIMIT 1",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(exec)
    .await
}

/// Rename one of `user_id`'s tokens and its `auth_keys` row. A `plugin:` label
/// decides how a token authenticates, so a rename never adds or drops one.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "relabel_token", user_id = %user_id, token_id = %token_id))]
pub async fn relabel_token(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    token_id: Uuid,
    label: Option<&str>,
) -> Result<Relabel, sqlx::Error> {
    let current: Option<(Option<String>, String)> = sqlx::query_as(
        "SELECT label, token_hash FROM user_tokens WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(token_id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((current, hash)) = current else { return Ok(Relabel::Missing) };
    let keyed: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT label FROM auth_keys WHERE key_hash = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(&hash)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    let plugin = |label: Option<&str>| crate::auth::plugin_of_label(label).is_some();
    if std::iter::once(&current).chain(&keyed).any(|c| plugin(c.as_deref()) != plugin(label)) {
        return Ok(Relabel::CrossesPlugin);
    }
    sqlx::query("UPDATE user_tokens SET label = $1 WHERE id = $2")
        .bind(label)
        .bind(token_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("UPDATE auth_keys SET label = $1 WHERE key_hash = $2 AND user_id = $3")
        .bind(label)
        .bind(&hash)
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    Ok(Relabel::Done)
}

/// Hard-delete one of `user_id`'s tokens: its listing row and its `auth_keys`
/// row, so no legacy row is left for auth to fall back on.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "delete_token", user_id = %user_id, token_id = %token_id))]
pub async fn delete_token(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    token_id: Uuid,
    hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM user_tokens WHERE id = $1 AND user_id = $2")
        .bind(token_id)
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM auth_keys WHERE key_hash = $1 AND user_id = $2")
        .bind(hash)
        .bind(user_id)
        .execute(&mut *conn)
        .await
        .map(drop)
}

/// What [`retire_hash`] stopped.
#[derive(Debug, Default)]
pub struct Retired {
    pub rows: u64,
    /// Dispatchers whose key this was: their live sockets must be evicted.
    pub dispatchers: Vec<uuid::Uuid>,
    /// The key issued live worker keys, which authenticate only while it does.
    pub issued_workers: bool,
}

/// Retire `hash` everywhere auth reads it, inside `conn`'s transaction.
///
/// Locks the owners' `users` rows before any `auth_keys` row, the order every
/// key-management transaction takes.
///
/// Covers `auth_keys`, `user_tokens`, `machines`, `users.key_hash` and, for a
/// dispatcher's key, its `dispatchers` row. Every revoke path goes through
/// here: a mirror left live would keep the credential working.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "retire_hash"))]
pub async fn retire_hash(
    conn: &mut sqlx::PgConnection,
    hash: &str,
) -> Result<Retired, sqlx::Error> {
    let logged = |table: &'static str| move |e: &sqlx::Error| tracing::error!(table, error = %e, "retiring a key failed");
    sqlx::query(
        "SELECT id FROM users WHERE key_hash = $1 \
            OR id IN (SELECT user_id FROM auth_keys WHERE key_hash = $1 \
                      UNION SELECT user_id FROM user_tokens WHERE token_hash = $1 \
                      UNION SELECT user_id FROM machines WHERE key_hash = $1) \
         ORDER BY id FOR UPDATE",
    )
    .bind(hash)
    .execute(&mut *conn)
    .await
    .inspect_err(logged("users"))?;
    let revoked: Vec<(uuid::Uuid, Option<uuid::Uuid>)> = sqlx::query_as(
        "UPDATE auth_keys SET revoked_at = now() \
         WHERE key_hash = $1 AND revoked_at IS NULL RETURNING id, dispatcher_id",
    )
    .bind(hash)
    .fetch_all(&mut *conn)
    .await
    .inspect_err(logged("auth_keys"))?;
    let rows = revoked.len() as u64 + retire_legacy_hash(conn, hash).await?;
    let ids: Vec<uuid::Uuid> = revoked.iter().map(|(id, _)| *id).collect();
    let issued_workers = issued_live_workers(&mut *conn, &ids).await?;
    let owners: Vec<uuid::Uuid> = revoked.into_iter().filter_map(|(_, d)| d).collect();
    if owners.is_empty() {
        return Ok(Retired { rows, dispatchers: Vec::new(), issued_workers });
    }
    let dispatchers: Vec<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE dispatchers SET revoked_at = now() \
         WHERE id = ANY($1) AND revoked_at IS NULL RETURNING id",
    )
    .bind(&owners)
    .fetch_all(&mut *conn)
    .await
    .inspect_err(logged("dispatchers"))?;
    Ok(Retired { rows: rows + dispatchers.len() as u64, dispatchers: owners, issued_workers })
}

/// Whether `user_id` holds an environment admin token: that account and its
/// key are configured on the server, not retired through the API.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "is_env_admin_user", user_id = %user_id))]
pub async fn is_env_admin_user(
    exec: impl PgExecutor<'_>,
    user_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM auth_keys WHERE user_id = $1 AND kind = $2)")
        .bind(user_id)
        .bind(ENV_ADMIN_KIND)
        .fetch_one(exec)
        .await
}

/// Whether `key_id` is an environment admin token's row.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "is_env_admin_key", key_id = %key_id))]
pub async fn is_env_admin_key(
    exec: impl PgExecutor<'_>,
    key_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM auth_keys WHERE id = $1 AND kind = $2)")
        .bind(key_id)
        .bind(ENV_ADMIN_KIND)
        .fetch_one(exec)
        .await
}

/// Whether any of `key_ids` issued an unexpired worker key that is still live
/// or was revoked together with it; its cached principal outlives the issuer.
///
/// A worker ended by its issuer's revocation carries the issuer's own
/// `revoked_at` (one transaction), so the answer is the same before or after
/// the revoke.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "issued_live_workers"))]
pub async fn issued_live_workers(
    exec: impl PgExecutor<'_>,
    key_ids: &[Uuid],
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth_keys w JOIN auth_keys i ON i.id = w.issuer_key_id \
         WHERE i.id = ANY($1) \
         AND (w.revoked_at IS NULL OR w.revoked_at = i.revoked_at) \
         AND (w.expires_at IS NULL OR w.expires_at > now()))",
    )
    .bind(key_ids)
    .fetch_one(exec)
    .await
}

/// Whether `caller` may issue, edit or retire a credential of `owner` holding `scopes`.
///
/// A person's credential of that owner holding all of them, whatever either
/// expires; for another owner, a person's credential holding `admin`.
#[must_use]
pub fn may_issue(caller: &LockedCaller, owner: Uuid, scopes: &BTreeSet<Scope>) -> bool {
    caller.person
        && if caller.user_id == owner {
            scopes.is_subset(&caller.scopes)
        } else {
            caller.is_admin()
        }
}

/// Whether `caller` may revoke `target`: the key itself, or [`may_edit`].
#[must_use]
pub fn may_manage(caller: &LockedCaller, target: &ManagedKey) -> bool {
    caller.key_id == target.id || may_edit(caller, target)
}

#[must_use]
pub fn may_edit(caller: &LockedCaller, target: &ManagedKey) -> bool {
    may_issue(caller, target.user_id, &target.scopes)
}

/// Replace a key's scopes with `grant`'s. Its expiry is left alone.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "replace_key_scopes", key_id = %key_id))]
pub async fn replace_key_scopes(
    conn: &mut sqlx::PgConnection,
    key_id: Uuid,
    grant: &Grant,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM key_acls WHERE key_id = $1").bind(key_id).execute(&mut *conn).await?;
    crate::store::acls::grant_key(&mut *conn, key_id, grant.scopes.iter().copied()).await
}

/// Keep a live worker key alive at least until `until`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "extend_ephemeral_key"))]
pub async fn extend_ephemeral_key(
    exec: impl PgExecutor<'_>,
    key_hash: &str,
    until: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE auth_keys SET expires_at = GREATEST(expires_at, $2) \
         WHERE key_hash = $1 AND kind = 'ephemeral' \
         AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(key_hash)
    .bind(until)
    .execute(exec)
    .await?
    .rows_affected())
}

/// Give a live worker key `lifetime_secs` from now.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "rearm_ephemeral_key"))]
pub async fn rearm_ephemeral_key(
    exec: impl PgExecutor<'_>,
    key_hash: &str,
    lifetime_secs: f64,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE auth_keys SET expires_at = now() + make_interval(secs => $2) \
         WHERE key_hash = $1 AND kind = 'ephemeral' AND revoked_at IS NULL \
         AND expires_at > now()",
    )
    .bind(key_hash)
    .bind(lifetime_secs)
    .execute(exec)
    .await?
    .rows_affected())
}

/// Tie a worker key to the enrolled dispatcher running it: from then on it
/// authenticates only while that dispatcher does.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "bind_worker_key"))]
pub async fn bind_worker_key(
    exec: impl PgExecutor<'_>,
    key_id: Uuid,
    dispatcher_id: Uuid,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE auth_keys SET worker_dispatcher_id = $2 WHERE id = $1 AND kind = 'ephemeral'",
    )
    .bind(key_id)
    .bind(dispatcher_id)
    .execute(exec)
    .await?
    .rows_affected())
}

/// Tie a worker key to the key that minted it: from then on it authenticates
/// only while that key does.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "bind_worker_issuer"))]
pub async fn bind_worker_issuer(
    exec: impl PgExecutor<'_>,
    key_id: Uuid,
    issuer_key_id: Uuid,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("UPDATE auth_keys SET issuer_key_id = $2 WHERE id = $1 AND kind = 'ephemeral'")
        .bind(key_id)
        .bind(issuer_key_id)
        .execute(exec)
        .await?
        .rows_affected())
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;

    fn ctx(scopes: &[Scope], expires_at: Option<DateTime<Utc>>) -> LockedCaller {
        LockedCaller::fixture(AuthContext {
            user_id: Uuid::nil(),
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: scopes.iter().copied().collect(),
            expires_at,
        })
    }

    fn non_person(scopes: &[Scope]) -> LockedCaller {
        LockedCaller { person: false, ..ctx(scopes, None) }
    }

    fn set(scopes: &[Scope]) -> BTreeSet<Scope> {
        scopes.iter().copied().collect()
    }

    #[test]
    fn a_delegated_grant_is_the_request_within_issuer_and_ceiling() {
        let ceiling = set(&[Scope::Read, Scope::Spawn, Scope::Admin]);
        let reader = ctx(&[Scope::Read, Scope::Dispatch], None);
        let own = reader.user_id;
        let grant = Grant::delegated(&reader, own, &ceiling, Scope::all(), None);
        assert_eq!(grant.scopes(), &set(&[Scope::Read]));

        let admin = ctx(&[Scope::Admin], None);
        let other = Uuid::new_v4();
        let grant =
            Grant::delegated(&admin, other, &ceiling, [Scope::Spawn, Scope::Dispatch], None);
        assert_eq!(grant.scopes(), &set(&[Scope::Spawn]), "for another owner: the ceiling only");
        let grant = Grant::delegated(&admin, own, &ceiling, [Scope::Spawn, Scope::Admin], None);
        assert_eq!(grant.scopes(), &set(&[Scope::Admin]), "on its own account: capped by itself");
        let grant =
            Grant::delegated(&non_person(&[Scope::Admin]), other, &ceiling, [Scope::Spawn], None);
        assert!(grant.scopes().is_empty(), "only a person's admin credential takes the exception");
    }

    #[test]
    fn a_delegated_grant_outlives_its_issuer() {
        let now = Utc::now();
        let issuer = ctx(&[Scope::Read], Some(now + Duration::days(1)));
        let ceiling = set(&[Scope::Read]);
        let at = |req| Grant::delegated(&issuer, issuer.user_id, &ceiling, [Scope::Read], req);
        assert_eq!(at(None).expires_at(), None, "an omitted expiry is permanent");
        let later = Some(now + Duration::days(9));
        assert_eq!(at(later).expires_at(), later, "an explicit one is kept past the issuer's");
    }

    #[test]
    fn a_device_key_keeps_its_lifetime_past_its_approver() {
        let now = Utc::now();
        let thirty = now + Duration::days(30);
        let none = set(&[]);
        let lasting = ctx(&[], None);
        assert_eq!(Grant::device_login(&lasting, &none, thirty).expires_at(), Some(thirty));
        let brief = ctx(&[], Some(now + Duration::days(1)));
        assert_eq!(Grant::device_login(&brief, &none, thirty).expires_at(), Some(thirty));
    }

    #[test]
    fn a_device_key_holds_what_was_approved_within_the_current_ceiling() {
        let approver = ctx(&[Scope::Read, Scope::Spawn], None);
        let ceiling = set(&[Scope::Read, Scope::Enroll]);
        let grant = Grant::device_login(&approver, &ceiling, Utc::now());
        assert_eq!(grant.scopes(), &set(&[Scope::Read]));
    }

    #[test]
    fn enrollment_needs_a_person_holding_the_enroll_scope() {
        let ceiling = set(&[Scope::Read, Scope::Spawn, Scope::Admin, Scope::Enroll]);
        let reader = ctx(&[Scope::Read, Scope::Spawn], None);
        assert!(Grant::machine_enrollment(&reader, ceiling.clone()).is_none());
        assert!(Grant::dispatcher_enrollment(&reader, &ceiling).is_none());
        let machine = non_person(&[Scope::Read, Scope::Spawn, Scope::Enroll]);
        assert!(Grant::machine_enrollment(&machine, ceiling.clone()).is_none());
        assert!(Grant::dispatcher_enrollment(&machine, &ceiling).is_none());
        let enroller = ctx(&[Scope::Read, Scope::Spawn, Scope::Enroll], None);
        let machine = Grant::machine_enrollment(&enroller, ceiling.clone()).unwrap();
        assert!(!machine.scopes().contains(&Scope::Admin));
        let dispatcher = Grant::dispatcher_enrollment(&enroller, &ceiling).unwrap();
        assert_eq!(dispatcher.scopes(), &set(&[Scope::Read, Scope::Spawn]));
    }

    #[test]
    fn an_enrolled_key_holds_nothing_its_enroller_lacks() {
        let ceiling = set(&[Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Enroll]);
        let enroller = ctx(&[Scope::Read, Scope::Enroll], None);
        let machine = Grant::machine_enrollment(&enroller, ceiling.clone()).unwrap();
        assert!(machine.scopes().contains(&Scope::Read));
        assert!(machine.scopes().is_subset(&set(&[Scope::Read, Scope::Enroll])));
        let dispatcher = Grant::dispatcher_enrollment(&enroller, &ceiling).unwrap();
        assert_eq!(dispatcher.scopes(), &set(&[Scope::Read]));

        let admin = ctx(&[Scope::Admin, Scope::Enroll], None);
        let machine = Grant::machine_enrollment(&admin, ceiling.clone()).unwrap();
        let held = set(&[Scope::Enroll]);
        assert!(
            machine.scopes().is_subset(&held),
            "an admin enrolling on its own account is capped by itself"
        );
        let dispatcher = Grant::dispatcher_enrollment(&admin, &ceiling).unwrap();
        assert!(dispatcher.scopes().is_empty());
    }

    #[test]
    fn an_enrolled_key_outlives_its_enroller() {
        let soon = Some(Utc::now() + Duration::days(1));
        let ceiling = set(&[Scope::Read, Scope::Enroll, Scope::Admin]);
        for scopes in [&[Scope::Read, Scope::Enroll][..], &[Scope::Admin, Scope::Enroll]] {
            let enroller = ctx(scopes, soon);
            let machine = Grant::machine_enrollment(&enroller, ceiling.clone()).unwrap();
            assert_eq!(machine.expires_at(), None, "{scopes:?}");
            let dispatcher = Grant::dispatcher_enrollment(&enroller, &ceiling).unwrap();
            assert_eq!(dispatcher.expires_at(), None, "{scopes:?}");
        }
    }

    fn target(
        caller: &AuthContext,
        scopes: &[Scope],
        expires_at: Option<DateTime<Utc>>,
    ) -> ManagedKey {
        ManagedKey { id: Uuid::new_v4(), user_id: caller.user_id, scopes: set(scopes), expires_at }
    }

    #[test]
    fn a_person_manages_the_keys_of_its_owner_it_contains_whatever_they_expire() {
        let now = Utc::now();
        let full = [Scope::Read, Scope::Spawn];
        let reader = ctx(&[Scope::Read], None);
        assert!(!may_manage(&reader, &target(&reader, &full, None)), "wider");
        assert!(!may_edit(&reader, &target(&reader, &full, None)), "wider");
        assert!(may_manage(&reader, &target(&reader, &[Scope::Read], None)));
        assert!(may_edit(&reader, &target(&reader, &[Scope::Read], None)));

        let brief = ctx(&full, Some(now + Duration::days(1)));
        for expires_at in [None, Some(now + Duration::days(2)), Some(now)] {
            assert!(may_manage(&brief, &target(&brief, &full, expires_at)), "{expires_at:?}");
            assert!(may_edit(&brief, &target(&brief, &full, expires_at)), "{expires_at:?}");
        }

        let admin = ctx(&[Scope::Admin], None);
        assert!(
            !may_manage(&admin, &target(&admin, &full, None)),
            "no admin shortcut on its own account"
        );
        assert!(may_issue(&admin, admin.user_id, &set(&[Scope::Admin])));
    }

    #[test]
    fn a_key_revokes_itself_but_edits_itself_only_within_containment() {
        let reader = ctx(&[Scope::Read], None);
        let own =
            ManagedKey { id: reader.key_id, ..target(&reader, &[Scope::Read, Scope::Spawn], None) };
        assert!(may_manage(&reader, &own), "a key may always revoke itself");
        assert!(!may_edit(&reader, &own), "but not widen or edit past its own scopes");
        let machine = non_person(&[Scope::Read]);
        let own = ManagedKey { id: machine.key_id, ..target(&machine, &[Scope::Read], None) };
        assert!(may_manage(&machine, &own), "a non-person key too");
        assert!(!may_edit(&machine, &own));
    }

    #[test]
    fn only_a_person_manages_another_key_and_only_an_admin_another_owners() {
        let machine = non_person(&[Scope::Read, Scope::Admin]);
        assert!(!may_manage(&machine, &target(&machine, &[Scope::Read], None)));
        assert!(!may_issue(&machine, machine.user_id, &set(&[])));

        let reader = ctx(&[Scope::Read], None);
        let mut stranger = target(&reader, &[], None);
        stranger.user_id = Uuid::new_v4();
        assert!(!may_manage(&reader, &stranger), "another owner's key");
        let admin = ctx(&[Scope::Admin], None);
        let mut wide = target(&admin, &[Scope::Read, Scope::Spawn, Scope::Dispatch], None);
        wide.user_id = stranger.user_id;
        assert!(may_manage(&admin, &wide), "an admin manages another owner's keys");
        assert!(may_edit(&admin, &wide));
        assert!(!may_manage(&machine, &wide), "only a person's admin credential");
    }
}
