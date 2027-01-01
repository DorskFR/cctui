use super::{Family, session_token_ttl};
pub use cctui_server_kernel::accounts_types::{
    MintContext, MintSessionEnvError, ProviderRow, resolve_catalog_model,
    resolve_exact_catalog_model, resolve_row_model,
};

use cctui_telemetry::db::traced;
use chrono::Utc;
use uuid::Uuid;

/// Resolve an account identity by name for a user — either one they OWN or one SHARED to them (`account_shares`), preferring their own on a name clash — and return its provider rows.
///
/// `account_name` may also be the account's id, see `AccountRef::key`.
///
/// `Ok(None)` means no such account; `Ok(Some(rows))` may be empty for an identity with no connected providers.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn account_provider_rows(
    state: &impl MintContext,
    user_id: Uuid,
    account_name: &str,
) -> Result<Option<Vec<ProviderRow>>, sqlx::Error> {
    let account_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT a.id FROM accounts a \
         WHERE (a.id = $3 OR a.name = $2) \
           AND (a.user_id = $1 OR EXISTS ( \
               SELECT 1 FROM resource_shares s \
                WHERE s.resource_type = 'account' AND s.resource_id = a.id \
                  AND s.grantee_id = $1 AND s.revoked_at IS NULL)) \
         ORDER BY (a.id IS NOT DISTINCT FROM $3) DESC, (a.user_id = $1) DESC LIMIT 1",
    )
    .bind(user_id)
    .bind(account_name)
    .bind(Uuid::try_parse(account_name).ok())
    .fetch_optional(state.pool())
    .await?;
    let Some(account_id) = account_id else { return Ok(None) };
    let rows: Vec<(Uuid, String, Option<serde_json::Value>, Option<serde_json::Value>)> =
        sqlx::query_as(
            "SELECT id, provider, model_aliases, models FROM account_providers \
             WHERE account_id = $1 ORDER BY provider",
        )
        .bind(account_id)
        .fetch_all(state.pool())
        .await?;
    let mut rows: Vec<ProviderRow> = rows
        .into_iter()
        .map(|(id, provider, model_aliases, models)| ProviderRow {
            id,
            provider,
            model_aliases,
            models,
        })
        .collect();
    apply_account_redirects(state.pool(), user_id, account_id, &mut rows).await;
    Ok(Some(rows))
}

/// Substitute each provider row whose family carries a live account redirect with the target account's same-family row.
///
/// Per-family: a rule on the anthropic binding must not move an openai one. Any failure — no rule, an inaccessible target, a target without the family, a DB error — leaves the original row in place: a broken rule must never fail a launch.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user_id, account_id = %account_id)
)]
async fn apply_account_redirects(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    account_id: Uuid,
    rows: &mut [ProviderRow],
) {
    let rules = match crate::store::account_redirects::live_for_launch(pool, user_id).await {
        Ok(rules) if !rules.is_empty() => rules,
        Ok(_) => return,
        Err(e) => {
            tracing::error!(%user_id, "loading account redirects (launching unredirected): {e}");
            return;
        }
    };
    for row in rows {
        let family = row.family().label();
        let Some(target) =
            crate::store::account_redirects::follow_account_chain(&rules, account_id, family)
        else {
            continue;
        };
        // The target must be usable by this user (owned or shared — the same
        // predicate the name lookup applies) and carry the family: a redirect
        // must never widen access.
        let found: Option<(Uuid, String, Option<serde_json::Value>, Option<serde_json::Value>)> =
            sqlx::query_as(
                "SELECT p.id, p.provider, p.model_aliases, p.models \
                 FROM account_providers p JOIN accounts a ON a.id = p.account_id \
                 WHERE p.account_id = $2 AND p.family = $3 \
                   AND (a.user_id = $1 OR EXISTS ( \
                       SELECT 1 FROM resource_shares s \
                        WHERE s.resource_type = 'account' AND s.resource_id = a.id \
                          AND s.grantee_id = $1 AND s.revoked_at IS NULL)) \
                 LIMIT 1",
            )
            .bind(user_id)
            .bind(target)
            .bind(family)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
        if let Some((id, provider, model_aliases, models)) = found {
            tracing::info!(
                %user_id,
                from = %account_id,
                to = %target,
                family,
                "account redirect applied at bind time"
            );
            *row = ProviderRow { id, provider, model_aliases, models };
        } else {
            tracing::warn!(
                %user_id,
                from = %account_id,
                to = %target,
                family,
                "account redirect target unusable (inaccessible or no provider) — ignoring rule"
            );
        }
    }
}

/// Mint gateway credentials for the requested account and harness family.
///
/// Resolve a named account for a user and mint a session-scoped gateway token
/// bound to `(session_id, provider row)`, returning the env vars to inject into
/// the worker so its agent traffic flows through this gateway under that
/// account. The raw credentials never leave the server —
/// only the opaque session token does. Resolution is by `(account identity,
/// harness family)`: the account carries at most one provider per
/// family, and `family` — derived from the adapter via
/// [`Family::from_adapter`] — picks that row.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user_id, session_id = %session_id)
)]
pub async fn mint_session_env(
    state: &impl MintContext,
    user_id: Uuid,
    account_name: &str,
    family: Family,
    session_id: &str,
) -> Result<std::collections::BTreeMap<String, String>, MintSessionEnvError> {
    let rows = account_provider_rows(state, user_id, account_name)
        .await
        .map_err(MintSessionEnvError::Db)?;
    let Some(rows) = rows else {
        // Fail-diagnosable, not silent: the account name resolved to
        // nothing for this user — neither owned nor shared. This is the exact
        // shape of the "404 no account named X" dispatch failures, so name the
        // user + account here rather than leaving a caller to dig through the DB.
        tracing::warn!(
            %user_id,
            account = %account_name,
            "mint_session_env: no account resolved (not owned by, nor shared to, this user)"
        );
        return Err(MintSessionEnvError::NoAccount);
    };
    let Some(row) = rows.iter().find(|r| r.family() == family) else {
        tracing::warn!(
            %user_id,
            account = %account_name,
            family = family.label(),
            "mint_session_env: account has no provider for this family"
        );
        return Err(MintSessionEnvError::NoProviderForFamily(family));
    };
    mint_env_for_account(state, row.id, &row.provider, session_id, Some(user_id))
        .await
        .map_err(MintSessionEnvError::Db)
}

