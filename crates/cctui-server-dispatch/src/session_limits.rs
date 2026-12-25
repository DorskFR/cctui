//! `GET /api/v1/daemon/sessions/{id}/limits` — the server side of the daemon's
//! `CctuiUsage` tool.
//!
//! Answers "what limits apply to ME" from the session's own identity: the
//! account its live gateway token is pinned to, that account's usage windows,
//! the caps actually in force (including the per-child dollar budget a
//! `CctuiAgent` parent set), and the allow/block decision the gateway would
//! reach for each model the session could switch to.
//!
//! Deliberately NOT the human `GET /accounts/usage`: that route is
//! human-only and lists every credential the owner holds, which a pooled or
//! shared session cannot tell itself apart in. The owner is never returned here.
//!
//! Fails soft, like the gateway's own evaluation: an empty usage cache yields no
//! windows, an allowing decision and `stale: true` rather than an error, because
//! refusing to answer would be read as "blocked".

use crate::context::DispatchCore;
use std::collections::BTreeMap;

use chrono::Utc;
use uuid::Uuid;

use crate::child_exec::ChildExecutionContext;
use cctui_proto::api::soft_limit::{self, UsageWindow};
#[cfg(test)]
use cctui_proto::api::soft_limit::{Decision, SoftLimits};
use cctui_server_kernel::accounts_types::UsageContext;
use cctui_server_kernel::dispatch_types::ChildSlots;
use cctui_server_kernel::error::AppError;

/// Host completion evidence for the usage tool's child-slot report.
pub trait SessionLimitsContext: ChildExecutionContext + UsageContext {
    fn limits_child_slots(
        &self,
        session_id: &str,
    ) -> impl std::future::Future<Output = Result<Option<ChildSlots>, sqlx::Error>> + Send;
}

pub use cctui_server_kernel::dispatch_types::{
    AccountView, BlockView, ChildLandingView, DecisionView, LimitsQuery, SessionLimits, WindowView,
};

/// Dry run of the spawn path's account decision for every adapter the
/// session may spawn, with no model named.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %owner)
)]
pub async fn child_landings(
    state: &impl SessionLimitsContext,
    session_id: &str,
    owner: Uuid,
    adapters: &[String],
) -> BTreeMap<String, ChildLandingView> {
    let binding = crate::child_exec::parent_binding(state, session_id, owner).await;
    let mut out = BTreeMap::new();
    for adapter in adapters {
        let family = cctui_server_kernel::accounts_types::Family::try_from_adapter(adapter);
        let view = match (family, &binding) {
            (None, _) => ChildLandingView {
                refused: Some(format!("unknown harness {adapter:?}")),
                ..ChildLandingView::default()
            },
            (Some(_), None) => ChildLandingView { unbound: true, ..ChildLandingView::default() },
            (Some(family), Some(binding)) => {
                match crate::child_exec::child_landing(state, session_id, binding, family, None)
                    .await
                {
                    Ok(landing) => ChildLandingView {
                        account: Some(landing.account.name),
                        via_pool: landing.pool.is_some(),
                        ..ChildLandingView::default()
                    },
                    Err(e) => ChildLandingView {
                        refused: Some(match e {
                            AppError::Status(_, msg) => msg,
                            _ => cctui_server_kernel::error::DB_ERROR.to_owned(),
                        }),
                        ..ChildLandingView::default()
                    },
                }
            }
        };
        out.insert(adapter.clone(), view);
    }
    out
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %owner)
)]
async fn spawnable_landings(
    state: &impl SessionLimitsContext,
    session_id: &str,
    owner: Uuid,
) -> BTreeMap<String, ChildLandingView> {
    match crate::child_exec::capability_for(state, session_id).await {
        Some(cap) => child_landings(state, session_id, owner, &cap.adapters).await,
        None => BTreeMap::new(),
    }
}

fn window_views(windows: Vec<UsageWindow>, now: chrono::DateTime<Utc>) -> Vec<WindowView> {
    windows
        .into_iter()
        .map(|w| {
            let pace = cctui_proto::api::pace::for_window(now, &w, None);
            WindowView { window: w, pace }
        })
        .collect()
}

/// The calling session's own row: who owns it, what it runs on, and any
/// durable soft-limit block a previous refusal wrote onto it.
#[derive(Debug, sqlx::FromRow)]
struct SessionRow {
    user_id: Option<Uuid>,
    model: Option<String>,
    soft_limit_reason: Option<String>,
    soft_limit_key: Option<String>,
}

