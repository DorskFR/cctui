//! A start asked for with a client key: a prompt and a name, the rest is what
//! the key is bound to.

use axum::Json;
use axum::http::StatusCode;
use cctui_proto::adapter::BootstrapFile;
use cctui_proto::api::profiles::SessionProfile;
use cctui_proto::api::{SpawnCapability, SpawnRequest, SpawnResponse};
use cctui_server_kernel::store::{client_keys, client_purge, spawn_capabilities};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use super::SpawnFailure;
use crate::auth::{AuthContext, ClientGrant};
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::uploads::RawUpload;

const GONE: &str = "this key's profile or machine is gone; it starts nothing any more";
const ACCOUNT_GONE: &str = "the account or pool of this key's profile is gone; its owner has to \
                            choose another";

/// What a client may say of its session.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    prompt: Option<String>,
    name: Option<String>,
}

/// Refuses every field but these two, named or not in [`SpawnRequest`]. The
/// key's own binding may be repeated.
fn asked(raw: &str, grant: &ClientGrant) -> Result<Asked, AppError> {
    let mut fields: Map<String, Value> = serde_json::from_str(raw)
        .map_err(|e| AppError::bad_request(format!("invalid SpawnRequest JSON: {e}")))?;
    let mut text = |field: &str| match fields.remove(field) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(AppError::bad_request(format!("\"{field}\" must be a string"))),
    };
    let asked = Asked { prompt: text("prompt")?, name: text("name")? };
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
        "model": profile.model_alias,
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
    // The principal may be seconds old; what it is bound to is read again.
    let grant =
        client_keys::grant(pool, grant.key_id).await?.ok_or_else(|| AppError::forbidden(GONE))?;
    let asked = asked(raw_request, &grant)?;
    if let Some(prompt) = &asked.prompt {
        crate::client_scope::plain_text(prompt)?;
    }
    let profile = crate::routes::profiles::get(pool, ctx.user_id, grant.profile_id)
        .await?
        .ok_or_else(|| AppError::forbidden(GONE))?;
    let req = request(pool, &grant, &profile, asked).await?;
    super::log_start(
        "spawn",
        Some(&crate::auth::KeyKind::Client(grant.clone())),
        ctx,
        req.permission_mode,
    );
    super::dispatch_as(state, ctx, req, uploads, raw_uploads, Uuid::new_v4(), Some(grant.key_id))
        .await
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
    fn a_client_sets_its_prompt_and_name_and_nothing_else() {
        let fine = serde_json::json!({
            "prompt": "hello", "name": "k",
            "machine_id": grant().machine_id, "profile_id": grant().profile_id,
            "working_dir": grant().working_dir,
        });
        let got = asked(&fine.to_string(), &grant()).expect("allowed");
        assert_eq!(got, Asked { prompt: Some("hello".into()), name: Some("k".into()) });
        assert_eq!(asked("{}", &grant()).expect("empty"), Asked { prompt: None, name: None });

        for field in [
            "prompt_name",
            "adapter_id",
            "permission_mode",
            "effort",
            "model",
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
        assert!(asked("[]", &grant()).is_err());
    }
}
