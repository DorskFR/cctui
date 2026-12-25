use super::credentials::Account;
use super::mint::session_id_for_token;
use cctui_proto::api::soft_limit::SoftLimits;

use uuid::Uuid;

use super::credentials::CredentialContext;
pub use cctui_server_kernel::accounts_types::merge_session_budget;
use cctui_server_kernel::live_sessions_predicate;

/// Host resources for durable gateway limits and transient orphan protection.
pub trait LimitContext: CredentialContext {
    fn limit_bus(&self) -> &cctui_server_kernel::bus::Bus;
    fn session_usd_budgets(&self) -> &dashmap::DashMap<String, f64>;
    fn orphan_spam(&self) -> &OrphanSpamMap;
}

/// A fingerprint's orphan rejection window and temporary block.
#[derive(Clone)]
pub struct OrphanSpam {
    pub count: u32,
    pub window_start: std::time::Instant,
    pub blocked_until: Option<std::time::Instant>,
}

/// Durable key for a soft-limit block.
///
/// Marked [`cctui_proto::api::soft_limit::SESSION_SCOPE_PREFIX`] when the blocking
/// cap came from the child's own budget rather than the account configuration:
/// raising an account cap must not lift it.
#[must_use]
pub fn durable_block_key(account: &SoftLimits, effective: &SoftLimits, key: &str) -> String {
    let usd = cctui_proto::api::soft_limit::KEY_SESSION_USD;
    let cap_of = |c: &SoftLimits| c.limits.get(usd).and_then(|l| l.cap_usd);
    if key == usd && cap_of(effective) != cap_of(account) {
        return format!("{}{key}", cctui_proto::api::soft_limit::SESSION_SCOPE_PREFIX);
    }
    key.to_owned()
}

/// Whether a durable block key names the session's own budget, which no other
/// account lifts.
#[must_use]
pub fn is_own_budget(durable_key: &str) -> bool {
    durable_key.starts_with(cctui_proto::api::soft_limit::SESSION_SCOPE_PREFIX)
}

/// The refusal text for a block recorded under `block_key`.
///
/// The agent reads it, so a spent budget of its own names whose limit it is and
/// who decides about more, not a way around it.
#[must_use]
pub fn refusal_text(block_key: &str, reason: String) -> String {
    if !is_own_budget(block_key) {
        return reason;
    }
    format!(
        "{reason}. This is the budget this session was started with, not a limit of the account, \
         so another account does not help. Whoever started the session decides about more."
    )
}

/// The account's soft limits with any per-session `CctuiAgent` budget applied.
///
/// The map knows only the children this process started since it came up; any
/// other child's budget is read from its spawn record.
pub async fn session_budget_limits(
    state: &impl LimitContext,
    acct: &Account,
    session_token: &str,
) -> SoftLimits {
    let budget = match budget_in_memory(state, session_token).await {
        Some(budget) => Some(budget),
        None => recorded_budget(state, session_token).await,
    };
    merge_session_budget(&acct.soft_limits, budget)
}

async fn budget_in_memory(state: &impl LimitContext, session_token: &str) -> Option<f64> {
    if state.session_usd_budgets().is_empty() {
        return None;
    }
    let session_id = session_id_for_token(state, session_token).await?;
    state.session_usd_budgets().get(&session_id).map(|b| *b)
}

async fn recorded_budget(state: &impl LimitContext, session_token: &str) -> Option<f64> {
    let hash = cctui_server_kernel::auth::sha256_hex(session_token);
    cctui_server_kernel::store::spawn_capabilities::budget_by_token_hash(state.pool(), &hash)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading a child's budget failed; only account limits apply");
            None
        })
}