/// A session the server minted a token or a dispatch for, asked about before
/// its harness registered it: the owner and launch model stand in for the row.
#[derive(Debug, sqlx::FromRow)]
struct Unregistered {
    user_id: Option<Uuid>,
    model: Option<String>,
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn session_row(
    pool: &sqlx::PgPool,
    session_id: &str,
) -> Result<Option<SessionRow>, sqlx::Error> {
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT user_id, model, soft_limit_reason, soft_limit_key FROM sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    if row.is_some() {
        return Ok(row);
    }
    let pending: Option<Unregistered> = sqlx::query_as(
        "SELECT user_id, model FROM ( \
             SELECT r.user_id, r.model, 0 AS rank FROM dispatch_records r \
              WHERE r.session_id = $1 \
             UNION ALL \
             SELECT st.user_id, NULL::text, 1 FROM session_tokens st \
              WHERE st.session_id = $1 AND st.revoked_at IS NULL AND st.user_id IS NOT NULL \
         ) pending ORDER BY rank LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(pending.map(|p| SessionRow {
        user_id: p.user_id,
        model: p.model,
        soft_limit_reason: None,
        soft_limit_key: None,
    }))
}

/// The account the session's live token is pinned to. Ordered so a live token
/// wins over a revoked one, and the token of the harness's own provider over
/// those a multi-provider account adds beside it.
#[derive(Debug, sqlx::FromRow)]
struct Binding {
    provider_id: Uuid,
    account_id: Uuid,
    name: String,
    emoji: Option<String>,
    provider: String,
    pool: Option<String>,
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn binding_for(
    pool: &sqlx::PgPool,
    session_id: &str,
) -> Result<Option<Binding>, sqlx::Error> {
    // Before the harness registers the session, its dispatch names the adapter.
    let adapter: Option<String> = sqlx::query_scalar(
        "SELECT COALESCE( \
             (SELECT adapter_id FROM sessions WHERE id = $1), \
             (SELECT COALESCE(adapter, 'claude-code') FROM dispatch_records \
               WHERE session_id = $1))",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await?;
    let family = adapter
        .as_deref()
        .and_then(cctui_server_kernel::accounts_types::Family::try_from_adapter)
        .map(cctui_server_kernel::accounts_types::Family::label);
    sqlx::query_as(
        "SELECT st.account_id AS provider_id, a.id AS account_id, a.name, a.emoji, \
                ap.provider, p.name AS pool \
         FROM session_tokens st \
         JOIN account_providers ap ON ap.id = st.account_id \
         JOIN accounts a ON a.id = ap.account_id \
         LEFT JOIN account_pools p ON p.id = st.pool_id \
         WHERE st.session_id = $1 \
         ORDER BY (st.revoked_at IS NULL) DESC, COALESCE(ap.family = $2, false) DESC, \
                  st.created_at DESC \
         LIMIT 1",
    )
    .bind(session_id)
    .bind(family)
    .fetch_optional(pool)
    .await
}

/// Every model the caps can judge independently: the model-scoped windows name
/// them, so an orchestrator sees which model is blocked without a hardcoded
/// catalog that would drift from the account's own.
pub fn models_in_play(windows: &[UsageWindow], current: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = windows
        .iter()
        .filter(|w| soft_limit::is_model_scoped_key(&w.key))
        .filter_map(|w| w.model_id.clone())
        .collect();
    if let Some(model) = current.map(str::trim).filter(|m| !m.is_empty()) {
        out.push(model.to_owned());
    }
    out.sort();
    out.dedup();
    out
}

/// `GET /api/v1/daemon/sessions/{id}/limits`.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %caller)
)]
pub async fn inspect(
    state: &impl SessionLimitsContext,
    caller: Uuid,
    session_id: &str,
    q: &LimitsQuery,
) -> Result<SessionLimits, AppError> {
    let Some(session) = session_row(state.child_state().pool(), session_id).await? else {
        return Err(AppError::not_found("calling session not found"));
    };
    if session.user_id != Some(caller) {
        return Err(AppError::forbidden("session belongs to another user"));
    }
    let SessionRow { model: current_model, soft_limit_reason, soft_limit_key, .. } = session;

    let binding = binding_for(state.child_state().pool(), session_id).await?;
    let Some(binding) = binding else {
        return Err(AppError::not_found(
            "this session has no cctui gateway token, so no account limits apply to it — it is \
             not proxied through cctui (an unbound or non-proxied adapter). Nothing is capping \
             it on cctui's side.",
        ));
    };

    let usage = crate::hooks::DispatchUsage::usage_for_soft_limit(state, binding.provider_id).await;
    let age_secs = state
        .usage_cache()
        .get(&binding.provider_id)
        .map_or(0, |hit| hit.fetched_at.elapsed().as_secs());
    let cache_stale = usage.is_none()
        || cctui_server_kernel::accounts_types::usage_cache_stale(
            state.usage_cache().get(&binding.provider_id).map(|hit| hit.fetched_at.elapsed()),
            cctui_server_kernel::accounts_types::USAGE_CACHE_TTL.to_std().unwrap_or_default(),
        );

    let mut windows = usage.as_ref().map(soft_limit::normalize_usage_windows).unwrap_or_default();

    let account_caps = account_caps(state.child_state().pool(), binding.provider_id).await;
    let budget = child_budget(state, session_id).await;
    let caps = cctui_server_kernel::accounts_types::merge_session_budget(&account_caps, budget);

    let no_prices = caps.limits.contains_key(soft_limit::KEY_SESSION_USD)
        && lacks_prices(state.child_state().pool(), binding.provider_id).await;

    let mut spend = BTreeMap::new();
    if let Some(spent) =
        crate::hooks::DispatchUsage::session_spend_usd(state, binding.provider_id, session_id).await
    {
        spend.insert(soft_limit::KEY_SESSION_USD.to_owned(), spent);
        windows.push(soft_limit::usd_window(soft_limit::KEY_SESSION_USD, spent, None));
    }

    let now = Utc::now();
    let model = q
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .or(current_model);
    let decision = soft_limit::evaluate_soft_limit(&windows, &caps, model.as_deref(), now).into();
    let per_model = models_in_play(&windows, model.as_deref())
        .into_iter()
        .map(|m| {
            let d = soft_limit::evaluate_soft_limit(&windows, &caps, Some(&m), now);
            (m, DecisionView::from(d))
        })
        .collect();

    let views = window_views(windows, now);

    let children = state.limits_child_slots(session_id).await?;
    let child_accounts = spawnable_landings(state, session_id, caller).await;
    Ok(SessionLimits {
        session_id: session_id.to_owned(),
        account: AccountView {
            id: binding.account_id,
            name: binding.name,
            emoji: binding.emoji,
            provider: binding.provider,
            pool: binding.pool,
        },
        model,
        windows: views,
        caps,
        spend,
        note: no_prices.then_some(NO_PRICES),
        decision,
        per_model,
        block: soft_limit_reason.map(|reason| BlockView { reason, key: soft_limit_key }),
        children,
        child_accounts,
        age_secs,
        stale: cache_stale,
    })
}