/// Mint gateway env for EVERY provider family the account carries, not just the adapter's own.
///
/// `primary` is the family the launch actually needs: a missing provider there is an error exactly as in [`mint_session_env`], while a secondary family that fails to mint is logged and skipped.
///
/// The families emit disjoint routing keys, so the worker ends up holding its
/// harness credential *and* the others — a claude session can then drive `codex`
/// (or spawn a codex child through `CctuiAgent`) under the same account.
/// `primary` mints last so its per-account custom env wins any key collision.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user_id, session_id = %session_id)
)]
pub async fn mint_session_env_all_families(
    state: &impl MintContext,
    user_id: Uuid,
    account_name: &str,
    primary: Family,
    session_id: &str,
) -> Result<std::collections::BTreeMap<String, String>, MintSessionEnvError> {
    let rows = account_provider_rows(state, user_id, account_name)
        .await
        .map_err(MintSessionEnvError::Db)?;
    let Some(rows) = rows else {
        tracing::warn!(
            %user_id,
            account = %account_name,
            "mint_session_env_all_families: no account resolved (not owned by, nor shared to, this user)"
        );
        return Err(MintSessionEnvError::NoAccount);
    };
    let order = mint_order(&rows, primary).inspect_err(|_| {
        tracing::warn!(
            %user_id,
            account = %account_name,
            family = primary.label(),
            "mint_session_env_all_families: account has no provider for this family"
        );
    })?;
    let (primary_row, secondaries) = order.split_last().expect("mint_order yields the primary");
    let mut env = std::collections::BTreeMap::new();
    for row in secondaries {
        match mint_env_for_account(state, row.id, &row.provider, session_id, Some(user_id)).await {
            Ok(e) => env.extend(e),
            Err(err) => tracing::warn!(
                %session_id,
                account = %account_name,
                family = row.family().label(),
                "secondary-family mint failed, launching without it: {err}"
            ),
        }
    }
    env.extend(
        mint_env_for_account(
            state,
            primary_row.id,
            &primary_row.provider,
            session_id,
            Some(user_id),
        )
        .await
        .map_err(MintSessionEnvError::Db)?,
    );
    Ok(env)
}

/// The account's provider rows to mint, secondaries first and `primary` LAST so its per-account custom env wins a key collision.
///
/// Errors when the account carries no row for `primary` — the family the launch actually needs.
fn mint_order(
    rows: &[ProviderRow],
    primary: Family,
) -> Result<Vec<&ProviderRow>, MintSessionEnvError> {
    if !rows.iter().any(|r| r.family() == primary) {
        return Err(MintSessionEnvError::NoProviderForFamily(primary));
    }
    let mut order: Vec<&ProviderRow> = rows.iter().filter(|r| r.family() != primary).collect();
    order.extend(rows.iter().filter(|r| r.family() == primary));
    Ok(order)
}

/// Re-mint a gateway session token + env for an **already-resolved** provider row.
///
/// `provider_id` is the `account_providers.id` the session token binds to — NOT the identity-level `accounts.id`. Used on the resume path, where the session already has a bound provider row (persisted via `session_tokens` / `sessions.account_id`) and we just need to re-issue a fresh token + env for the revived worker rather than re-resolving by name, and on the dispatch path after `(account, family)` resolution.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(provider_id = %provider_id, session_id = %session_id)
)]
pub async fn mint_session_env_for_account(
    state: &impl MintContext,
    provider_id: Uuid,
    session_id: &str,
) -> Result<Option<std::collections::BTreeMap<String, String>>, sqlx::Error> {
    let provider: Option<String> =
        crate::store::account_providers::provider_by_id(state.pool(), provider_id).await?;
    let Some(provider) = provider else { return Ok(None) };
    Ok(Some(mint_env_for_account(state, provider_id, &provider, session_id, None).await?))
}

pub use cctui_server_kernel::accounts_types::{SessionBinding, Trust};

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn resolve_session_binding(state: &impl MintContext, session_id: &str) -> SessionBinding {
    let (acting, ids) = tokio::join!(
        acting_user(state, session_id, None),
        resolve_session_accounts(state, session_id)
    );
    let trusts =
        futures_util::future::join_all(ids.iter().map(|&id| mint_trust(state, id, acting))).await;
    SessionBinding { acting, accounts: ids.into_iter().zip(trusts).collect() }
}

/// Families mint in order: each one rewrites `sessions.account_id`, so the last wins.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn mint_binding_env(
    state: &impl MintContext,
    session_id: &str,
    binding: &SessionBinding,
) -> Result<std::collections::BTreeMap<String, String>, sqlx::Error> {
    let mut env = std::collections::BTreeMap::new();
    for &(provider_id, trust) in &binding.accounts {
        let provider: Option<String> =
            crate::store::account_providers::provider_by_id(state.pool(), provider_id).await?;
        let Some(provider) = provider else { continue };
        env.extend(
            mint_env_trusted(state, provider_id, &provider, session_id, binding.acting, trust)
                .await?,
        );
    }
    Ok(env)
}

/// Restore gateway environment variables for a resumed session.
///
/// Resolve a session's bound OAuth account and re-mint its gateway env, ready
/// to hand to the daemon on any wake path (explicit resume *or* reply-driven
/// cold-resume) so a revived worker routes through the gateway with a fresh
/// valid token instead of launching with empty env and 401ing.
///
/// The binding is durable on `sessions.account_id`; falls back to the
/// most-recent non-revoked `session_tokens` row for sessions bound before that
/// column was populated. Returns empty env (never errors) for sessions with no
/// account binding — callers attach it unconditionally.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn resume_env_for_session(
    state: &impl MintContext,
    session_id: &str,
) -> std::collections::BTreeMap<String, String> {
    // Re-mint EVERY bound family and merge. The two families emit disjoint env
    // keys (`ANTHROPIC_*` vs `OPENAI_*`), so a worker carrying both claude +
    // codex creds gets both restored — not just the last-minted family.
    let mut env = std::collections::BTreeMap::new();
    for aid in resolve_session_accounts(state, session_id).await {
        match mint_session_env_for_account(state, aid, session_id).await {
            Ok(Some(e)) => env.extend(e),
            Ok(None) => {} // this family's account row is gone; others may still mint
            Err(e) => {
                tracing::error!(%session_id, "re-mint gateway env on wake failed: {e}");
            }
        }
    }
    env
}

/// Resolve a session's bound OAuth accounts — **one per provider family**.
///
/// A session can carry a claude (Anthropic) account *and* a codex (`OpenAI`) account at once; both must be re-minted on wake or the worker launches missing one family's creds and 401s. The durable binding lives on the session's live `session_tokens` rows (one stable token per family, see `mint_env_for_account`); we take the newest live token per family. Falls back to the legacy single `sessions.account_id` column for sessions bound before per-family tokens existed. Empty when the session has no account binding at all.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn resolve_session_accounts(state: &impl MintContext, session_id: &str) -> Vec<Uuid> {
    // DISTINCT ON the family keeps the newest token per family, preferring live
    // over revoked. Revoked rows COUNT as a binding:
    // session end revokes every token (`revoke_session_tokens`), so a resume
    // after a real — or spurious — end would otherwise find no binding and
    // relaunch the worker with EMPTY gateway env (silently off-gateway on a
    // desktop, a 401 loop on k8s). The revoked row still names the account;
    // `mint_env_for_account` then mints a FRESH live token — the dead token
    // itself is never resurrected.
    let mut ids: Vec<Uuid> = traced(
        "SELECT DISTINCT ON (oa.family) st.account_id \
         FROM session_tokens st JOIN account_providers oa ON oa.id = st.account_id \
         WHERE st.session_id = $1 \
         ORDER BY oa.family, (st.revoked_at IS NULL) DESC, st.created_at DESC",
        |sql| sqlx::query_scalar(sql).bind(session_id).fetch_all(state.pool()),
    )
    .await
    .unwrap_or_default();
    if ids.is_empty()
        && let Some(aid) = traced(
            "SELECT account_id::uuid FROM sessions WHERE id = $1 AND account_id IS NOT NULL",
            |sql| sqlx::query_scalar::<_, Uuid>(sql).bind(session_id).fetch_optional(state.pool()),
        )
        .await
        .ok()
        .flatten()
    {
        ids.push(aid);
    }
    ids
}

