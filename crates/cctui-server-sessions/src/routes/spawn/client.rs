//! A start asked for with a client key: a prompt, a name and one of the models
//! its profile's account offers. The rest is what the key is bound to.

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::adapter::BootstrapFile;
use cctui_proto::api::profiles::SessionProfile;
use cctui_proto::api::{SpawnCapability, SpawnRequest, SpawnResponse};
use cctui_proto::harness_models::{ClientModels, ModelOption};
use cctui_server_kernel::accounts_types::Family;
use cctui_server_kernel::store::{client_keys, client_purge, spawn_capabilities};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use super::SpawnFailure;
use crate::auth::{AuthContext, ClientGrant, KeyKind};
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::uploads::RawUpload;

const GONE: &str = "this key's profile or machine is gone; it starts nothing any more";
const ACCOUNT_GONE: &str = "the account or pool of this key's profile is gone; its owner has to \
                            choose another";

const FIXED: &str = "this key's profile fixes the model";
const NOT_OFFERED: &str = "the account of this key's profile doesn't offer that model";

/// What a client may say of its session.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    prompt: Option<String>,
    name: Option<String>,
    model: Option<String>,
}

/// Refuses every field but these three, named or not in [`SpawnRequest`]. The
/// key's own binding may be repeated.
fn asked(raw: &str, grant: &ClientGrant) -> Result<Asked, AppError> {
    let mut fields: Map<String, Value> = serde_json::from_str(raw)
        .map_err(|e| AppError::bad_request(format!("invalid SpawnRequest JSON: {e}")))?;
    let mut text = |field: &str| match fields.remove(field) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(AppError::bad_request(format!("\"{field}\" must be a string"))),
    };
    let asked = Asked { prompt: text("prompt")?, name: text("name")?, model: text("model")? };
    let bound = [
        ("machine_id", grant.machine_id.to_string()),
        ("working_dir", grant.working_dir.clone()),
        ("profile_id", grant.profile_id.to_string()),
    ];
    for (field, value) in fields {
        let own = bound.iter().find(|(name, _)| *name == field);
        match own {
            Some((_, own)) if value.as_str() == Some(own) => {}
            Some(_) => {
                return Err(AppError::bad_request(format!(
                    "this client key is bound to another \"{field}\"; leave it out"
                )));
            }
            None => {
                return Err(AppError::bad_request(format!(
                    "a client key may not set \"{field}\"; its profile decides"
                )));
            }
        }
    }
    Ok(asked)
}

/// The name of the account or pool a profile picks, as `resolve` takes it.
#[tracing::instrument(target = "otel", skip_all)]
async fn picked(
    pool: &PgPool,
    sql: &'static str,
    id: Option<Uuid>,
) -> Result<Option<String>, AppError> {
    let Some(id) = id else { return Ok(None) };
    let name: Option<String> = sqlx::query_scalar(sql).bind(id).fetch_optional(pool).await?;
    name.map(Some).ok_or_else(|| AppError::conflict(ACCOUNT_GONE))
}

/// The model lists of the accounts that may serve `profile`: the one it names,
/// the members of its pool, or those an election may take.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn account_models(
    pool: &PgPool,
    user_id: Uuid,
    profile: &SessionProfile,
    family: Family,
) -> Result<Vec<Option<Value>>, sqlx::Error> {
    if profile.no_account {
        return Ok(Vec::new());
    }
    sqlx::query_scalar(
        "SELECT ap.models FROM account_providers ap JOIN accounts a ON a.id = ap.account_id \
          WHERE ap.family = $2 \
            AND (a.user_id = $1 OR EXISTS ( \
                SELECT 1 FROM resource_shares s \
                 WHERE s.resource_type = 'account' AND s.resource_id = a.id \
                   AND s.grantee_id = $1 AND s.revoked_at IS NULL)) \
            AND CASE \
                WHEN $3::uuid IS NOT NULL THEN a.id = $3 \
                WHEN $4::uuid IS NOT NULL THEN a.pool_eligible AND a.id IN ( \
                    SELECT account_id FROM account_pool_members WHERE pool_id = $4) \
                ELSE a.pool_eligible END \
          ORDER BY lower(a.name)",
    )
    .bind(user_id)
    .bind(family.label())
    .bind(profile.account_id)
    .bind(profile.pool_id)
    .fetch_all(pool)
    .await
}

/// The harness's own `list` and what the accounts name themselves. An account
/// with models of its own serves no others, so where all have some, the
/// harness's list is left out.
fn offered(
    list: Vec<ModelOption>,
    accounts: &[Option<Value>],
    family: Option<Family>,
) -> Vec<ModelOption> {
    let named = |models: &Option<Value>| -> Vec<ModelOption> {
        let text = |e: &Value, key: &str| {
            e.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        };
        let entries = models.as_ref().and_then(Value::as_array).into_iter().flatten();
        entries
            .filter_map(|e| {
                let v = text(e, "model")?;
                let label = text(e, "label").unwrap_or_else(|| v.clone());
                Some(ModelOption { v, label, hint: None, disabled: false })
            })
            .collect()
    };
    let own: Vec<Vec<ModelOption>> = accounts.iter().map(named).collect();
    let closed = !family.is_some_and(Family::is_metered)
        && !own.is_empty()
        && own.iter().all(|models| !models.is_empty());
    let mut all: Vec<ModelOption> = Vec::new();
    let list = if closed { Vec::new() } else { list };
    for option in list.into_iter().chain(own.into_iter().flatten()) {
        if !option.v.is_empty() && !option.disabled && all.iter().all(|o| o.v != option.v) {
            all.push(option);
        }
    }
    all
}