const NO_PRICES: &str = "cctui knows no prices for this account's models, so everything counts \
     as $0.00 and the dollar limit never stops this session.";

/// Whether the credential's catalog names no price at all, as that of a Claude
/// or `ChatGPT` login does unless somebody filled it in.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
async fn lacks_prices(pool: &sqlx::PgPool, provider_id: Uuid) -> bool {
    let catalog: Result<Option<Option<serde_json::Value>>, sqlx::Error> =
        sqlx::query_scalar("SELECT models FROM account_providers WHERE id = $1")
            .bind(provider_id)
            .fetch_optional(pool)
            .await;
    match catalog {
        Ok(catalog) => !cctui_server_kernel::cost::has_prices(catalog.flatten().as_ref()),
        Err(e) => {
            tracing::warn!(%provider_id, error = %e, "reading an account's prices failed");
            false
        }
    }
}

/// The soft limits set on the credential the session runs on.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
async fn account_caps(pool: &sqlx::PgPool, provider_id: Uuid) -> soft_limit::SoftLimits {
    let stored: Result<Option<Option<serde_json::Value>>, sqlx::Error> =
        sqlx::query_scalar("SELECT soft_limits_json FROM account_providers WHERE id = $1")
            .bind(provider_id)
            .fetch_optional(pool)
            .await;
    match stored {
        Ok(caps) => soft_limit::SoftLimits::from_json(caps.flatten().as_ref()),
        Err(e) => {
            tracing::warn!(%provider_id, error = %e, "reading an account's soft limits failed");
            soft_limit::SoftLimits::default()
        }
    }
}