/// The `(account identity, owner)` behind a provider row, or `None` when the row
/// is gone.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
async fn provider_account(pool: &sqlx::PgPool, provider_id: Uuid) -> Option<(Uuid, Uuid)> {
    traced(
        "SELECT a.id, a.user_id FROM account_providers ap JOIN accounts a ON a.id = ap.account_id \
         WHERE ap.id = $1",
        |sql| sqlx::query_as(sql).bind(provider_id).fetch_optional(pool),
    )
    .await
    .ok()
    .flatten()
}

/// The user a mint for `session_id` acts for.
///
/// `known` is the authenticated caller when a path has one; otherwise the user its gateway token was minted for, the session row, or — in the dispatch window, where neither exists yet — the ephemeral dispatch key cut for this session. The token comes first: a spawn grantee's session belongs to the machine owner but runs on the grantee's account. `None` is fail-closed everywhere downstream.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn acting_user(
    state: &impl MintContext,
    session_id: &str,
    known: Option<Uuid>,
) -> Option<Uuid> {
    acting_user_in(state.pool(), session_id, known).await
}

/// [`acting_user`] against a bare pool.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn acting_user_in(
    pool: &sqlx::PgPool,
    session_id: &str,
    known: Option<Uuid>,
) -> Option<Uuid> {
    if known.is_some() {
        return known;
    }
    for sql in [
        "SELECT user_id FROM session_tokens WHERE session_id = $1 \
         ORDER BY (revoked_at IS NULL) DESC, created_at DESC LIMIT 1",
        "SELECT user_id FROM sessions WHERE id = $1",
        "SELECT user_id FROM auth_keys WHERE session_id = $1 AND revoked_at IS NULL \
         ORDER BY created_at DESC LIMIT 1",
    ] {
        if let Some(uid) = traced(sql, |sql| {
            sqlx::query_scalar::<_, Option<Uuid>>(sql).bind(session_id).fetch_optional(pool)
        })
        .await
        .ok()
        .flatten()
        .flatten()
        {
            return Some(uid);
        }
    }
    None
}

/// Whether `user_id` may still launch under `provider_id`'s account — they own it, or hold a live share — and how far to trust it.
///
/// This is the RE-MINT gate as much as the first-mint one: revoking a share has to stop the next resume, not merely the tokens that happened to be live at revoke time.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(provider_id = %provider_id, user_id = ?user_id)
)]
pub async fn mint_trust(
    state: &impl MintContext,
    provider_id: Uuid,
    user_id: Option<Uuid>,
) -> Option<Trust> {
    mint_trust_in(state.pool(), provider_id, user_id).await
}

/// [`mint_trust`] against a bare pool.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(provider_id = %provider_id, user_id = ?user_id)
)]
pub async fn mint_trust_in(
    pool: &sqlx::PgPool,
    provider_id: Uuid,
    user_id: Option<Uuid>,
) -> Option<Trust> {
    let (account, owner) = provider_account(pool, provider_id).await?;
    let user_id = user_id?;
    if user_id == owner {
        return Some(Trust::Owner);
    }
    cctui_server_kernel::store::shares::granted(pool, "account", account, user_id)
        .await
        .ok()
        .unwrap_or(false)
        .then_some(Trust::Grantee)
}

/// Whether `user_id` may launch under `provider_id` at all.
///
/// The predicate every path that MOVES a session's binding — switch-account, failover — has to apply to its target, or a grantee's session lands on an account of the sharer's that was never shared.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(provider_id = %provider_id, user_id = %user_id)
)]
pub async fn provider_usable_by(
    state: &impl MintContext,
    provider_id: Uuid,
    user_id: Uuid,
) -> bool {
    mint_trust(state, provider_id, Some(user_id)).await.is_some()
}

/// Revoke this session's live tokens on one provider row.
///
/// Paired with a refused re-mint: the credential the grantee already holds has to stop resolving too, or they keep the gateway until the token's own TTL runs out.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, provider_id = %provider_id)
)]
async fn revoke_session_provider_tokens(
    state: &impl MintContext,
    session_id: &str,
    provider_id: Uuid,
) {
    if let Err(e) = traced(
        "UPDATE session_tokens SET revoked_at = now() \
         WHERE session_id = $1 AND account_id = $2 AND revoked_at IS NULL",
        |sql| sqlx::query(sql).bind(session_id).bind(provider_id).execute(state.pool()),
    )
    .await
    {
        tracing::error!(
            %session_id,
            provider = %provider_id,
            error = %e,
            "failed to revoke an unauthorised session token — it stays usable until it expires"
        );
    }
}