/// Resolve a session token to its `(session_id, account_name)`.
///
/// Used by the
/// soft-limit signalling path to tag the per-session WS event with the
/// human account name (the `Account` struct carries no name). `None` for
/// unknown/revoked tokens.
pub async fn session_and_account_name_for_token(
    state: &impl LimitContext,
    session_token: &str,
) -> Option<(String, String)> {
    let hash = cctui_server_kernel::auth::sha256_hex(session_token);
    sqlx::query_as::<_, (String, String)>(
        "SELECT t.session_id, a.name \
         FROM session_tokens t \
         JOIN account_providers ap ON ap.id = t.account_id \
         JOIN accounts a ON a.id = ap.account_id \
         WHERE t.token_hash = $1 AND t.revoked_at IS NULL",
    )
    .bind(&hash)
    .fetch_optional(state.pool())
    .await
    .ok()
    .flatten()
}

/// Set the durable block on the session row, reporting whether it changed.
/// `false` means the row already carried this reason — another pod, or this
/// one, has already announced the episode.
async fn mark_block_row(
    pool: &sqlx::PgPool,
    session_id: &str,
    reason: &str,
    key: &str,
) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(concat!(
        "UPDATE sessions SET soft_limit_reason = $2, soft_limit_key = $3 \
             WHERE id = $1 AND ",
        live_sessions_predicate!(),
        " AND (soft_limit_reason IS DISTINCT FROM $2 \
                   OR soft_limit_key IS DISTINCT FROM $3)"
    ))
    .bind(session_id)
    .bind(reason)
    .bind(key)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Drop the durable block on a session row, reporting whether it was set.
async fn clear_block_row(pool: &sqlx::PgPool, session_id: &str) -> Result<bool, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE sessions SET soft_limit_reason = NULL, soft_limit_key = NULL \
         WHERE id = $1 AND soft_limit_reason IS NOT NULL",
    )
    .bind(session_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Drop the durable block on whatever session `token_hash` is bound to,
/// returning the session id when one was actually cleared.
async fn clear_block_row_for_token(
    pool: &sqlx::PgPool,
    token_hash: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "UPDATE sessions SET soft_limit_reason = NULL, soft_limit_key = NULL \
         WHERE soft_limit_reason IS NOT NULL AND id = ( \
             SELECT session_id FROM session_tokens \
             WHERE token_hash = $1 AND revoked_at IS NULL) \
         RETURNING id",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

/// Record a soft-limit block against a session and broadcast it.
///
/// Idempotent per block episode, across replicas: the UPDATE only touches a row
/// whose reason actually changes, so the first refused passthrough emits
/// [`cctui_proto::ws::ServerEvent::SoftLimitReached`] and the worker's repeated Retry-After
/// retries (still blocked) are no-ops on any pod. The webui shows the banner;
/// the matching clear arrives from [`clear_soft_limit_block`] on the next
/// success or an account switch.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, account_id = %account_id)
)]
pub async fn mark_soft_limit_block(
    state: &impl LimitContext,
    session_id: &str,
    account_id: Uuid,
    account_name: &str,
    reason: &str,
    block_key: &str,
    retry_after_secs: i64,
) {
    if session_id.is_empty() {
        return;
    }
    // Persist a durable block on the session row so the classifier drives the
    // session to `Bucket::Blocked` (✋ needs input) and the block survives a
    // resubscribe. The stored reason is an actionable "continue on
    // another account" hint, unless the session spent its own budget;
    // `list_sessions` reads it. Idempotent (overwrite),
    // and never clobbers the churning daemon `tempo`/`agent_state` signals.
    let own_budget = is_own_budget(block_key);
    let needs = if own_budget {
        "this session's own budget is spent".to_owned()
    } else {
        format!("switch account: {account_name} rate-limited")
    };
    let changed = match mark_block_row(state.pool(), session_id, &needs, block_key).await {
        Ok(changed) => changed,
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "failed to persist soft-limit block");
            false
        }
    };
    if changed {
        state.limit_bus().publish_server(cctui_proto::ws::ServerEvent::SoftLimitReached {
            session_id: session_id.to_owned(),
            account_id,
            account_name: account_name.to_owned(),
            reason: reason.to_owned(),
            retry_after_secs,
            own_budget,
        });
        cctui_server_kernel::events::record(
            state.pool(),
            state.limit_bus(),
            cctui_server_kernel::events::Event::new(
                cctui_server_kernel::events::kind::SYSTEM_ACCOUNT_LIMIT_REACHED,
                cctui_server_kernel::events::Actor::System,
            )
            .severity(cctui_server_kernel::events::Severity::Warn)
            .session(session_id)
            .detail(serde_json::json!({
                "account_id": account_id,
                "account_name": account_name,
                "reason": reason,
                "retry_after_secs": retry_after_secs,
            })),
        );
    }
}

