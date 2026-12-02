//! Dispatch grants, request normalization and execution policy enforcement.
use crate::store::dispatch_policies as store;
use axum::Json;
use axum::http::StatusCode;
use cctui_proto::api::admin::{ContextPackGrant, DispatchPolicy, DispatchPolicyRules};
use cctui_proto::api::{ApiError, DispatchRequest};
use std::fmt;
use uuid::Uuid;

fn clean_list(list: &mut Vec<String>) {
    for s in list.iter_mut() {
        *s = s.trim().to_owned();
    }
    list.retain(|s| !s.is_empty());
    list.sort_unstable();
    list.dedup();
}

fn clean_opt(v: &mut Option<String>) {
    *v = v.take().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
}

/// Whether the worker would split a `#subdir` or a path `@ref` out of `url`.
#[must_use]
fn url_embeds_pin(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    url.contains('#') || rest.split_once('/').is_some_and(|(_, path)| path.contains('@'))
}

/// Trim and dedup every list; a pack needs a name and a url, and names are
/// unique.
pub fn normalize(rules: &mut DispatchPolicyRules) -> Result<(), String> {
    clean_list(&mut rules.dispatchers);
    clean_list(&mut rules.profiles);
    clean_list(&mut rules.adapters);
    clean_list(&mut rules.models);
    clean_list(&mut rules.identities);
    if let Some(bad) = rules.identities.iter().find(|i| !valid_identity(i)) {
        return Err(format!("{bad:?} is not an identity (lowercase letters, digits, `-`, 1-32)"));
    }
    for pack in &mut rules.context_packs {
        pack.name = pack.name.trim().to_owned();
        pack.url = pack.url.trim().to_owned();
        clean_opt(&mut pack.git_ref);
        clean_opt(&mut pack.subdir);
        if pack.name.is_empty() || pack.url.is_empty() {
            return Err("a context pack needs a name and a url".into());
        }
        if url_embeds_pin(&pack.url) {
            return Err(format!(
                "context pack {:?}: set git_ref/subdir instead of `@`/`#` in the url",
                pack.name
            ));
        }
    }
    let mut names: Vec<&str> = rules.context_packs.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    if names.windows(2).any(|w| w[0] == w[1]) {
        return Err("context pack names must be unique".into());
    }
    for (label, limit) in [
        ("max_timeout_minutes", rules.max_timeout_minutes),
        ("max_concurrent", rules.max_concurrent),
        ("daily_cap", rules.daily_cap),
    ] {
        if limit == Some(0) {
            return Err(format!("{label} must be positive or unset"));
        }
    }
    Ok(())
}

/// The policy dimension a dispatch failed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Dispatcher,
    Profile,
    Adapter,
    Model,
    ContextPack,
    Egress,
    Timeout,
    Concurrency,
    DailyCap,
    Identity,
}

impl Rule {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Dispatcher => "dispatcher",
            Self::Profile => "profile",
            Self::Adapter => "adapter",
            Self::Model => "model",
            Self::ContextPack => "context_pack",
            Self::Egress => "egress",
            Self::Timeout => "max_timeout_minutes",
            Self::Concurrency => "max_concurrent",
            Self::DailyCap => "daily_cap",
            Self::Identity => "identity",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub rule: Rule,
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "dispatch policy violated ({}): {}", self.rule.as_str(), self.detail)
    }
}

fn violation(rule: Rule, detail: impl Into<String>) -> Violation {
    Violation { rule, detail: detail.into() }
}