/// Mint or reuse a family-scoped session credential and its gateway environment.
///
/// Mint a fresh opaque session token bound to `(session_id, account_id)`,
/// persist the account on the session row so the binding is durable across id
/// rotation / restart, and return the gateway env for the account's
/// provider family.
///
/// `acting` is the authenticated caller when the path knows one; `None` resolves
/// it via [`acting_user`]. A caller who neither owns the account nor holds a live
/// share on it gets NO env and its stale tokens revoked.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %account_id, session_id = %session_id)
)]
pub async fn mint_env_for_account(
    state: &impl MintContext,
    account_id: Uuid,
    provider: &str,
    session_id: &str,
    acting: Option<Uuid>,
) -> Result<std::collections::BTreeMap<String, String>, sqlx::Error> {
    let acting = acting_user(state, session_id, acting).await;
    let trust = mint_trust(state, account_id, acting).await;
    mint_env_trusted(state, account_id, provider, session_id, acting, trust).await
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %account_id, session_id = %session_id)
)]
async fn mint_env_trusted(
    state: &impl MintContext,
    account_id: Uuid,
    provider: &str,
    session_id: &str,
    acting: Option<Uuid>,
    trust: Option<Trust>,
) -> Result<std::collections::BTreeMap<String, String>, sqlx::Error> {
    let family = Family::from_provider(provider);
    let Some(trust) = trust else {
        tracing::warn!(
            %session_id,
            provider = %account_id,
            user = ?acting,
            "refusing gateway mint: the session's user neither owns this account nor holds a live \
             share on it"
        );
        revoke_session_provider_tokens(state, session_id, account_id).await;
        return Ok(std::collections::BTreeMap::new());
    };

    // A session keeps ONE immutable gateway token per provider family for its
    // whole life; an account switch only repoints its binding. Scoping to the
    // family lets a worker carry claude + codex at once: minting the OpenAI
    // account must NOT repoint the Anthropic token.
    let key = state.vault_key();
    let token =
        if let Some(existing) = existing_session_token(state, session_id, family, &key).await {
            repoint_family_token(state, session_id, account_id, family, acting).await?;
            // The reused token's fingerprint may have been flagged as a
            // spamming orphan while its binding was broken — the
            // rebind keeps the SAME token string, so clear the block now
            // instead of leaving the just-fixed binding 401ing for the
            // remainder of the (up to 300s) block window.
            state.clear_orphan_fingerprint(&cctui_server_kernel::auth::sha256_hex(&existing));
            existing
        } else {
            // First token for this session: mint a fresh opaque token (same
            // shape/entropy as other secrets), store its hash AND its
            // encrypted plaintext so resume can re-supply the same string.
            // Session end revoked the last one: its account pool carries over.
            let token = format!("cctui_s_{}", cctui_server_kernel::auth::mint_secret());
            let token_hash = cctui_server_kernel::auth::sha256_hex(&token);
            let enc = cctui_crypto::encrypt(&token, &key);
            traced(
                "INSERT INTO session_tokens \
                 (token_hash, session_id, account_id, encrypted_token, expires_at, user_id, \
                  pool_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, \
                         (SELECT st.pool_id FROM session_tokens st \
                            JOIN account_providers oa ON oa.id = st.account_id \
                           WHERE st.session_id = $2 AND oa.family = $7 \
                           ORDER BY st.created_at DESC LIMIT 1))",
                |sql| {
                    sqlx::query(sql)
                        .bind(&token_hash)
                        .bind(session_id)
                        .bind(account_id)
                        .bind(&enc)
                        .bind(Utc::now() + session_token_ttl())
                        .bind(acting)
                        .bind(family.label())
                        .execute(state.pool())
                },
            )
            .await?;
            // The session row may not exist yet at spawn-time mint (registration
            // races); the token row is the live binding, so this stays best effort.
            let _ = traced("UPDATE sessions SET account_id = $2 WHERE id = $1", |sql| {
                sqlx::query(sql).bind(session_id).bind(account_id.to_string()).execute(state.pool())
            })
            .await;
            token
        };

    if let Err(e) =
        cctui_server_kernel::store::tokens::drop_replaced(state.pool(), session_id, account_id)
            .await
    {
        tracing::warn!(%session_id, error = %e, "old token rows stay: the session counts twice");
    }

    let base = state.external_url().trim_end_matches('/');
    let mut env = std::collections::BTreeMap::new();
    // Per-account custom env: decrypt the account's `env_json` blob and
    // merge it in FIRST, so the gateway routing keys inserted by the `match`
    // below always win over any account-supplied key of the same name. Because
    // every worker (re)launch path funnels through here — initial spawn,
    // `resume_env_for_session`, and the daemon's `gateway-env` pull — the account
    // env is re-served on respawn/resume and survives a daemon / claude-daemon
    // restart, not just the initial spawn.
    if let Some(mut account_env) = account_env_json(state, account_id, &key).await {
        if trust == Trust::Grantee {
            let dropped = crate::launch_settings::filter_env(&mut account_env);
            if !dropped.is_empty() {
                tracing::info!(
                    %session_id,
                    provider = %account_id,
                    dropped = %dropped.join(","),
                    "shared account: env names outside the share allowlist withheld from the grantee"
                );
            }
        }
        env.extend(account_env);
    }
    if family == Family::Openai
        && let Some(block) = codex_config_block(state, account_id, trust).await
    {
        env.insert(cctui_proto::codex_config::CONFIG_TOML_ENV.to_owned(), block);
    }
    apply_gateway_env(&mut env, family, base, token);
    if family == Family::Anthropic {
        note_short_cache(state, session_id, &env).await;
    }
    Ok(env)
}

/// Repoint the session's live `family` token to `account_id` and persist the
/// account on the session row, so it survives id rotation and restart.
///
/// A move off another account records `session.account_switched` in the same
/// transaction: a move whose record fails does not happen. The `account_providers`
/// join confines the repoint to the same-family token, so a worker carrying
/// claude + codex keeps its other family's binding.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %account_id, session_id = %session_id)
)]
async fn repoint_family_token(
    state: &impl MintContext,
    session_id: &str,
    account_id: Uuid,
    family: Family,
    acting: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    use cctui_server_kernel::events::{self, Actor, Event, kind};

    let mut tx = state.pool().begin().await?;
    let from: Option<Uuid> = sqlx::query_scalar(
        "SELECT st.account_id FROM session_tokens st \
           JOIN account_providers oa ON oa.id = st.account_id \
          WHERE st.session_id = $1 AND st.revoked_at IS NULL AND oa.family = $2 \
          LIMIT 1 FOR UPDATE OF st",
    )
    .bind(session_id)
    .bind(family.label())
    .fetch_optional(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE session_tokens AS st \
            SET account_id = $2, revoked_at = NULL, expires_at = $4, \
                user_id = COALESCE($5::uuid, st.user_id) \
         FROM account_providers AS oa \
         WHERE st.session_id = $1 AND st.revoked_at IS NULL \
           AND st.account_id = oa.id \
           AND oa.family = $3",
    )
    .bind(session_id)
    .bind(account_id)
    .bind(family.label())
    .bind(Utc::now() + session_token_ttl())
    .bind(acting)
    .execute(&mut *tx)
    .await?;
    let stamped = sqlx::query("UPDATE sessions SET account_id = $2 WHERE id = $1")
        .bind(session_id)
        .bind(account_id.to_string())
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if let Some(from) = from.filter(|from| *from != account_id) {
        let actor = acting.map_or(Actor::System, Actor::User);
        let mut event =
            Event::new(kind::SESSION_ACCOUNT_SWITCHED, actor).detail(serde_json::json!({
                "session_id": session_id,
                "from_account_id": from,
                "to_account_id": account_id,
                "family": family.label(),
                "reason": "remint",
            }));
        // An unregistered session id would violate the event's foreign key.
        if stamped > 0 {
            event = event.session(session_id);
        }
        events::insert(state.pool(), &mut *tx, event).await?;
    }
    tx.commit().await
}

/// Render this openai account's curated `config.toml` settings for the launch env.
///
/// Both codex injection paths read the rendered block from there — the daemon turns it into `-c` flags, the k8s worker entrypoint splices it into `~/.codex/config.toml` — so every (re)launch that mints env also re-derives the settings, and neither path re-renders them itself.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
async fn codex_config_block(
    state: &impl MintContext,
    account_id: Uuid,
    trust: Trust,
) -> Option<String> {
    let settings = provider_settings_json(state, account_id).await?;
    let settings = match trust {
        Trust::Owner => settings,
        Trust::Grantee => crate::launch_settings::filter_settings(&settings).0,
    };
    cctui_proto::codex_config::render_block(&settings)
}