fn record_limit_cleared(state: &impl LimitContext, session_id: &str) {
    cctui_server_kernel::events::record(
        state.pool(),
        state.limit_bus(),
        cctui_server_kernel::events::Event::new(
            cctui_server_kernel::events::kind::SYSTEM_ACCOUNT_LIMIT_CLEARED,
            cctui_server_kernel::events::Actor::System,
        )
        .session(session_id),
    );
}

/// Clear a session's soft-limit block and broadcast the dismissal.
///
/// The session row is the only source of truth: the UPDATE reports whether it
/// really flipped, so exactly one pod emits [`cctui_proto::ws::ServerEvent::SoftLimitCleared`]
/// however many replicas race, and a block set before a rollout still clears.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn clear_soft_limit_block(state: &impl LimitContext, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    match clear_block_row(state.pool(), session_id).await {
        Ok(true) => announce_cleared(state, session_id),
        Ok(false) => {}
        Err(e) => tracing::warn!(%session_id, error = %e, "failed to clear soft-limit block"),
    }
}

/// [`clear_soft_limit_block`], unless the session is blocked under another key
/// than `key` by now.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn clear_soft_limit_block_under(state: &impl LimitContext, session_id: &str, key: &str) {
    let cleared = sqlx::query(
        "UPDATE sessions SET soft_limit_reason = NULL, soft_limit_key = NULL \
         WHERE id = $1 AND soft_limit_reason IS NOT NULL AND soft_limit_key = $2",
    )
    .bind(session_id)
    .bind(key)
    .execute(state.pool())
    .await;
    match cleared {
        Ok(done) if done.rows_affected() > 0 => announce_cleared(state, session_id),
        Ok(_) => {}
        Err(e) => tracing::warn!(%session_id, error = %e, "failed to clear soft-limit block"),
    }
}

fn announce_cleared(state: &impl LimitContext, session_id: &str) {
    state.limit_bus().publish_server(cctui_proto::ws::ServerEvent::SoftLimitCleared {
        session_id: session_id.into(),
    });
    record_limit_cleared(state, session_id);
}

/// Clear whatever session a gateway token is bound to, in one statement.
///
/// The success path runs on every proxied 2xx, so it resolves the token inside
/// the UPDATE rather than paying a separate lookup per request.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn clear_soft_limit_block_for_token(state: &impl LimitContext, session_token: &str) {
    let hash = cctui_server_kernel::auth::sha256_hex(session_token);
    match clear_block_row_for_token(state.pool(), &hash).await {
        Ok(Some(session_id)) => {
            record_limit_cleared(state, &session_id);
            state
                .limit_bus()
                .publish_server(cctui_proto::ws::ServerEvent::SoftLimitCleared { session_id });
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "failed to clear soft-limit block"),
    }
}

/// Record that a session token was just presented at the gateway.
///
/// The UI
/// can distinguish an account-bound session whose worker actually routes here
/// from one silently riding ambient creds. Fire-and-forget + self-throttling
/// (skips a write when stamped within the last minute) to stay off the
/// passthrough hot path. `token_fp` is the sha256 hex == `session_tokens.token_hash`.
pub fn note_token_used(state: &impl LimitContext, token_fp: &str) {
    let pool = state.pool().clone();
    let hash = token_fp.to_owned();
    tokio::spawn(async move {
        let _ = cctui_server_kernel::store::tokens::stamp_last_used(&pool, &hash).await;
    });
}