/// The models a session of this key may run with: the profile's, or where it
/// names none, those its accounts serve.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn choices<S: SessionsContext>(
    state: &S,
    user_id: Uuid,
    grant: &ClientGrant,
    profile: &SessionProfile,
) -> Result<ClientModels, AppError> {
    let family = Family::try_from_adapter(&profile.harness);
    let accounts = match family {
        Some(family) => account_models(state.pool(), user_id, profile, family).await?,
        None => Vec::new(),
    };
    let list =
        crate::routes::harness_models::listed(state, &profile.harness, Some(grant.machine_id), "");
    let mut models = offered(list.models, &accounts, family);
    let fixed = profile.model_alias.as_deref().map(str::trim).filter(|m| !m.is_empty());
    if let Some(model) = fixed {
        models.retain(|m| m.v == model);
        if models.is_empty() {
            models.push(ModelOption {
                v: model.to_owned(),
                label: model.to_owned(),
                hint: None,
                disabled: false,
            });
        }
    }
    Ok(ClientModels { models, fixed: fixed.is_some() })
}

/// `GET /api/v1/client/models`: the models a program may name at a start.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn models<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Extension(kind): Extension<KeyKind>,
) -> Result<Json<ClientModels>, AppError> {
    let key = kind
        .client()
        .ok_or_else(|| AppError::forbidden("only a program asks this, with its own key"))?;
    let (grant, profile) = bound(state.pool(), ctx.user_id, key.key_id).await?;
    Ok(Json(choices(&state, ctx.user_id, &grant, &profile).await?))
}

/// What the key is bound to, read again: the principal may be seconds old.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
async fn bound(
    pool: &PgPool,
    user_id: Uuid,
    key_id: Uuid,
) -> Result<(ClientGrant, SessionProfile), AppError> {
    let gone = || AppError::forbidden(GONE);
    let grant = client_keys::grant(pool, key_id).await?.ok_or_else(gone)?;
    let profile =
        crate::routes::profiles::get(pool, user_id, grant.profile_id).await?.ok_or_else(gone)?;
    Ok((grant, profile))
}

/// The launch of `profile` in the key's folder, made like a schedule's: what
/// the profile leaves open is the harness's or the account's default, and
/// without an account one is elected.
#[tracing::instrument(target = "otel", skip_all)]
async fn request(
    pool: &PgPool,
    grant: &ClientGrant,
    profile: &SessionProfile,
    asked: Asked,
) -> Result<SpawnRequest, AppError> {
    let account =
        picked(pool, "SELECT name FROM accounts WHERE id = $1", profile.account_id).await?;
    let pool_name =
        picked(pool, "SELECT name FROM account_pools WHERE id = $1", profile.pool_id).await?;
    let auto = account.is_none() && pool_name.is_none() && !profile.no_account;
    serde_json::from_value(serde_json::json!({
        "machine_id": grant.machine_id.to_string(),
        "working_dir": grant.working_dir,
        "prompt": asked.prompt,
        "name": asked.name,
        "adapter_id": profile.harness,
        "permission_mode": profile.permission_mode,
        "model": asked.model.as_ref().or(profile.model_alias.as_ref()),
        "effort": profile.effort,
        "service_tier": profile.service_tier,
        "account": account,
        "pool": pool_name,
        "no_account": profile.no_account,
        "auto_account": auto,
        "profile_id": profile.id,
    }))
    .map(|req| SpawnRequest { spawn_capability: Some(SpawnCapability::none()), ..req })
    .map_err(|e| AppError::conflict(format!("this key's profile cannot be launched: {e}")))
}