/// Insert the family's gateway routing keys over whatever the account env already carries.
///
/// The families emit DISJOINT key pairs, which is what lets one worker hold a claude + a codex + a Fireworks credential at once — `resume_env_for_session` merges every bound family's env blindly.
pub fn apply_gateway_env(
    env: &mut std::collections::BTreeMap<String, String>,
    family: Family,
    base: &str,
    token: String,
) {
    match family {
        Family::Anthropic => {
            env.insert("ANTHROPIC_BASE_URL".into(), format!("{base}/gateway/anthropic"));
            env.insert("ANTHROPIC_AUTH_TOKEN".into(), token);
            apply_anthropic_cache_defaults(env);
        }
        Family::Openai => {
            env.insert("OPENAI_BASE_URL".into(), format!("{base}/gateway/openai"));
            env.insert("OPENAI_API_KEY".into(), token);
        }
        Family::Fireworks => {
            env.insert("FIREWORKS_BASE_URL".into(), format!("{base}/gateway/fireworks"));
            env.insert("FIREWORKS_API_KEY".into(), token);
        }
        Family::Google => {
            env.insert("GOOGLE_GEMINI_BASE_URL".into(), format!("{base}/gateway/google"));
            env.insert("GEMINI_API_KEY".into(), token);
        }
    }
}

/// The cold check needs to know which sessions keep their cache for five
/// minutes only. Best effort: without the note such a session counts as warm
/// for an hour.
async fn note_short_cache(
    state: &impl MintContext,
    session_id: &str,
    env: &std::collections::BTreeMap<String, String>,
) {
    let short =
        env.get("ENABLE_PROMPT_CACHING_1H").is_some_and(|v| matches!(v.trim(), "0" | "false" | ""));
    let sql = if short {
        "INSERT INTO session_short_cache (session_id) VALUES ($1) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM session_short_cache WHERE session_id = $1"
    };
    if let Err(e) = sqlx::query(sql).bind(session_id).execute(state.pool()).await {
        tracing::debug!(%session_id, error = %e, "cache length not noted");
    }
}

/// Default to one-hour prompt caching unless the account opts out.
///
/// Default-on Anthropic 1-hour prompt-cache flag: `or_insert_with`
/// (not a plain insert) so the account's already-merged resolved env can
/// override it — `ENABLE_PROMPT_CACHING_1H=0` opts back out — while the default
/// preserves the prior always-on behaviour. Curated in the settings catalog.
pub fn apply_anthropic_cache_defaults(env: &mut std::collections::BTreeMap<String, String>) {
    env.entry("ENABLE_PROMPT_CACHING_1H".to_string()).or_insert_with(|| "1".to_string());
}

/// The session's existing stable gateway token for a given provider family (decrypted), if one was minted and persisted with its plaintext.
///
/// `family` selects the row so the families' tokens stay independent. `None` for a family with no live token, or pre-migration rows that only stored the one-way hash (those fall through to a one-time fresh mint). Picks the newest live token if a session holds several.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn existing_session_token(
    state: &impl MintContext,
    session_id: &str,
    family: Family,
    key: &[u8],
) -> Option<String> {
    let enc: String = traced(
        "SELECT st.encrypted_token FROM session_tokens st \
         JOIN account_providers oa ON oa.id = st.account_id \
         WHERE st.session_id = $1 AND st.revoked_at IS NULL \
           AND st.encrypted_token IS NOT NULL \
           AND oa.family = $2 \
         ORDER BY st.created_at DESC LIMIT 1",
        |sql| {
            sqlx::query_scalar(sql)
                .bind(session_id)
                .bind(family.label())
                .fetch_optional(state.pool())
        },
    )
    .await
    .ok()
    .flatten()?;
    cctui_crypto::decrypt(&enc, key)
}

/// Resolve a logical model name through a named account's alias map.
///
/// Mirrors [`mint_session_env`]'s `(account identity, family)` resolution
/// so spawn maps the *same* provider row the gateway binds the
/// session to, then looks `model` up in that row's `model_aliases` JSON object.
/// Returns the mapped concrete model (e.g. `opus` → `claude-opus-4-8[1m]`) or
/// the input unchanged when there's no account, no family match, no alias map,
/// or no matching key. A DB error degrades gracefully to the unmapped model
/// rather than failing spawn.
///
/// The `fireworks` family additionally resolves through the account's model
/// catalog ([`resolve_catalog_model`]), which is the sole source of its model
/// ids — its harness has no built-in model list to fall back on.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn resolve_account_model(
    state: &impl MintContext,
    user_id: Uuid,
    account_name: &str,
    family: Family,
    model: &str,
) -> String {
    let Ok(Some(rows)) = account_provider_rows(state, user_id, account_name).await else {
        return model.to_owned();
    };
    let Some(row) = rows.iter().find(|r| r.family() == family) else {
        return model.to_owned();
    };
    // A model redirect flips the *requested* model before alias resolution, so
    // `fable → opus` still maps through the account's `opus` alias. Keyed on
    // the row's owning account: after an account redirect the target's rules
    // apply, not the source's.
    let model = flip_model_redirect(state, user_id, row.id, family, model).await;
    resolve_row_model(row, &model, true)
}

/// The model to actually spawn with, after any live model-redirect rule on the
/// provider row's owning account. Fail-soft on every path: no rule, no flip.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user_id, provider_id = %provider_row_id)
)]
pub async fn flip_model_redirect(
    state: &impl MintContext,
    user_id: Uuid,
    provider_row_id: Uuid,
    family: Family,
    requested: &str,
) -> String {
    let account_id: Option<Uuid> =
        sqlx::query_scalar("SELECT account_id FROM account_providers WHERE id = $1")
            .bind(provider_row_id)
            .fetch_optional(state.pool())
            .await
            .ok()
            .flatten();
    let Some(account_id) = account_id else { return requested.to_owned() };
    let Ok(rules) = crate::store::account_redirects::live_for_launch(state.pool(), user_id).await
    else {
        return requested.to_owned();
    };
    crate::store::account_redirects::model_flip(&rules, account_id, family.label(), requested)
        .map_or_else(
            || requested.to_owned(),
            |flipped| {
                tracing::info!(
                    %user_id,
                    account = %account_id,
                    family = family.label(),
                    requested,
                    flipped,
                    "model redirect applied at spawn time"
                );
                flipped.to_owned()
            },
        )
}

/// Decrypt a named account's per-account custom env (`env_json`).
///
/// `env_json` is stored as an encrypted JSON object of `{VAR: value}` (the
/// values may be secrets — daemon-supplied env like a per-account API key — so
/// the column is encrypted at rest and never serialized back out of the accounts
/// model). Returns the decoded map, or `None` when the account has no custom env
/// / the blob can't be decrypted or parsed (degrade gracefully: a bad blob must
/// never fail the mint and strand the worker with no gateway routing).
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn account_env_json(
    state: &impl MintContext,
    account_id: Uuid,
    key: &[u8],
) -> Option<std::collections::BTreeMap<String, String>> {
    // `env_json` lives on the identity parent (`accounts`); `account_id`
    // here is the provider-row id (session_tokens FK), so join up
    // to the parent to read it.
    let enc: String = traced(
        "SELECT a.env_json FROM accounts a \
         JOIN account_providers ap ON ap.account_id = a.id \
         WHERE ap.id = $1",
        |sql| {
            sqlx::query_scalar::<_, Option<String>>(sql)
                .bind(account_id)
                .fetch_optional(state.pool())
        },
    )
    .await
    .ok()
    .flatten()
    .flatten()?;
    let json = cctui_crypto::decrypt(&enc, key)?;
    serde_json::from_str::<std::collections::BTreeMap<String, String>>(&json).ok()
}