/// Persist a rejected credential through the shared execution service.
pub fn flag_account_reauth(state: &impl LimitContext, account_id: Uuid, reason: &str) {
    super::health::flag_account_reauth(state, account_id, reason);
}

/// Clear the shared credential rejection flag after an upstream success.
pub fn clear_account_reauth(state: &impl LimitContext, account_id: Uuid) {
    super::health::clear_account_reauth(state, account_id);
}

/// Resolve the session token (the upstream bearer the worker sent) to its
/// account. Returns `None` for unknown/revoked tokens.
/// Env-tunable thresholds for the orphan-token spam guard. Parsed once.
pub struct OrphanSpamCfg {
    /// Unresolved 401s within `window` before a fingerprint is blocked.
    threshold: u32,
    /// Counting window.
    window: std::time::Duration,
    /// How long a flagged fingerprint stays blocked (DB lookups skipped).
    block: std::time::Duration,
}

pub static ORPHAN_SPAM_CFG: std::sync::LazyLock<OrphanSpamCfg> = std::sync::LazyLock::new(|| {
    fn env_u64(name: &str, default: u64) -> u64 {
        std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    OrphanSpamCfg {
        threshold: u32::try_from(env_u64("CCTUI_GATEWAY_SPAM_THRESHOLD", 10)).unwrap_or(10),
        window: std::time::Duration::from_secs(env_u64("CCTUI_GATEWAY_SPAM_WINDOW_SECS", 60)),
        block: std::time::Duration::from_secs(env_u64("CCTUI_GATEWAY_SPAM_BLOCK_SECS", 300)),
    }
});

pub type OrphanSpamMap = dashmap::DashMap<String, OrphanSpam>;

/// True if this token fingerprint is currently blocked as a spamming orphan.
/// Pure in-memory check — no DB — so blocked orphans cost ~nothing.
pub fn orphan_is_blocked(state: &impl LimitContext, token_fp: &str) -> bool {
    orphan_is_blocked_at(state.orphan_spam(), token_fp, std::time::Instant::now())
}

#[must_use]
pub fn orphan_is_blocked_at(map: &OrphanSpamMap, token_fp: &str, now: std::time::Instant) -> bool {
    let Some(entry) = map.get(token_fp) else { return false };
    matches!(entry.blocked_until, Some(until) if until > now)
}

/// Drop a token fingerprint from the in-memory orphan-spam state.
///
/// Called after a successful rebind/mint that reuses an existing token string:
/// the fingerprint may have been blocked while the binding was broken (an
/// unresolvable token 401s its way past the threshold), and since a rebind
/// repoints the SAME token string, the block would otherwise keep dropping a
/// NOW-VALID token's requests for the remainder of the block window (up to
/// 300s). Clearing re-enables the DB lookup immediately. Idempotent.
pub fn clear_orphan_fingerprint(map: &OrphanSpamMap, token_fp: &str) {
    map.remove(token_fp);
}

/// Clear the orphan-spam block for every live token of `session_id`.
///
/// The explicit account-switch path (`sessions::switch_account`) rebinds token
/// rows by session id without the token plaintext in hand;
/// `session_tokens.token_hash` IS the fingerprint the spam guard keys on (both
/// are the sha256 hex of the token string), so clearing by stored hash needs no
/// token material. Best-effort: a failed lookup just leaves the block to
/// expire on its own.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn clear_orphan_block_for_session(state: &impl LimitContext, session_id: &str) {
    let hashes: Vec<String> =
        cctui_server_kernel::store::tokens::token_hashes_by_session(state.pool(), session_id)
            .await
            .unwrap_or_default();
    for hash in &hashes {
        clear_orphan_fingerprint(state.orphan_spam(), hash);
    }
}