/// The budget a `CctuiAgent` parent set, from memory or, in a process that did
/// not start the child, from its spawn record.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn child_budget(state: &impl SessionLimitsContext, session_id: &str) -> Option<f64> {
    let known = state.child_state().session_usd_budgets().get(session_id).map(|b| *b);
    if known.is_some() {
        return known;
    }
    let pool = state.child_state().pool();
    match cctui_server_kernel::store::spawn_capabilities::get(pool, session_id).await {
        Ok(cap) => cap.and_then(|c| c.budget_usd),
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "reading the child's budget failed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_db_url(_test: &str) -> Option<String> {
        let url = ["TEST_DATABASE_URL", "DATABASE_URL"]
            .iter()
            .find_map(|key| std::env::var(key).ok().filter(|value| !value.trim().is_empty()));
        assert!(
            url.is_some() || std::env::var_os("CI").is_none(),
            "session limit contracts need a database"
        );
        url
    }
    use cctui_proto::api::soft_limit::SoftLimit;

    fn window(key: &str, utilization: f64, model: Option<&str>) -> UsageWindow {
        UsageWindow {
            key: key.to_owned(),
            kind: "percent".to_owned(),
            label: key.to_owned(),
            utilization,
            amount_usd: None,
            resets_at: Some(Utc::now() + chrono::Duration::hours(3)),
            window_seconds: None,
            model_id: model.map(str::to_owned),
            model_display_name: None,
        }
    }

    fn caps(entries: &[(&str, SoftLimit)]) -> SoftLimits {
        SoftLimits { limits: entries.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect() }
    }

    fn pct(cap: i32) -> SoftLimit {
        SoftLimit { cap_pct: Some(cap), cap_usd: None, bypass_minutes: None, pace_cap: None }
    }

    #[test]
    fn an_allowing_decision_serializes_as_just_allow() {
        let v = serde_json::to_value(DecisionView::from(Decision::Allow)).unwrap();
        assert_eq!(v, serde_json::json!({ "allow": true }));
    }

    #[test]
    fn a_block_carries_the_retry_the_reason_and_the_key() {
        let v = DecisionView::from(Decision::Block {
            retry_after_secs: 5400,
            reason: "cctui soft limit: weekly at 99%".to_owned(),
            key: "weekly_model:fable".to_owned(),
        });
        assert!(!v.allow);
        assert_eq!(v.retry_after_secs, Some(5400));
        assert_eq!(v.key.as_deref(), Some("weekly_model:fable"));
    }

    #[test]
    fn the_models_in_play_come_from_the_model_scoped_windows_plus_the_current_one() {
        let windows = vec![
            window(soft_limit::KEY_SESSION, 40.0, None),
            window("weekly_model:fable", 99.0, Some("claude-fable-5-1")),
            window("weekly_model:opus", 10.0, Some("claude-opus-5")),
        ];
        assert_eq!(
            models_in_play(&windows, Some("claude-sonnet-5")),
            vec!["claude-fable-5-1", "claude-opus-5", "claude-sonnet-5"],
        );
        assert_eq!(
            models_in_play(&windows, None),
            vec!["claude-fable-5-1", "claude-opus-5"],
            "a session with no model still reports the models the caps can block"
        );
        assert!(models_in_play(&[], Some("  ")).is_empty());
    }

    #[test]
    fn a_per_model_entry_matches_what_evaluate_soft_limit_would_decide() {
        let windows = vec![
            window("weekly_model:fable", 99.0, Some("claude-fable-5-1")),
            window("weekly_model:opus", 10.0, Some("claude-opus-5")),
        ];
        let caps = caps(&[("weekly_model:fable", pct(90)), ("weekly_model:opus", pct(90))]);
        let now = Utc::now();
        for model in models_in_play(&windows, None) {
            let direct = soft_limit::evaluate_soft_limit(&windows, &caps, Some(&model), now);
            let view = DecisionView::from(direct.clone());
            assert_eq!(view.allow, direct == Decision::Allow, "{model}");
        }
        let fable = DecisionView::from(soft_limit::evaluate_soft_limit(
            &windows,
            &caps,
            Some("claude-fable-5-1"),
            now,
        ));
        let opus = DecisionView::from(soft_limit::evaluate_soft_limit(
            &windows,
            &caps,
            Some("claude-opus-5"),
            now,
        ));
        assert!(!fable.allow, "a model over its own weekly cap is blocked");
        assert!(opus.allow, "a model well under its cap is not");
    }

    #[test]
    fn a_child_budget_becomes_the_session_usd_cap() {
        let account = caps(&[(soft_limit::KEY_SESSION, pct(90))]);
        let merged =
            cctui_server_kernel::accounts_types::merge_session_budget(&account, Some(20.0));
        assert_eq!(
            merged.limits[soft_limit::KEY_SESSION_USD].cap_usd,
            Some(20.0),
            "the CctuiAgent budget must surface as the session_usd cap"
        );
        assert_eq!(
            merged.limits[soft_limit::KEY_SESSION].cap_pct,
            Some(90),
            "and must not disturb the account's own caps"
        );
        let unbudgeted = cctui_server_kernel::accounts_types::merge_session_budget(&account, None);
        assert!(!unbudgeted.limits.contains_key(soft_limit::KEY_SESSION_USD));
    }

    #[test]
    fn an_empty_usage_cache_allows_rather_than_refusing() {
        let caps = caps(&[(soft_limit::KEY_SESSION, pct(90))]);
        let decision =
            DecisionView::from(soft_limit::evaluate_soft_limit(&[], &caps, None, Utc::now()));
        assert!(
            decision.allow,
            "no cached usage must read as allowed: a refusal would be taken for a block"
        );
    }

    #[tokio::test]
    async fn a_session_without_a_gateway_token_has_no_binding() {
        let Some(url) = test_db_url("a_session_without_a_gateway_token_has_no_binding") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = Uuid::new_v4();
        let session = format!("limits-untokened-{uid}");
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("limits-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .expect("seed user");
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, user_id, status) \
             VALUES ($1, 'm1', '/w', $2, 'active')",
        )
        .bind(&session)
        .bind(uid)
        .execute(&pool)
        .await
        .expect("seed session");

        let found: Option<(Uuid,)> =
            sqlx::query_as("SELECT st.account_id FROM session_tokens st WHERE st.session_id = $1")
                .bind(&session)
                .fetch_optional(&pool)
                .await
                .expect("query");
        assert!(found.is_none(), "an unbound session resolves to no account — the route 404s");

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&session).execute(&pool).await.ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    /// A user owning one anthropic provider row: `(user, account, provider)`.
    async fn seed_owner(pool: &sqlx::PgPool) -> (Uuid, Uuid, Uuid) {
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("limits-pending-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(pool)
            .await
            .expect("seed user");
        let (acct, prov) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $3)")
            .bind(acct)
            .bind(uid)
            .bind(format!("pending-{uid}"))
            .execute(pool)
            .await
            .expect("seed account");
        sqlx::query(
            "INSERT INTO account_providers \
                 (id, user_id, provider, encrypted_refresh_token, account_id) \
             VALUES ($1, $2, 'anthropic', 'x', $3)",
        )
        .bind(prov)
        .bind(uid)
        .bind(acct)
        .execute(pool)
        .await
        .expect("seed provider");
        (uid, acct, prov)
    }

    async fn forget_owner(
        pool: &sqlx::PgPool,
        (uid, acct, prov): (Uuid, Uuid, Uuid),
        sids: &[&str],
    ) {
        for sid in sids {
            sqlx::query("DELETE FROM session_tokens WHERE session_id = $1")
                .bind(sid)
                .execute(pool)
                .await
                .ok();
            sqlx::query("DELETE FROM sessions WHERE id = $1").bind(sid).execute(pool).await.ok();
            sqlx::query("DELETE FROM dispatch_records WHERE session_id = $1")
                .bind(sid)
                .execute(pool)
                .await
                .ok();
        }
        sqlx::query("DELETE FROM account_providers WHERE id = $1")
            .bind(prov)
            .execute(pool)
            .await
            .ok();
        sqlx::query("DELETE FROM accounts WHERE id = $1").bind(acct).execute(pool).await.ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
    }

    #[tokio::test]
    async fn the_account_caps_in_force_are_reported() {
        let Some(url) = test_db_url("limits_account_caps") else { return };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let owner = seed_owner(&pool).await;
        let provider = owner.2;
        assert!(account_caps(&pool, provider).await.is_unset());
        sqlx::query("UPDATE account_providers SET soft_limits_json = $2 WHERE id = $1")
            .bind(provider)
            .bind(serde_json::json!({ "session": { "cap_pct": 90 } }))
            .execute(&pool)
            .await
            .expect("set a cap");
        let caps = account_caps(&pool, provider).await;
        assert!(lacks_prices(&pool, provider).await, "a dollar limit would be no limit");
        sqlx::query("UPDATE account_providers SET models = $2 WHERE id = $1")
            .bind(provider)
            .bind(serde_json::json!([{ "model": "m", "price_input_per_mtok": 1.0 }]))
            .execute(&pool)
            .await
            .expect("set a price");
        assert!(!lacks_prices(&pool, provider).await);
        forget_owner(&pool, owner, &[]).await;
        assert_eq!(caps.limits[soft_limit::KEY_SESSION].cap_pct, Some(90));
    }

    /// A worker asks before its harness registered the session: the dispatch
    /// record, else a token minted for the caller, answers for the row.
    #[tokio::test]
    async fn an_unregistered_session_is_answered_from_its_dispatch_or_token() {
        let Some(url) = test_db_url("limits_unregistered_session") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let owner = seed_owner(&pool).await;
        let (uid, _, prov) = owner;

        let dispatched = format!("limits-dispatched-{uid}");
        sqlx::query(
            "INSERT INTO dispatch_records (session_id, user_id, dispatcher_name, model) \
             VALUES ($1, $2, 'k8s', 'claude-opus-5-5')",
        )
        .bind(&dispatched)
        .bind(uid)
        .execute(&pool)
        .await
        .expect("seed dispatch record");
        let spawned = format!("limits-spawned-{uid}");
        let orphan = format!("limits-orphan-{uid}");
        for (sid, owner) in [(&spawned, Some(uid)), (&orphan, None)] {
            sqlx::query(
                "INSERT INTO session_tokens (token_hash, session_id, account_id, user_id) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(format!("th-{sid}"))
            .bind(sid)
            .bind(prov)
            .bind(owner)
            .execute(&pool)
            .await
            .expect("seed token");
        }

        let row = session_row(&pool, &dispatched).await.unwrap().expect("the record answers");
        assert_eq!(row.user_id, Some(uid));
        assert_eq!(row.model.as_deref(), Some("claude-opus-5-5"));
        assert!(row.soft_limit_reason.is_none(), "nothing has refused it yet");
        let row = session_row(&pool, &spawned).await.unwrap().expect("the token answers");
        assert_eq!(row.user_id, Some(uid));
        assert_eq!(row.model, None);
        assert!(session_row(&pool, &orphan).await.unwrap().is_none(), "no owner, no answer");
        assert!(session_row(&pool, "limits-unknown").await.unwrap().is_none());

        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, user_id, status, model, \
                                   soft_limit_reason) \
             VALUES ($1, 'm1', '/w', $2, 'active', 'claude-sonnet-5-5', 'weekly cap')",
        )
        .bind(&dispatched)
        .bind(uid)
        .execute(&pool)
        .await
        .expect("seed session");
        let row = session_row(&pool, &dispatched).await.unwrap().expect("the row answers");
        assert_eq!(row.model.as_deref(), Some("claude-sonnet-5-5"), "the registered row wins");
        assert_eq!(row.soft_limit_reason.as_deref(), Some("weekly cap"));

        forget_owner(&pool, owner, &[dispatched.as_str(), spawned.as_str(), orphan.as_str()]).await;
    }

    /// A dispatch mints one token per provider of the account, the harness's
    /// own not last: the worker still reads the limits of its own provider.
    #[tokio::test]
    async fn a_worker_on_a_two_provider_account_is_bound_to_its_own_harness() {
        let Some(url) = test_db_url("limits_two_providers") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let owner = seed_owner(&pool).await;
        let (uid, acct, anthropic) = owner;
        let openai = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO account_providers \
                 (id, user_id, provider, encrypted_refresh_token, account_id) \
             VALUES ($1, $2, 'openai', 'x', $3)",
        )
        .bind(openai)
        .bind(uid)
        .bind(acct)
        .execute(&pool)
        .await
        .expect("seed second provider");
        let sid = |name: &str| format!("limits-{name}-{uid}");
        let (claude, codex, bare) = (sid("claude"), sid("codex"), sid("bare"));
        for (session, adapter) in [(&claude, None), (&codex, Some("codex"))] {
            sqlx::query(
                "INSERT INTO dispatch_records (session_id, user_id, dispatcher_name, adapter) \
                 VALUES ($1, $2, 'k8s', $3)",
            )
            .bind(session)
            .bind(uid)
            .bind(adapter)
            .execute(&pool)
            .await
            .expect("seed dispatch record");
        }
        for session in [&claude, &codex, &bare] {
            for (provider, age_secs) in [(anthropic, 1.0), (openai, 0.0)] {
                sqlx::query(
                    "INSERT INTO session_tokens \
                         (token_hash, session_id, account_id, user_id, created_at) \
                     VALUES ($1, $2, $3, $4, now() - make_interval(secs => $5))",
                )
                .bind(format!("th-{session}-{provider}"))
                .bind(session)
                .bind(provider)
                .bind(uid)
                .bind(age_secs)
                .execute(&pool)
                .await
                .expect("seed token");
            }
        }

        let mut bound = Vec::new();
        for session in [&claude, &codex, &bare] {
            bound.push(binding_for(&pool, session).await.unwrap().expect("bound").provider_id);
        }
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, user_id, status, adapter_id) \
             VALUES ($1, 'm1', '/w', $2, 'active', 'claude-code')",
        )
        .bind(&claude)
        .bind(uid)
        .execute(&pool)
        .await
        .expect("seed session");
        bound.push(binding_for(&pool, &claude).await.unwrap().expect("bound").provider_id);

        sqlx::query("DELETE FROM session_tokens WHERE account_id = $1")
            .bind(openai)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM account_providers WHERE id = $1")
            .bind(openai)
            .execute(&pool)
            .await
            .ok();
        forget_owner(&pool, owner, &[claude.as_str(), codex.as_str(), bare.as_str()]).await;
        assert_eq!(
            bound,
            [anthropic, openai, openai, anthropic],
            "claude, codex, unknown, registered"
        );
    }

    #[tokio::test]
    async fn resolution_returns_the_pinned_account_not_the_owners_other_credentials() {
        let Some(url) =
            test_db_url("resolution_returns_the_pinned_account_not_the_owners_other_credentials")
        else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");

        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("limits-owner-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .expect("seed user");

        // Two accounts the same human owns. The session is pinned to the
        // second; the first must never surface.
        let mut providers = Vec::new();
        for label in ["other", "pinned"] {
            let acct = Uuid::new_v4();
            let prov = Uuid::new_v4();
            sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $3)")
                .bind(acct)
                .bind(uid)
                .bind(format!("{label}-{uid}"))
                .execute(&pool)
                .await
                .expect("seed account");
            sqlx::query(
                "INSERT INTO account_providers \
                     (id, user_id, provider, encrypted_refresh_token, account_id) \
                 VALUES ($1, $2, 'anthropic', 'x', $3)",
            )
            .bind(prov)
            .bind(uid)
            .bind(acct)
            .execute(&pool)
            .await
            .expect("seed provider");
            providers.push((label, acct, prov));
        }
        let (_, pinned_acct, pinned_prov) = providers[1];

        let session = format!("limits-pinned-{uid}");
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, user_id, status) \
             VALUES ($1, 'm1', '/w', $2, 'active')",
        )
        .bind(&session)
        .bind(uid)
        .execute(&pool)
        .await
        .expect("seed session");
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
        )
        .bind(format!("th-{session}"))
        .bind(&session)
        .bind(pinned_prov)
        .execute(&pool)
        .await
        .expect("seed token");

        let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT st.account_id, a.id, a.name FROM session_tokens st \
             JOIN account_providers ap ON ap.id = st.account_id \
             JOIN accounts a ON a.id = ap.account_id \
             WHERE st.session_id = $1 \
             ORDER BY (st.revoked_at IS NULL) DESC, st.created_at DESC LIMIT 1",
        )
        .bind(&session)
        .fetch_optional(&pool)
        .await
        .expect("query");
        let (provider_id, account_id, name) = row.expect("the pinned binding resolves");
        assert_eq!(provider_id, pinned_prov);
        assert_eq!(account_id, pinned_acct);
        assert!(name.starts_with("pinned-"), "the owner's other account must not surface: {name}");

        sqlx::query("DELETE FROM session_tokens WHERE session_id = $1")
            .bind(&session)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&session).execute(&pool).await.ok();
        for (_, acct, prov) in providers {
            sqlx::query("DELETE FROM account_providers WHERE id = $1")
                .bind(prov)
                .execute(&pool)
                .await
                .ok();
            sqlx::query("DELETE FROM accounts WHERE id = $1").bind(acct).execute(&pool).await.ok();
        }
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }
}