/// Merge the settings of all provider accounts bound to a session.
///
/// The merged per-account `settings_json` for a session's bound account(s)
/// served to the daemon via the gateway-env pull so it is re-derived
/// on every worker (re)launch (spawn/resume/cold-resume/fork) — surviving a
/// daemon / claude-daemon restart the same way gateway env does.
///
/// A session can bind one account per provider family (claude + codex); their
/// `settings_json` blobs are deep-merged (later family wins on a key clash,
/// which in practice never happens — the two harnesses don't share settings
/// keys). Returns `None` when no bound account carries settings.
///
/// The daemon deep-merges this UNDER its own managed hook settings when it
/// writes the worker's `--settings` file, so the managed hooks always win.
/// This function only makes the settings available on the server pull path.
///
/// OPEN QUESTION — MANAGED-only keys (`strictKnownMarketplaces`,
/// `strictPluginOnlyCustomization`, `disableSideloadFlags`,
/// `blockedMarketplaces`): it is NOT verified at runtime whether claude honors
/// these via a plain `--settings` file, or whether they must land in the
/// managed-settings drop-in path (e.g. `/etc/claude-code/managed-settings.json`)
/// to take effect. This is a follow-up to confirm when a real user needs one of
/// these keys. It does NOT block this path: those keys are tagged MANAGED in the
/// settings catalog and rejected by `Catalog::validate_settings`, so no
/// per-account `settings_json` can carry them yet — whatever arrives here is
/// safe/care or out-of-schema keys, passed to `--settings` as-is.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn resolve_session_settings(
    state: &impl MintContext,
    session_id: &str,
) -> Option<serde_json::Value> {
    let binding = resolve_session_binding(state, session_id).await;
    binding_settings(state, session_id, &binding).await
}

/// Merged in binding order, later families winning a key clash.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn binding_settings(
    state: &impl MintContext,
    session_id: &str,
    binding: &SessionBinding,
) -> Option<serde_json::Value> {
    let trusted = binding.accounts.iter().filter_map(|&(id, trust)| Some((id, trust?)));
    let settings = futures_util::future::join_all(
        trusted.map(|(id, trust)| account_settings(state, session_id, id, trust)),
    )
    .await;
    let mut merged: Option<serde_json::Value> = None;
    for s in settings.into_iter().flatten() {
        match merged.as_mut() {
            Some(base) => cctui_proto::util::deep_merge(base, s),
            None => merged = Some(s),
        }
    }
    match cctui_server_kernel::store::client_keys::allowed_tools(state.pool(), session_id).await {
        Ok(tools) => with_allowed_tools(merged, &tools),
        // Without them the session asks.
        Err(e) => {
            tracing::error!(%session_id, "db error (allowed tools): {e}");
            merged
        }
    }
}

/// Claude Code heeds a rule of these settings in a folder nobody trusted, where
/// one of the folder's own does not count.
fn with_allowed_tools(
    settings: Option<serde_json::Value>,
    tools: &[String],
) -> Option<serde_json::Value> {
    if tools.is_empty() {
        return settings;
    }
    let mut settings =
        settings.filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({}));
    let rules =
        settings.as_object_mut()?.entry("permissions").or_insert_with(|| serde_json::json!({}));
    if !rules.is_object() {
        *rules = serde_json::json!({});
    }
    let allow = rules.as_object_mut()?.entry("allow").or_insert_with(|| serde_json::json!([]));
    if !allow.is_array() {
        *allow = serde_json::json!([]);
    }
    allow.as_array_mut()?.extend(tools.iter().map(|tool| serde_json::json!(tool)));
    Some(settings)
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, account_id = %account_id)
)]
async fn account_settings(
    state: &impl MintContext,
    session_id: &str,
    account_id: Uuid,
    trust: Trust,
) -> Option<serde_json::Value> {
    let settings = provider_settings_json(state, account_id).await;
    settings.filter(|v| !v.is_null()).map(|s| match trust {
        Trust::Owner => s,
        Trust::Grantee => {
            let (kept, dropped) = crate::launch_settings::filter_settings(&s);
            if !dropped.is_empty() {
                tracing::info!(
                    %session_id,
                    provider = %account_id,
                    dropped = %dropped.join(","),
                    "shared account: settings keys outside the share allowlist withheld from \
                     the grantee"
                );
            }
            kept
        }
    })
}

#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
async fn provider_settings_json(
    state: &impl MintContext,
    account_id: Uuid,
) -> Option<serde_json::Value> {
    traced("SELECT settings_json FROM account_providers WHERE id = $1", |sql| {
        sqlx::query_scalar::<_, serde_json::Value>(sql)
            .bind(account_id)
            .fetch_optional(state.pool())
    })
    .await
    .ok()
    .flatten()
}

