//! Minting a program's key: bound to one profile, one machine and one folder.

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use cctui_proto::api::admin::{ClientKeySpec, MintKeyRequest, MintKeyResponse};
use cctui_server_kernel::auth::{
    AuthContext, NewKey, Scope, mint_secret, register_key, sha256_hex, token_preview, user_token,
};
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::key_authority::Grant;
use cctui_server_kernel::store::client_keys;
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use super::IdentityContext;
use super::admin::{person_caller, self_or_admin};

const MAX_DAYS: i64 = 366;
const MAX_DIR_BYTES: usize = 4096;

/// The folder as the daemon will name it: absolute, no trailing slash.
fn folder(raw: &str) -> Result<&str, AppError> {
    let dir = raw.strip_suffix('/').unwrap_or(raw);
    let plain = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains(char::is_control);
    let absolute = dir.strip_prefix('/').is_some_and(|rest| rest.split('/').all(plain));
    if absolute && dir.len() <= MAX_DIR_BYTES {
        return Ok(dir);
    }
    Err(AppError::bad_request(
        "\"working_dir\" must be an absolute path to a folder, without \".\", \"..\" or empty parts",
    ))
}

fn expiry(asked: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Result<DateTime<Utc>, AppError> {
    let ends = asked.ok_or_else(|| AppError::bad_request("a client key needs \"expires_at\""))?;
    if ends <= now || ends > now + Duration::days(MAX_DAYS) {
        return Err(AppError::bad_request(
            "\"expires_at\" of a client key must be ahead, by a year at most",
        ));
    }
    Ok(ends)
}

/// A person's credential mints one for its own account, an admin's for anybody.
///
/// It must hold itself what the key will be able to do.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "mint_client_key", user_id = %ctx.user_id, target_user_id = %owner)
)]
pub(super) async fn mint<S: IdentityContext>(
    state: &S,
    ctx: &AuthContext,
    owner: Uuid,
    headers: &HeaderMap,
    req: &MintKeyRequest,
    client: &ClientKeySpec,
) -> Result<Json<MintKeyResponse>, AppError> {
    if !req.scopes.is_empty() {
        return Err(AppError::bad_request(
            "a client key's rights come with its kind; leave \"scopes\" empty",
        ));
    }
    let expires_at = expiry(req.expires_at, Utc::now())?;
    let dir = folder(&client.working_dir)?;
    let label = req.label.as_deref().map(str::trim).filter(|l| !l.is_empty());

    let mut tx = state.pool().begin().await?;
    let caller = person_caller(&mut tx, ctx, headers, owner).await?;
    self_or_admin(&caller, owner)?;
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, owner).await?;
    let needed = [Scope::Read, Scope::Spawn];
    let held = Grant::delegated(&caller, owner, &ceiling, needed, None);
    if held.scopes().len() != needed.len() {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "a client key reads and starts sessions: this credential and the key's owner both \
             need the read and the spawn scope",
        ));
    }

    let token = user_token(&mint_secret());
    let hash = sha256_hex(&token);
    let key = NewKey {
        user_id: owner,
        key_hash: &hash,
        key_preview: Some(&token_preview(&token)),
        label,
        kind: client_keys::CLIENT_KIND,
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let id = register_key(&mut *tx, key, Grant::client(expires_at)).await?;
    let (profile, machine) = (client.profile_id, client.machine_id);
    if !client_keys::bind(&mut *tx, id, owner, profile, machine, dir).await? {
        return Err(AppError::bad_request(
            "\"profile_id\" and \"machine_id\" must name a profile and a machine of the key's owner",
        ));
    }
    tx.commit().await?;
    tracing::info!(%owner, key_id = %id, %expires_at, "client key minted");
    Ok(Json(MintKeyResponse { id, key: token, scopes: Vec::new(), expires_at: Some(expires_at) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_absolute_and_says_plainly_where_it_is() {
        for (raw, dir) in [("/home/alice/app", "/home/alice/app"), ("/srv/", "/srv")] {
            assert_eq!(folder(raw).unwrap(), dir);
        }
        for raw in [
            "",
            "/",
            "//",
            "app",
            "~/app",
            "./app",
            "/home/../etc",
            "/home/alice/..",
            "/home/./a",
            "/home//a",
            "/home/a//",
            "/home/a\n",
            "/home/\0",
            " /home/a",
        ] {
            assert!(folder(raw).is_err(), "{raw:?}");
        }
        assert!(folder(&format!("/{}", "a".repeat(MAX_DIR_BYTES))).is_err());
    }

    #[test]
    fn a_client_key_ends_within_a_year() {
        let now = Utc::now();
        assert!(expiry(None, now).is_err());
        for bad in [now, now - Duration::hours(1), now + Duration::days(MAX_DAYS + 1)] {
            assert!(expiry(Some(bad), now).is_err(), "{bad}");
        }
        for good in [now + Duration::minutes(1), now + Duration::days(365)] {
            assert_eq!(expiry(Some(good), now).unwrap(), good);
        }
    }
}