/// Record an unresolvable-token 401 and, once a fingerprint crosses the spam
/// threshold within the window, flag it as a blocked orphan and log LOUDLY.
pub fn note_orphan_401(state: &impl LimitContext, token_fp: &str) {
    let cfg = &*ORPHAN_SPAM_CFG;
    let fp_short: String = token_fp.chars().take(12).collect();
    let (count, newly_blocked) = bump_orphan_401(
        state.orphan_spam(),
        token_fp,
        std::time::Instant::now(),
        cfg.threshold,
        cfg.window,
        cfg.block,
    );

    if newly_blocked {
        tracing::error!(
            stage = "session-token",
            token_fp = %fp_short,
            count,
            block_secs = cfg.block.as_secs(),
            "🔴 GATEWAY ORPHAN SPAM: unresolvable session token exceeded {} 401s in {}s — \
             blocking fingerprint for {}s; subsequent requests dropped before any DB lookup. \
             A zombie worker lost its session→account binding; resume or kill it.",
            cfg.threshold,
            cfg.window.as_secs(),
            cfg.block.as_secs(),
        );
    } else {
        tracing::warn!(
            stage = "session-token",
            token_fp = %fp_short,
            count,
            "gateway 401: session token not resolvable (orphan worker retrying)"
        );
    }
}

/// Pure sliding-window counter. Returns `(count_in_window, newly_blocked)` where
/// `newly_blocked` is true only on the transition that flags the fingerprint.
// Recording the rejection is useful even when the caller ignores the counters.
#[allow(clippy::must_use_candidate)]
pub fn bump_orphan_401(
    map: &OrphanSpamMap,
    token_fp: &str,
    now: std::time::Instant,
    threshold: u32,
    window: std::time::Duration,
    block: std::time::Duration,
) -> (u32, bool) {
    if map.len() >= ORPHAN_SWEEP_AT && orphan_sweep_due(now) {
        sweep_orphan_spam(map, now, window);
    }
    let mut entry = map.entry(token_fp.to_string()).or_insert_with(|| OrphanSpam {
        count: 0,
        window_start: now,
        blocked_until: None,
    });

    // Roll the window over once it elapses (also clears an expired block).
    if now.duration_since(entry.window_start) > window {
        entry.count = 0;
        entry.window_start = now;
        entry.blocked_until = None;
    }
    entry.count += 1;
    let count = entry.count;

    let newly_blocked = count >= threshold && entry.blocked_until.is_none();
    if newly_blocked {
        entry.blocked_until = Some(now + block);
    }
    drop(entry);
    (count, newly_blocked)
}

const ORPHAN_SWEEP_AT: usize = 1024;
const ORPHAN_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

fn orphan_sweep_due(now: std::time::Instant) -> bool {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if last.is_some_and(|t| now.saturating_duration_since(t) < ORPHAN_SWEEP_EVERY) {
        return false;
    }
    *last = Some(now);
    true
}

/// Evict fingerprints whose window and block have both lapsed.
pub fn sweep_orphan_spam(
    map: &OrphanSpamMap,
    now: std::time::Instant,
    window: std::time::Duration,
) {
    map.retain(|_, e| {
        now.duration_since(e.window_start) <= window
            || matches!(e.blocked_until, Some(until) if until > now)
    });
}

#[cfg(test)]
mod tests {
    use super::{clear_block_row, clear_block_row_for_token, durable_block_key, mark_block_row};
    use cctui_proto::api::soft_limit::{KEY_SESSION_USD, SESSION_SCOPE_PREFIX, SoftLimits};

