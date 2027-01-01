//! Minting a program's key: bound to one profile, one machine and one folder.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use cctui_proto::api::admin::{
    ClientKeyPurge, ClientKeyPurgeRequest, ClientKeySpec, MintKeyRequest, MintKeyResponse,
};
use cctui_server_kernel::auth::{
    AuthContext, NewKey, Scope, mint_secret, register_key, sha256_hex, token_preview, user_token,
};
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::key_authority::Grant;
use cctui_server_kernel::store::{client_keys, client_purge};
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use super::IdentityContext;
use super::admin::{person_caller, require_human, self_or_admin};

const MAX_DAYS: i64 = 366;
const MAX_DIR_BYTES: usize = 4096;
const MAX_TOOLS: usize = 32;
const MAX_TOOL_BYTES: usize = 200;
/// Its tools act for the session's owner in cctui, which a program's may not.
const OWN_SERVER: &str = "cctui";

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

/// Tools by their full name, or all of one named server. What Claude Code brings
/// itself, a shell above all, is the profile's to allow.
fn tools(asked: &[String]) -> Result<Vec<String>, AppError> {
    if asked.len() > MAX_TOOLS {
        return Err(AppError::bad_request(format!("at most {MAX_TOOLS} \"allowed_tools\"")));
    }
    let word = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let mut kept: Vec<String> = Vec::with_capacity(asked.len());
    for raw in asked {
        let name = raw.trim();
        let parts = name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__"));
        let named = name.len() <= MAX_TOOL_BYTES
            && parts.is_some_and(|(server, tool)| word(server) && (tool == "*" || word(tool)));
        if !named {
            return Err(AppError::bad_request(format!(
                "\"allowed_tools\": {name:?} is no tool of an MCP server; write mcp__SERVER__TOOL, or \
                 mcp__SERVER__* for all of one server"
            )));
        }
        if parts.is_some_and(|(server, _)| server.eq_ignore_ascii_case(OWN_SERVER)) {
            return Err(AppError::bad_request(
                "\"allowed_tools\": cctui's own tools can't be allowed for a program",
            ));
        }
        if !kept.iter().any(|k| k == name) {
            kept.push(name.to_owned());
        }
    }
    Ok(kept)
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

/// The hours after which a key's sessions are deleted, a year at most.
fn delete_after(hours: Option<u32>) -> Result<Option<i32>, AppError> {
    const MAX_HOURS: u32 = 8760;
    match hours {
        None => Ok(None),
        Some(h @ 1..=MAX_HOURS) => Ok(i32::try_from(h).ok()),
        Some(_) => Err(AppError::bad_request(
            "\"delete_after_hours\" is from 1 to 8760, or null for never",
        )),
    }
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
    let tools = tools(&client.allowed_tools)?;
    let hours = delete_after(client.delete_after_hours)?;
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
    let extras = client_keys::Extras { allowed_tools: &tools, delete_after_hours: hours };
    if !client_keys::bind(&mut *tx, id, owner, profile, machine, dir, extras).await? {
        return Err(AppError::bad_request(
            "\"profile_id\" and \"machine_id\" must name a profile and a machine of the key's owner",
        ));
    }
    tx.commit().await?;
    tracing::info!(%owner, key_id = %id, %expires_at, "client key minted");
    Ok(Json(MintKeyResponse { id, key: token, scopes: Vec::new(), expires_at: Some(expires_at) }))
}

const NO_CLIENT_KEY: &str = "this user has no client key with that id";

/// What would be deleted of the key's sessions now, and what stays and why.
///
/// `GET /users/{id}/keys/{kid}/purge`, for a person: self or admin.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, key_id = %key_id))]
pub async fn purge_survey<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((owner, key_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ClientKeyPurge>, AppError> {
    self_or_admin(&ctx, owner)?;
    require_human(state.pool(), &ctx).await?;
    client_purge::survey(state.pool(), owner, key_id)
        .await?
        .map(Json)
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, NO_CLIENT_KEY))
}

/// Set or take away the hours after which the key's sessions are deleted.
///
/// `PUT /users/{id}/keys/{kid}/purge`: a person, as for making the key. Any
/// change has to be confirmed anew and spares what was last active before it.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, key_id = %key_id))]
pub async fn set_purge<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((owner, key_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(req): Json<ClientKeyPurgeRequest>,
) -> Result<StatusCode, AppError> {
    let hours = delete_after(req.delete_after_hours)?;
    let mut tx = state.pool().begin().await?;
    let caller = person_caller(&mut tx, &ctx, &headers, owner).await?;
    self_or_admin(&caller, owner)?;
    if !client_keys::set_delete_after(&mut *tx, owner, key_id, hours).await? {
        return Err(AppError::new(StatusCode::NOT_FOUND, NO_CLIENT_KEY));
    }
    tx.commit().await?;
    tracing::info!(%owner, %key_id, ?hours, "deletion of a client key's sessions set");
    Ok(StatusCode::NO_CONTENT)
}

/// Confirm the deletion, after a look at [`purge_survey`].
///
/// `POST /users/{id}/keys/{kid}/purge/confirm` names the hours it confirms: a
/// `409` when they were changed meanwhile.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, key_id = %key_id))]
pub async fn confirm_purge<S: IdentityContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((owner, key_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(req): Json<ClientKeyPurgeRequest>,
) -> Result<StatusCode, AppError> {
    let Some(hours) = delete_after(req.delete_after_hours)? else {
        return Err(AppError::bad_request("there is nothing to confirm without hours"));
    };
    let mut tx = state.pool().begin().await?;
    let caller = person_caller(&mut tx, &ctx, &headers, owner).await?;
    self_or_admin(&caller, owner)?;
    if !client_keys::confirm_delete_after(&mut *tx, owner, key_id, hours).await? {
        return Err(AppError::conflict("the key is gone, or its hours are not these"));
    }
    tx.commit().await?;
    tracing::info!(%owner, %key_id, hours, "deletion of a client key's sessions confirmed");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_go_after_an_hour_at_the_earliest() {
        assert_eq!(delete_after(None).unwrap(), None);
        assert_eq!(delete_after(Some(1)).unwrap(), Some(1));
        assert_eq!(delete_after(Some(8760)).unwrap(), Some(8760));
        assert!(delete_after(Some(0)).is_err());
        assert!(delete_after(Some(8761)).is_err());
    }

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
    fn only_named_tools_of_a_named_server_are_allowed() {
        let ask =
            |names: &[&str]| tools(&names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>());
        assert_eq!(
            ask(&["mcp__kestrel__turn", " mcp__my-app__* ", "mcp__kestrel__turn"]).unwrap(),
            ["mcp__kestrel__turn", "mcp__my-app__*"]
        );
        assert!(ask(&[]).unwrap().is_empty());
        for no in [
            "*",
            "",
            "Bash",
            "Bash(*)",
            "mcp__*",
            "mcp__*__*",
            "mcp__*__turn",
            "mcp____turn",
            "mcp__a",
            "mcp__a__",
            "mcp__a__t*",
            "mcp__a__**",
            "mcp__a__t,Bash",
            "mcp__a__t(x)",
            "mcp__a b__t",
            "mcp__cctui__CctuiSend",
            "mcp__cctui__*",
            "mcp__CCTUI__*",
        ] {
            assert!(ask(&[no]).is_err(), "{no:?}");
        }
        assert!(ask(&["mcp__a__t"; 33]).is_err());
        assert!(ask(&[&format!("mcp__a__{}", "t".repeat(200))]).is_err());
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