/// Cut the ex-grantee's live gateway credentials for an account whose share was just revoked.
///
/// Without this the revoke only stops the NEXT resolution: the opaque tokens their running workers already carry keep resolving at the gateway for the rest of their TTL. Re-minting is blocked separately, by the share check in `mint_env_for_account`.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %account_id, user_id = %grantee)
)]
pub async fn revoke_grantee_session_tokens(pool: &sqlx::PgPool, account_id: Uuid, grantee: Uuid) {
    let res = sqlx::query(
        "UPDATE session_tokens st SET revoked_at = now() \
         WHERE st.revoked_at IS NULL AND st.user_id = $2 \
           AND st.account_id IN (SELECT id FROM account_providers WHERE account_id = $1)",
    )
    .bind(account_id)
    .bind(grantee)
    .execute(pool)
    .await;
    match res {
        Ok(done) if done.rows_affected() > 0 => tracing::info!(
            %account_id,
            %grantee,
            tokens = done.rows_affected(),
            "share revoked: cut the grantee's live gateway tokens"
        ),
        Ok(_) => {}
        Err(e) => tracing::error!(
            %account_id,
            %grantee,
            error = %e,
            "share revoked but cutting the grantee's gateway tokens failed — they stay usable \
             until they expire"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Family, MintSessionEnvError, ProviderRow, mint_order, resolve_catalog_model,
        resolve_exact_catalog_model, resolve_row_model,
    };

    fn row(provider: &str) -> ProviderRow {
        ProviderRow {
            id: uuid::Uuid::new_v4(),
            provider: provider.to_owned(),
            model_aliases: None,
            models: None,
        }
    }

    #[test]
    fn every_family_is_minted_with_the_primary_last() {
        let rows = vec![row("anthropic"), row("openai"), row("fireworks")];
        let order = mint_order(&rows, Family::Openai).expect("openai provider present");
        let families: Vec<&str> = order.iter().map(|r| r.family().label()).collect();
        assert_eq!(families, vec!["anthropic", "fireworks", "openai"]);
    }

    #[test]
    fn row_resolution_takes_the_catalog_fallback_only_when_asked() {
        let mut fw = row("fireworks");
        fw.models = Some(serde_json::json!([{"model": "kimi-k3", "label": "Kimi K3"}]));
        assert_eq!(resolve_row_model(&fw, "claude-haiku-5-5", true), "kimi-k3");
        assert_eq!(resolve_row_model(&fw, "claude-haiku-5-5", false), "claude-haiku-5-5");
        assert_eq!(resolve_row_model(&fw, "Kimi K3", false), "kimi-k3");
        assert_eq!(resolve_exact_catalog_model(fw.models.as_ref(), ""), None);
        assert_eq!(resolve_catalog_model(fw.models.as_ref(), "").as_deref(), Some("kimi-k3"));
    }

    #[test]
    fn a_lone_provider_still_mints() {
        let rows = vec![row("anthropic")];
        let order = mint_order(&rows, Family::Anthropic).expect("anthropic provider present");
        assert_eq!(order.len(), 1);
    }

    #[test]
    fn a_missing_primary_family_is_an_error_even_with_other_families() {
        let rows = vec![row("anthropic")];
        assert!(matches!(
            mint_order(&rows, Family::Openai),
            Err(MintSessionEnvError::NoProviderForFamily(Family::Openai))
        ));
        assert!(matches!(
            mint_order(&[], Family::Anthropic),
            Err(MintSessionEnvError::NoProviderForFamily(Family::Anthropic))
        ));
    }
}

#[cfg(test)]
mod db_tests {
    use super::*;

    async fn mk_account(pool: &sqlx::PgPool, user: Uuid, name: &str) -> Uuid {
        sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
            .bind(user)
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn mk_provider(pool: &sqlx::PgPool, user: Uuid, account: Uuid, provider: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider) \
             VALUES ($1, $2, $3) RETURNING id",
        )
        .bind(user)
        .bind(account)
        .bind(provider)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn provider_rows(pool: &sqlx::PgPool, account: Uuid) -> Vec<ProviderRow> {
        let rows: Vec<(Uuid, String, Option<serde_json::Value>, Option<serde_json::Value>)> =
            sqlx::query_as(
                "SELECT id, provider, model_aliases, models FROM account_providers \
                 WHERE account_id = $1 ORDER BY provider",
            )
            .bind(account)
            .fetch_all(pool)
            .await
            .unwrap();
        rows.into_iter()
            .map(|(id, provider, model_aliases, models)| ProviderRow {
                id,
                provider,
                model_aliases,
                models,
            })
            .collect()
    }

    async fn mk_share(pool: &sqlx::PgPool, account: Uuid, grantee: Uuid) {
        sqlx::query(
            "INSERT INTO resource_shares (resource_type, resource_id, grantee_id) \
             VALUES ('account', $1, $2)",
        )
        .bind(account)
        .bind(grantee)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn mk_user(pool: &sqlx::PgPool, name: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) \
             VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
        )
        .bind(format!("{name}-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// The share boundary, end to end against a real DB: the owner is trusted
    /// fully, a live grantee gets the credential with the settings/env filter on,
    /// and a revoked grantee gets nothing at all — the gate `mint_env_for_account`
    /// consults before it hands out any env.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL with migrations applied"]
    async fn trust_follows_ownership_then_the_live_share() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let suffix = Uuid::new_v4();
        let owner = mk_user(&pool, "owner").await;
        let grantee = mk_user(&pool, "grantee").await;
        let stranger = mk_user(&pool, "stranger").await;
        let account = mk_account(&pool, owner, &format!("shared-{suffix}")).await;
        let provider = mk_provider(&pool, owner, account, "anthropic").await;

        assert_eq!(
            mint_trust_in(&pool, provider, Some(owner)).await,
            Some(Trust::Owner),
            "the account's owner is the owner"
        );
        assert_eq!(
            mint_trust_in(&pool, provider, Some(stranger)).await,
            None,
            "a user with no share may not mint at all"
        );
        assert_eq!(
            mint_trust_in(&pool, provider, None).await,
            None,
            "an unattributable mint fails closed"
        );

        mk_share(&pool, account, grantee).await;
        assert_eq!(
            mint_trust_in(&pool, provider, Some(grantee)).await,
            Some(Trust::Grantee),
            "a live share mints, but only as a grantee"
        );

        sqlx::query(
            "UPDATE resource_shares SET revoked_at = now() \
             WHERE resource_type = 'account' AND resource_id = $1 AND grantee_id = $2",
        )
        .bind(account)
        .bind(grantee)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            mint_trust_in(&pool, provider, Some(grantee)).await,
            None,
            "a revoked share must block the next re-mint, not just the live tokens"
        );

        sqlx::query("DELETE FROM accounts WHERE id = $1").bind(account).execute(&pool).await.ok();
        assert_eq!(
            mint_trust_in(&pool, provider, Some(owner)).await,
            None,
            "a vanished provider row mints nothing"
        );
        for u in [owner, grantee, stranger] {
            sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&pool).await.unwrap();
        }
    }

    /// Revoking a share must cut the ex-grantee's live gateway tokens — and only
    /// theirs: the owner's own session on the same account keeps running.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL with migrations applied"]
    async fn revoking_a_share_cuts_only_that_grantees_tokens() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let suffix = Uuid::new_v4();
        let owner = mk_user(&pool, "owner").await;
        let grantee = mk_user(&pool, "grantee").await;
        let account = mk_account(&pool, owner, &format!("shared-{suffix}")).await;
        let provider = mk_provider(&pool, owner, account, "anthropic").await;
        mk_share(&pool, account, grantee).await;

        let mk_token = async |user: Uuid, tag: &str| -> String {
            let hash = format!("h-{tag}-{}", Uuid::new_v4());
            sqlx::query(
                "INSERT INTO session_tokens (token_hash, session_id, account_id, user_id) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&hash)
            .bind(format!("ses-{tag}-{suffix}"))
            .bind(provider)
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
            hash
        };
        let owner_token = mk_token(owner, "own").await;
        let grantee_token = mk_token(grantee, "grant").await;

        super::revoke_grantee_session_tokens(&pool, account, grantee).await;

        let live = async |hash: &str| -> bool {
            sqlx::query_scalar::<_, bool>(
                "SELECT revoked_at IS NULL FROM session_tokens WHERE token_hash = $1",
            )
            .bind(hash)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert!(!live(&grantee_token).await, "the ex-grantee's token must be dead");
        assert!(live(&owner_token).await, "the owner's own token must survive");

        sqlx::query("DELETE FROM accounts WHERE id = $1").bind(account).execute(&pool).await.ok();
        for u in [owner, grantee] {
            sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&pool).await.unwrap();
        }
    }

    /// An owner's rule on a shared account must move a grantee's launch; a
    /// rule authored by someone who owns neither the account nor the launch
    /// must not.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL with migrations applied"]
    async fn owner_rule_redirects_grantee_launches() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let suffix = Uuid::new_v4();
        let mut users = Vec::new();
        for name in ["owner", "grantee", "stranger"] {
            users.push(sqlx::query_scalar::<_, Uuid>(
                "INSERT INTO users (id, name, key_hash) VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
            )
            .bind(format!("{name}-{suffix}"))
            .fetch_one(&pool)
            .await
            .unwrap());
        }
        let (owner, grantee, stranger) = (users[0], users[1], users[2]);

        let alpha = mk_account(&pool, owner, &format!("alpha-{suffix}")).await;
        let beta = mk_account(&pool, owner, &format!("beta-{suffix}")).await;
        let alpha_anthropic = mk_provider(&pool, owner, alpha, "anthropic").await;
        let beta_anthropic = mk_provider(&pool, owner, beta, "anthropic").await;
        mk_share(&pool, alpha, grantee).await;
        mk_share(&pool, beta, grantee).await;

        crate::store::account_redirects::upsert(
            &pool,
            &cctui_server_kernel::events::Actor::User(owner),
            crate::store::account_redirects::NewRedirect {
                user_id: owner,
                from_account: alpha,
                to_account: Some(beta),
                family: "anthropic",
                match_model: None,
                to_model: None,
                expires_at: None,
                reason: None,
            },
        )
        .await
        .unwrap();

        let mut rows = provider_rows(&pool, alpha).await;
        apply_account_redirects(&pool, grantee, alpha, &mut rows).await;
        assert_eq!(
            rows.iter().find(|r| r.family() == Family::Anthropic).unwrap().id,
            beta_anthropic,
            "owner's rule must redirect a grantee's launch"
        );

        sqlx::query("DELETE FROM account_redirects WHERE from_account = $1")
            .bind(alpha)
            .execute(&pool)
            .await
            .unwrap();
        crate::store::account_redirects::upsert(
            &pool,
            &cctui_server_kernel::events::Actor::User(owner),
            crate::store::account_redirects::NewRedirect {
                user_id: stranger,
                from_account: alpha,
                to_account: Some(beta),
                family: "anthropic",
                match_model: None,
                to_model: None,
                expires_at: None,
                reason: None,
            },
        )
        .await
        .unwrap();
        let mut rows = provider_rows(&pool, alpha).await;
        apply_account_redirects(&pool, grantee, alpha, &mut rows).await;
        assert_eq!(
            rows.iter().find(|r| r.family() == Family::Anthropic).unwrap().id,
            alpha_anthropic,
            "a stranger's rule must not move anyone else's launch"
        );

        for u in [owner, grantee, stranger] {
            sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&pool).await.unwrap();
        }
    }

    /// Real-DB proof of the bind-time seam: a live rule substitutes the
    /// target's same-family provider row; other families, expired rules, and
    /// inaccessible targets leave rows untouched.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL with migrations applied"]
    async fn bind_time_redirect_substitutes_target_provider_row() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let suffix = Uuid::new_v4();
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
        )
        .bind(format!("redir-{suffix}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        let stranger: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
        )
        .bind(format!("stranger-{suffix}"))
        .fetch_one(&pool)
        .await
        .unwrap();

        let alpha = mk_account(&pool, user, &format!("alpha-{suffix}")).await;
        let beta = mk_account(&pool, user, &format!("beta-{suffix}")).await;
        let foreign = mk_account(&pool, stranger, &format!("foreign-{suffix}")).await;
        let alpha_anthropic = mk_provider(&pool, user, alpha, "anthropic").await;
        let alpha_openai = mk_provider(&pool, user, alpha, "openai").await;
        let beta_anthropic = mk_provider(&pool, user, beta, "anthropic").await;
        mk_provider(&pool, stranger, foreign, "openai").await;

        crate::store::account_redirects::upsert(
            &pool,
            &cctui_server_kernel::events::Actor::User(user),
            crate::store::account_redirects::NewRedirect {
                user_id: user,
                from_account: alpha,
                to_account: Some(beta),
                family: "anthropic",
                match_model: None,
                to_model: None,
                expires_at: None,
                reason: None,
            },
        )
        .await
        .unwrap();

        let mut rows = provider_rows(&pool, alpha).await;
        apply_account_redirects(&pool, user, alpha, &mut rows).await;
        let anthropic = rows.iter().find(|r| r.family() == Family::Anthropic).unwrap();
        let openai = rows.iter().find(|r| r.family() == Family::Openai).unwrap();
        assert_eq!(anthropic.id, beta_anthropic, "anthropic row must become beta's");
        assert_eq!(openai.id, alpha_openai, "openai row must stay on alpha");

        // An inaccessible target (no ownership, no share) never applies.
        crate::store::account_redirects::upsert(
            &pool,
            &cctui_server_kernel::events::Actor::User(user),
            crate::store::account_redirects::NewRedirect {
                user_id: user,
                from_account: alpha,
                to_account: Some(foreign),
                family: "openai",
                match_model: None,
                to_model: None,
                expires_at: None,
                reason: None,
            },
        )
        .await
        .unwrap();
        let mut rows = provider_rows(&pool, alpha).await;
        apply_account_redirects(&pool, user, alpha, &mut rows).await;
        assert_eq!(
            rows.iter().find(|r| r.family() == Family::Openai).unwrap().id,
            alpha_openai,
            "a redirect must never widen access"
        );

        // An expired rule is dead.
        sqlx::query(
            "UPDATE account_redirects SET expires_at = now() - interval '1 minute' \
                     WHERE from_account = $1",
        )
        .bind(alpha)
        .execute(&pool)
        .await
        .unwrap();
        let mut rows = provider_rows(&pool, alpha).await;
        apply_account_redirects(&pool, user, alpha, &mut rows).await;
        assert_eq!(
            rows.iter().find(|r| r.family() == Family::Anthropic).unwrap().id,
            alpha_anthropic,
            "expired rules must not redirect"
        );

        for u in [user, stranger] {
            sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&pool).await.unwrap();
        }
    }
}