    #[test]
    fn a_child_budget_block_is_marked_session_scoped() {
        let account = SoftLimits::from_json(Some(&serde_json::json!({
            "session_usd": {"cap_usd": 10.0}
        })));
        let from_budget = super::merge_session_budget(&account, Some(2.0));
        assert_eq!(
            durable_block_key(&account, &from_budget, KEY_SESSION_USD),
            format!("{SESSION_SCOPE_PREFIX}{KEY_SESSION_USD}"),
            "a tighter child budget owns the block, not the account"
        );
        assert_eq!(
            durable_block_key(&account, &account, KEY_SESSION_USD),
            KEY_SESSION_USD,
            "the account's own session_usd cap stays account-scoped"
        );
        assert_eq!(durable_block_key(&account, &from_budget, "session"), "session");
        let key_of = |budget| {
            let effective = super::merge_session_budget(&account, Some(budget));
            durable_block_key(&account, &effective, KEY_SESSION_USD)
        };
        assert!(super::is_own_budget(&key_of(2.0)));
        assert!(!super::is_own_budget(&key_of(20.0)), "the account's cap is the lower one");
    }

    #[test]
    fn a_spent_budget_says_whose_limit_it_is() {
        let reason = "cctui soft limit: Session spend at $2.10 (cap $2.00)";
        let own = format!("{SESSION_SCOPE_PREFIX}{KEY_SESSION_USD}");
        let text = super::refusal_text(&own, reason.to_owned());
        assert!(text.starts_with(reason), "{text}");
        assert!(text.contains("budget this session was started with"), "{text}");
        for key in [KEY_SESSION_USD, "session"] {
            assert_eq!(super::refusal_text(key, reason.to_owned()), reason);
        }
    }