/// Starts the session, or says why not. One whose machine is away is refused,
/// never queued: a program's request is of the moment.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, key_id = %grant.key_id))]
pub(super) async fn spawn<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    grant: &ClientGrant,
    raw_request: &str,
    uploads: Vec<BootstrapFile>,
    raw_uploads: Vec<RawUpload>,
) -> Result<(StatusCode, Json<SpawnResponse>), AppError> {
    let pool = state.pool();
    let (grant, profile) = bound(pool, ctx.user_id, grant.key_id).await?;
    let asked = asked(raw_request, &grant)?;
    if let Some(prompt) = &asked.prompt {
        crate::client_scope::plain_text(prompt)?;
    }
    if let Some(model) = &asked.model {
        let choices = choices(state, ctx.user_id, &grant, &profile).await?;
        if !choices.models.iter().any(|m| m.v == *model) {
            let why = if choices.fixed { FIXED } else { NOT_OFFERED };
            return Err(AppError::new(StatusCode::UNPROCESSABLE_ENTITY, why));
        }
    }
    let req = request(pool, &grant, &profile, asked).await?;
    super::log_start(
        "spawn",
        Some(&crate::auth::KeyKind::Client(grant.clone())),
        ctx,
        req.permission_mode,
    );
    let ids = super::Ids::patient(Uuid::new_v4());
    let dispatched =
        super::dispatch_as(state, ctx, req, uploads, raw_uploads, ids, Some(grant.key_id)).await;
    super::or_sent(dispatched)
        .map_err(|SpawnFailure { response: (code, Json(e)), .. }| AppError::new(code, e.error))
}

/// Everything the session needs of its key, written before its launch leaves
/// the server and never best-effort: without the first row the key could not
/// follow what it started, without the second it would get the default grant.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub(super) async fn remember(
    pool: &PgPool,
    key_id: Uuid,
    spawn_key: &str,
    first: &str,
) -> Result<(), AppError> {
    let mut tx = pool.begin().await?;
    client_keys::record(&mut *tx, key_id, spawn_key).await?;
    client_purge::record(&mut *tx, spawn_key, Uuid::new_v4(), first).await?;
    spawn_capabilities::upsert(&mut *tx, spawn_key, &SpawnCapability::none()).await?;
    Ok(tx.commit().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> ClientGrant {
        ClientGrant {
            key_id: Uuid::from_u128(1),
            label: None,
            profile_id: Uuid::from_u128(2),
            machine_id: Uuid::from_u128(3),
            working_dir: "/home/alice/kestrel".to_owned(),
        }
    }

    fn error(raw: &Value) -> String {
        asked(&raw.to_string(), &grant()).expect_err("refused").to_string()
    }

    /// Every field of [`SpawnRequest`] the wire knows, and one it does not.
    #[test]
    fn a_client_sets_its_prompt_name_and_model_and_nothing_else() {
        let fine = serde_json::json!({
            "prompt": "hello", "name": "k", "model": "opus",
            "machine_id": grant().machine_id, "profile_id": grant().profile_id,
            "working_dir": grant().working_dir,
        });
        let got = asked(&fine.to_string(), &grant()).expect("allowed");
        assert_eq!(
            got,
            Asked {
                prompt: Some("hello".into()),
                name: Some("k".into()),
                model: Some("opus".into()),
            }
        );
        assert_eq!(
            asked("{}", &grant()).expect("empty"),
            Asked { prompt: None, name: None, model: None }
        );

        for field in [
            "prompt_name",
            "adapter_id",
            "permission_mode",
            "effort",
            "service_tier",
            "env",
            "account",
            "provider",
            "no_account",
            "auto_account",
            "pool",
            "save_draft",
            "auto_archive",
            "dictated",
            "env_keys",
            "attachment_names",
            "label_ids",
            "spawn_capability",
            "relation",
            "parent_session_id",
            "archive_source",
            "context",
            "something_new",
        ] {
            for value in [Value::Null, Value::Bool(true), Value::from("x")] {
                let error = error(&serde_json::json!({ "prompt": "p", (field): value }));
                assert!(error.contains(&format!("\"{field}\"")), "{field}: {error}");
            }
        }
        for field in ["machine_id", "profile_id", "working_dir"] {
            for value in [Value::Null, Value::from("/home/alice"), Value::from("")] {
                let error = error(&serde_json::json!({ (field): value }));
                assert!(error.contains(&format!("\"{field}\"")), "{field}: {error}");
            }
        }
        assert!(error(&serde_json::json!({ "prompt": ["a"] })).contains("\"prompt\""));
        assert!(error(&serde_json::json!({ "model": null })).contains("\"model\""));
        assert!(asked("[]", &grant()).is_err());
    }

    /// An account with models of its own serves no others; a price list closes nothing.
    #[test]
    fn a_client_is_offered_what_its_accounts_serve() {
        let list = || cctui_proto::harness_models::claude_models();
        let names = |accounts: &[Option<Value>], family| -> Vec<String> {
            offered(list(), accounts, Some(family)).into_iter().map(|m| m.v).collect()
        };
        let local =
            Some(serde_json::json!([{ "model": "qwen-3", "label": "Qwen" }, { "label": 7 }]));
        let harness = ["haiku", "sonnet", "opus", "fable"];
        let both = ["haiku", "sonnet", "opus", "fable", "qwen-3"];
        assert_eq!(names(&[], Family::Anthropic), harness);
        assert_eq!(names(&[None, Some(serde_json::json!([]))], Family::Anthropic), harness);
        assert_eq!(names(std::slice::from_ref(&local), Family::Anthropic), ["qwen-3"]);
        assert_eq!(names(&[None, local.clone(), local.clone()], Family::Anthropic), both);
        assert_eq!(names(&[local], Family::Fireworks), both);
    }
}