fn payload_str<'a>(payload: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn env_str<'a>(payload: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    payload
        .get("env")
        .and_then(|e| e.get(key))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn check_listed(rule: Rule, allowed: &[String], value: Option<&str>) -> Result<(), Violation> {
    if allowed.is_empty() {
        return Ok(());
    }
    let Some(value) = value else {
        return Err(violation(
            rule,
            format!("the payload names no {}; allowed: [{}]", rule.as_str(), allowed.join(", ")),
        ));
    };
    if allowed.iter().any(|a| a == value) {
        return Ok(());
    }
    Err(violation(rule, format!("{value:?} is not allowed; allowed: [{}]", allowed.join(", "))))
}

fn pack_matches(grant: &ContextPackGrant, payload: &serde_json::Value) -> bool {
    let pinned = |pin: Option<&String>, key: &str| {
        pin.is_none_or(|want| env_str(payload, key) == Some(want.as_str()))
    };
    env_str(payload, "CONTEXT_PACK_URL") == Some(grant.url.as_str())
        && pinned(grant.git_ref.as_ref(), "CONTEXT_PACK_REF")
        && pinned(grant.subdir.as_ref(), "CONTEXT_PACK_SUBDIR")
}

fn check_context_pack(
    allowed: &[ContextPackGrant],
    payload: &serde_json::Value,
) -> Result<(), Violation> {
    if allowed.is_empty() {
        return Ok(());
    }
    let Some(url) = env_str(payload, "CONTEXT_PACK_URL") else {
        let stray = ["CONTEXT_PACK_REF", "CONTEXT_PACK_SUBDIR"]
            .into_iter()
            .find(|k| env_str(payload, k).is_some());
        return stray.map_or(Ok(()), |k| {
            Err(violation(Rule::ContextPack, format!("`{k}` needs a CONTEXT_PACK_URL")))
        });
    };
    if allowed.iter().any(|g| pack_matches(g, payload)) {
        return Ok(());
    }
    let names: Vec<&str> = allowed.iter().map(|g| g.name.as_str()).collect();
    Err(violation(
        Rule::ContextPack,
        format!("{url:?} matches no allowed pack; allowed: [{}]", names.join(", ")),
    ))
}

/// Refuse caller env that redirects egress or, under a model list, the model.
///
/// The server mints its own `*_BASE_URL` after this check.
pub fn check_env_keys(
    rules: &DispatchPolicyRules,
    payload: &serde_json::Value,
) -> Result<(), Violation> {
    let Some(env) = payload.get("env").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for key in env.keys() {
        let upper = key.to_ascii_uppercase();
        if upper.ends_with("_BASE_URL") || upper.starts_with("WORKER_NET_") {
            return Err(violation(Rule::Egress, format!("payload env `{key}` is reserved")));
        }
        if !rules.models.is_empty() && upper.ends_with("_MODEL") {
            return Err(violation(
                Rule::Model,
                format!("payload env `{key}` would override the model"),
            ));
        }
    }
    Ok(())
}

/// The request-shape rules: every listed dimension and the timeout ceiling.
/// A request without a timeout is given the ceiling rather than refused.
pub fn check_rules(
    rules: &DispatchPolicyRules,
    req: &mut DispatchRequest,
) -> Result<(), Violation> {
    check_listed(Rule::Dispatcher, &rules.dispatchers, Some(req.dispatcher.trim()))?;
    check_listed(Rule::Profile, &rules.profiles, payload_str(&req.payload, "profile"))?;
    let adapter = crate::dispatch::payload_adapter(&req.payload).unwrap_or("claude-code");
    check_listed(Rule::Adapter, &rules.adapters, Some(adapter))?;
    check_listed(Rule::Model, &rules.models, payload_str(&req.payload, "model"))?;
    if let Some(codex_model) = payload_str(&req.payload, "codex_model") {
        check_listed(Rule::Model, &rules.models, Some(codex_model))?;
    }
    check_env_keys(rules, &req.payload)?;
    check_context_pack(&rules.context_packs, &req.payload)?;
    if let Some(max) = rules.max_timeout_minutes {
        match req.timeout {
            Some(t) if t > max => {
                return Err(violation(
                    Rule::Timeout,
                    format!("timeout {t} exceeds the allowed {max} minutes"),
                ));
            }
            Some(_) => {}
            None => req.timeout = Some(max),
        }
    }
    Ok(())
}

/// A task identity names whose credentials the guard-proxy injects and lands in
/// pod annotations and secret-ref paths, so it is a short lowercase slug.
#[must_use]
pub fn valid_identity(identity: &str) -> bool {
    (1..=32).contains(&identity.len())
        && identity.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Refuse a malformed payload `identity` (400) or one the caller may not select (403).
///
/// A non-empty `granted` list (the caller's policy) is the only set it may
/// select, on any dispatcher; without one, only the admin token or the
/// dispatcher's owner selects.
///
/// The identity selects whose signing key and service tokens the worker acts with.
pub fn check_identity(
    caller: Option<Uuid>,
    dispatcher_owner: Option<Uuid>,
    granted: &[String],
    payload: &serde_json::Value,
) -> Result<(), (StatusCode, Violation)> {
    let identity = match payload.get("identity") {
        None | Some(serde_json::Value::Null) => return Ok(()),
        Some(serde_json::Value::String(s)) if s.is_empty() => return Ok(()),
        Some(serde_json::Value::String(s)) => s.as_str(),
        Some(_) => {
            return Err((
                StatusCode::BAD_REQUEST,
                violation(Rule::Identity, "the payload identity must be a string"),
            ));
        }
    };
    if !valid_identity(identity) {
        return Err((
            StatusCode::BAD_REQUEST,
            violation(
                Rule::Identity,
                format!("{identity:?} is not an identity (lowercase letters, digits, `-`, 1-32)"),
            ),
        ));
    }
    if !granted.is_empty() {
        if granted.iter().any(|g| g == identity) {
            return Ok(());
        }
        return Err((
            StatusCode::FORBIDDEN,
            violation(
                Rule::Identity,
                format!("{identity:?} is not allowed; allowed: [{}]", granted.join(", ")),
            ),
        ));
    }
    if caller.is_none_or(|uid| dispatcher_owner == Some(uid)) {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        violation(Rule::Identity, "only the dispatcher's owner may select a task identity"),
    ))
}

fn forbidden(v: &Violation) -> (StatusCode, Json<ApiError>) {
    (StatusCode::FORBIDDEN, Json(ApiError { error: v.to_string() }))
}

fn lookup_failed(what: &str, e: &sqlx::Error) -> (StatusCode, Json<ApiError>) {
    tracing::error!(error = %e, "dispatch policy {what} lookup failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiError { error: "could not evaluate dispatch policy".into() }),
    )
}

/// Load `user_id`'s policy and refuse the dispatch with a 403 naming the rule
/// it breaks. `Ok(None)` means the user has no policy and nothing was checked.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "enforce", user_id = %user_id),
)]
pub async fn enforce(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    req: &mut DispatchRequest,
) -> Result<Option<DispatchPolicy>, (StatusCode, Json<ApiError>)> {
    let Some(policy) = store::get(pool, user_id).await.map_err(|e| lookup_failed("policy", &e))?
    else {
        return Ok(None);
    };
    let dispatcher = req.dispatcher.clone();
    let refuse = |v: Violation| {
        tracing::warn!(%user_id, %dispatcher, "dispatch refused: {v}");
        forbidden(&v)
    };
    check_rules(&policy.rules, req).map_err(refuse)?;
    if let Some(max) = policy.rules.max_concurrent {
        let live = store::live_dispatches(pool, user_id)
            .await
            .map_err(|e| lookup_failed("live count", &e))?;
        if live >= i64::from(max) {
            return Err(refuse(violation(
                Rule::Concurrency,
                format!("{live} dispatched sessions are still live; the limit is {max}"),
            )));
        }
    }
    if let Some(cap) = policy.rules.daily_cap {
        let today = store::dispatches_today(pool, user_id)
            .await
            .map_err(|e| lookup_failed("daily count", &e))?;
        if today >= i64::from(cap) {
            return Err(refuse(violation(
                Rule::DailyCap,
                format!("{today} dispatches today; the daily cap is {cap}"),
            )));
        }
    }
    Ok(Some(policy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_identity_is_a_short_lowercase_slug() {
        for ok in ["acme", "zephyr-2", "a", &"x".repeat(32)] {
            assert!(valid_identity(ok), "{ok}");
        }
        for bad in ["", "Acme", "acme/x", "acme#k", "a_b", "${IDENTITY}", "é", &"x".repeat(33)] {
            assert!(!valid_identity(bad), "{bad}");
        }
    }

    #[test]
    fn only_the_dispatcher_owner_or_admin_selects_an_identity() {
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        let picked = json!({ "identity": "acme" });

        assert!(check_identity(Some(owner), Some(owner), &[], &picked).is_ok());
        assert!(check_identity(None, Some(owner), &[], &picked).is_ok(), "the admin token");
        let (status, v) = check_identity(Some(other), Some(owner), &[], &picked).unwrap_err();
        assert_eq!((status, v.rule), (StatusCode::FORBIDDEN, Rule::Identity));
        let (status, _) = check_identity(Some(other), None, &[], &picked).unwrap_err();
        assert_eq!(status, StatusCode::FORBIDDEN, "an env dispatcher has no owning user");

        for none in [json!({}), json!({ "identity": null }), json!({ "identity": "" })] {
            assert!(check_identity(Some(other), Some(owner), &[], &none).is_ok(), "{none}");
        }
    }

    #[test]
    fn a_granted_list_is_the_only_identities_anyone_bound_by_it_selects() {
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        let granted = ["acme".to_owned()];
        let pick = |identity: &str| json!({ "identity": identity });

        assert!(check_identity(Some(other), Some(owner), &granted, &pick("acme")).is_ok());
        assert!(
            check_identity(Some(other), None, &granted, &pick("acme")).is_ok(),
            "env dispatcher"
        );
        for caller in [Some(other), Some(owner)] {
            let (status, v) =
                check_identity(caller, Some(owner), &granted, &pick("zephyr")).unwrap_err();
            assert_eq!((status, v.rule), (StatusCode::FORBIDDEN, Rule::Identity));
        }
        assert!(check_identity(Some(owner), Some(owner), &granted, &pick("acme")).is_ok());
        assert!(
            check_identity(Some(owner), Some(owner), &[], &pick("zephyr")).is_ok(),
            "an empty list leaves the owner free"
        );
        assert!(check_identity(Some(other), Some(owner), &granted, &json!({})).is_ok());
    }

    #[test]
    fn normalize_trims_dedups_and_validates_identities() {
        let mut rules = DispatchPolicyRules {
            identities: vec![" zephyr ".into(), "acme".into(), "acme".into(), String::new()],
            ..Default::default()
        };
        assert_eq!(normalize(&mut rules), Ok(()));
        assert_eq!(rules.identities, ["acme", "zephyr"]);
        for bad in ["Acme", "acme/x", "${IDENTITY}"] {
            let mut rules =
                DispatchPolicyRules { identities: vec![bad.into()], ..Default::default() };
            assert!(normalize(&mut rules).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_malformed_identity_is_a_bad_request_even_for_the_owner() {
        let owner = Uuid::new_v4();
        for bad in [json!({ "identity": "acme/../x" }), json!({ "identity": 7 })] {
            let (status, v) = check_identity(Some(owner), Some(owner), &[], &bad).unwrap_err();
            assert_eq!((status, v.rule), (StatusCode::BAD_REQUEST, Rule::Identity), "{bad}");
        }
    }
}