    /// DB-gated: a block this process never observed — set by the other replica,
    /// or before a rollout — must still clear through both paths, and each write
    /// must report the transition exactly once so only one pod broadcasts.
    #[tokio::test]
    async fn a_block_no_process_remembers_still_clears() {
        let Some(url) =
            cctui_server_kernel::test_support::db_url("a_block_no_process_remembers_still_clears")
        else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");

        let uid = uuid::Uuid::new_v4();
        let acct = uuid::Uuid::new_v4();
        let prov = uuid::Uuid::new_v4();
        let session_id = format!("soft-limit-{uid}");
        let token_hash = format!("th-{uid}");
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("soft-limit-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .expect("seed user");
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $3)")
            .bind(acct)
            .bind(uid)
            .bind(format!("soft-limit-acct-{uid}"))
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
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, user_id, status) \
             VALUES ($1, 'm1', '/w', $2, 'active')",
        )
        .bind(&session_id)
        .bind(uid)
        .execute(&pool)
        .await
        .expect("seed session");
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
        )
        .bind(&token_hash)
        .bind(&session_id)
        .bind(prov)
        .execute(&pool)
        .await
        .expect("seed token");

        let reason = "switch account: personal rate-limited";
        assert!(
            mark_block_row(&pool, &session_id, reason, "session").await.unwrap(),
            "the first mark is the transition"
        );
        assert!(
            !mark_block_row(&pool, &session_id, reason, "session").await.unwrap(),
            "a retry against the same block must not re-announce it"
        );

        assert_eq!(
            clear_block_row_for_token(&pool, &token_hash).await.unwrap().as_deref(),
            Some(session_id.as_str()),
            "a 2xx must clear a block this pod never set"
        );
        assert!(
            clear_block_row_for_token(&pool, &token_hash).await.unwrap().is_none(),
            "the clear must announce once, not on every later success"
        );

        mark_block_row(&pool, &session_id, reason, "session").await.unwrap();
        assert!(
            clear_block_row(&pool, &session_id).await.unwrap(),
            "raising the cap must clear a block this pod never set"
        );
        assert!(!clear_block_row(&pool, &session_id).await.unwrap(), "already clear");

        sqlx::query("DELETE FROM session_tokens WHERE session_id = $1")
            .bind(&session_id)
            .execute(&pool)
            .await
            .expect("cleanup tokens");
        sqlx::query("DELETE FROM sessions WHERE user_id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .expect("cleanup sessions");
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .expect("cleanup");
    }

    /// A child's budget outlives the process that started it, and its session's end.
    #[tokio::test]
    async fn a_child_keeps_its_budget_in_a_process_that_did_not_start_it() {
        use crate::gateway::credentials::resolve_account;
        use crate::gateway::mint::mint_env_for_account;
        use cctui_proto::api::SpawnCapability;
        use cctui_server_kernel::store::{spawn_capabilities, tokens};

        cctui_server_kernel::test_support::with_isolated_database(
            "child_budget",
            |pool| async move {
                cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
                let (uid, child) =
                    cctui_server_kernel::test_support::seed_session(&pool, "child-budget").await;
                let acct: uuid::Uuid = sqlx::query_scalar(
                    "INSERT INTO accounts (user_id, name) VALUES ($1, 'priced') RETURNING id",
                )
                .bind(uid)
                .fetch_one(&pool)
                .await
                .unwrap();
                let provider: uuid::Uuid = sqlx::query_scalar(
                    "INSERT INTO account_providers (user_id, account_id, provider, auth_scheme) \
                 VALUES ($1, $2, 'fireworks', 'bearer') RETURNING id",
                )
                .bind(uid)
                .bind(acct)
                .fetch_one(&pool)
                .await
                .unwrap();
                let granted =
                    SpawnCapability::machine_default().inherited("parent", Some(5.0), None);
                spawn_capabilities::upsert(&pool, &child, &granted).await.unwrap();

                let host = crate::test_host::Host::new(pool.clone());
                let cap_of = async |session: &str| {
                    let env =
                        mint_env_for_account(&host, provider, "fireworks", session, Some(uid))
                            .await
                            .unwrap();
                    let token = &env["FIREWORKS_API_KEY"];
                    let acct = resolve_account(&host, token).await.unwrap().unwrap();
                    let limits = super::session_budget_limits(&host, &acct, token).await;
                    limits.limits.get(KEY_SESSION_USD).and_then(|l| l.cap_usd)
                };
                assert_eq!(cap_of(&child).await, Some(5.0));
                tokens::revoke_by_session(&pool, &child).await.unwrap();
                assert_eq!(cap_of(&child).await, Some(5.0), "a resumed child keeps it");

                let root = SpawnCapability {
                    max_budget_usd: Some(2.0),
                    ..SpawnCapability::machine_default()
                };
                spawn_capabilities::upsert(&pool, "root", &root).await.unwrap();
                assert_eq!(
                    cap_of("root").await,
                    None,
                    "a ceiling for children is not its own budget"
                );
            },
        )
        .await;
    }

    #[test]
    fn expired_orphan_fingerprints_are_swept() {
        use super::{OrphanSpamMap, bump_orphan_401, sweep_orphan_spam};
        use std::time::{Duration, Instant};
        let map = OrphanSpamMap::new();
        let window = Duration::from_mins(1);
        let block = Duration::from_mins(5);
        let t0 = Instant::now();
        for i in 0..10_000 {
            bump_orphan_401(&map, &format!("fp-{i}"), t0, 1, window, block);
        }
        assert_eq!(map.len(), 10_000);
        sweep_orphan_spam(&map, t0 + Duration::from_mins(2), window);
        assert_eq!(map.len(), 10_000, "blocks still live");
        sweep_orphan_spam(&map, t0 + block + Duration::from_secs(1), window);
        assert!(map.is_empty());
    }

    #[test]
    fn bump_sweeps_once_the_map_is_large() {
        use super::{ORPHAN_SWEEP_AT, OrphanSpamMap, bump_orphan_401};
        use std::time::{Duration, Instant};
        let map = OrphanSpamMap::new();
        let window = Duration::from_mins(1);
        let block = Duration::from_mins(5);
        let t0 = Instant::now();
        for i in 0..ORPHAN_SWEEP_AT {
            bump_orphan_401(&map, &format!("fp-{i}"), t0, 100, window, block);
        }
        bump_orphan_401(&map, "fresh", t0 + Duration::from_secs(61), 100, window, block);
        assert_eq!(map.len(), 1);
    }
}