/// Look up the `session_id` bound to a (live) gateway session token — used only
/// to tag Langfuse traces. `None` for unknown/revoked tokens.
pub async fn session_id_for_token(
    state: &impl super::credentials::CredentialContext,
    session_token: &str,
) -> Option<String> {
    let hash = cctui_server_kernel::auth::sha256_hex(session_token);
    cctui_server_kernel::store::tokens::session_id_by_token_hash(state.pool(), &hash)
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod allowed_tools_tests {
    use serde_json::json;

    use super::with_allowed_tools;

    #[test]
    fn tools_join_the_rules_of_the_account_and_change_no_other() {
        let tools = ["mcp__a__t".to_owned()];
        let account = json!({ "model": "opus", "permissions": { "deny": ["EnterWorktree"], "allow": ["Read"] } });
        assert_eq!(
            with_allowed_tools(Some(account.clone()), &tools).unwrap(),
            json!({ "model": "opus",
                "permissions": { "deny": ["EnterWorktree"], "allow": ["Read", "mcp__a__t"] } })
        );
        assert_eq!(with_allowed_tools(Some(account.clone()), &[]), Some(account));
        assert_eq!(with_allowed_tools(None, &[]), None);
        assert_eq!(
            with_allowed_tools(None, &tools).unwrap(),
            json!({ "permissions": { "allow": ["mcp__a__t"] } })
        );
    }
}
