use axum::http::{Method, StatusCode};
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use serde_json::{Value, json};
use uuid::Uuid;

use super::key_management_tx::{
    Db, Key, USER, authenticates, call, cleanup, db, dispatcher, expiring, grant_of, key,
    key_expiry, legacy_machine, live, machine, primary, rotate, seed_user, signed_in,
};

async fn mint(db: &Db, token: &str, owner: Uuid, body: Value) -> (StatusCode, Value) {
    let uri = format!("/users/{owner}/keys");
    call(db.state.clone(), token.to_owned(), Method::POST, uri, Some(body)).await
}

async fn key_id(pool: &sqlx::PgPool, token: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(token))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn set_expiry(pool: &sqlx::PgPool, id: Uuid, interval: &str) {
    sqlx::query("UPDATE auth_keys SET expires_at = now() + $2::interval WHERE id = $1")
        .bind(id)
        .bind(interval)
        .execute(pool)
        .await
        .unwrap();
}

/// A person's `user_tokens` row and its `auth_keys` row, as the mint routes write them.
async fn token(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) -> (Key, Uuid) {
    let minted = key(pool, uid, scopes).await;
    let token_id = sqlx::query_scalar(
        "INSERT INTO user_tokens (user_id, token_hash, label) VALUES ($1, $2, 'mirror') \
         RETURNING id",
    )
    .bind(uid)
    .bind(sha256_hex(&minted.token))
    .fetch_one(pool)
    .await
    .unwrap();
    (minted, token_id)
}

#[tokio::test]
async fn a_key_minted_from_a_session_outlives_it_and_its_revocation() {
    let name = "a_key_minted_from_a_session_outlives_it_and_its_revocation";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = signed_in(&db.pool, me, "passkey", &USER).await;
    set_expiry(&db.pool, session.id, "1 day").await;

    let (code, keyed) = mint(&db, &session.token, me, json!({ "scopes": ["read"] })).await;
    assert_eq!(code, StatusCode::OK, "{keyed}");
    assert_eq!(keyed["expires_at"], Value::Null, "an omitted expiry is permanent: {keyed}");
    let uri = format!("/users/{me}/tokens");
    let (code, tokened) =
        call(db.state.clone(), session.token.clone(), Method::POST, uri, Some(json!({}))).await;
    assert_eq!(code, StatusCode::OK, "{tokened}");
    assert_eq!(tokened["expires_at"], Value::Null, "{tokened}");
    let later = chrono::Utc::now() + chrono::Duration::days(10);
    let (code, dated) =
        mint(&db, &session.token, me, json!({ "scopes": ["read"], "expires_at": later })).await;
    assert_eq!(code, StatusCode::OK, "{dated}");
    let dated_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(dated["expires_at"].clone()).unwrap();
    assert_eq!(dated_at.timestamp(), later.timestamp(), "an explicit expiry outlives the session");

    let (code, out) =
        call(db.state.clone(), session.token.clone(), Method::DELETE, "/me/key".into(), None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(!authenticates(&db.pool, &session.token).await);
    for minted in [&keyed["key"], &tokened["token"], &dated["key"]] {
        let minted = minted.as_str().unwrap();
        assert!(authenticates(&db.pool, minted).await, "ending a session ends nothing it created");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn an_admin_issues_another_owners_ceiling_but_is_capped_on_its_own() {
    let name = "an_admin_issues_another_owners_ceiling_but_is_capped_on_its_own";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let owner = seed_user(&db.pool, &USER).await;

    let all = json!({ "scopes": ["read", "spawn", "dispatch", "enroll"] });
    let (code, out) = mint(&db, &narrow.token, owner, all.clone()).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    assert_eq!(out["scopes"], json!(["read", "spawn", "dispatch"]), "the owner's ceiling");
    let (code, out) = mint(&db, &narrow.token, admin, all).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    assert_eq!(out["scopes"], json!(["read"]), "on its own account the caller caps it");
    cleanup(&db.pool, &[admin, owner]).await;
}

/// A plugin token mirrored into `auth_keys` before plugin keys had their own kind.
async fn backfilled_plugin_token(pool: &sqlx::PgPool, uid: Uuid) -> Key {
    let token = user_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("plugin:x"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(USER, None);
    let id = register_key(pool, new, grant).await.unwrap();
    Key { token, id }
}

#[tokio::test]
async fn only_a_persons_credential_mints() {
    let name = "only_a_persons_credential_mints";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let plugin = backfilled_plugin_token(&db.pool, me).await;
    let dispatch = dispatcher(&db.pool, me, &USER).await;

    for (who, token) in [("plugin", &plugin.token), ("dispatcher", &dispatch.token)] {
        let (code, out) = mint(&db, token, me, json!({ "scopes": ["read"] })).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "a {who} key minted a user key: {out}");
        let uri = format!("/users/{me}/tokens");
        let (code, out) =
            call(db.state.clone(), token.clone(), Method::POST, uri, Some(json!({}))).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "a {who} key minted a user token: {out}");
    }
    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE user_id = $1")
        .bind(me)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(keys, 2, "nothing was minted");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_brief_key_manages_a_permanent_sibling_it_contains() {
    let name = "a_brief_key_manages_a_permanent_sibling_it_contains";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let brief = expiring(&db.pool, admin, &Scope::all()).await;
    let sibling = key(&db.pool, admin, &[Scope::Read]).await;
    let doomed = key(&db.pool, admin, &[Scope::Read, Scope::Spawn]).await;

    let uri = format!("/users/{admin}/keys/{}/acls", sibling.id);
    let body = Some(json!({ "scopes": ["read", "spawn"] }));
    let (code, out) = call(db.state.clone(), brief.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(grant_of(&db.pool, sibling.id).await, ["read", "spawn"]);

    let uri = format!("/users/{admin}/keys/{}", doomed.id);
    let (code, out) = call(db.state.clone(), brief.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(!live(&db.pool, &doomed.token).await);
    cleanup(&db.pool, &[admin]).await;
}

#[tokio::test]
async fn an_admin_has_no_shortcut_on_its_own_account() {
    let name = "an_admin_has_no_shortcut_on_its_own_account";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let wider = key(&db.pool, admin, &[Scope::Read, Scope::Spawn]).await;
    let (_, wider_token) = token(&db.pool, admin, &[Scope::Read, Scope::Spawn]).await;
    let host = machine(&db.pool, admin, None).await;
    sqlx::query("INSERT INTO key_acls (key_id, scope) SELECT id, 'spawn' FROM auth_keys WHERE machine_id = $1")
        .bind(host.id)
        .execute(&db.pool)
        .await
        .unwrap();

    let calls = [
        (Method::DELETE, format!("/users/{admin}/keys/{}", wider.id)),
        (Method::DELETE, format!("/admin/users/{admin}/tokens/{wider_token}")),
        (Method::DELETE, format!("/admin/users/{admin}/tokens/{wider_token}/purge")),
        (Method::DELETE, format!("/admin/machines/{}", host.id)),
    ];
    for (method, uri) in calls {
        let (code, out) =
            call(db.state.clone(), narrow.token.clone(), method, uri.clone(), None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{uri}: {out}");
    }
    assert!(live(&db.pool, &wider.token).await);
    assert!(authenticates(&db.pool, &host.token).await, "the machine key is untouched");

    let other = seed_user(&db.pool, &USER).await;
    let (_, theirs) = token(&db.pool, other, &USER).await;
    let their_host = machine(&db.pool, other, None).await;
    for uri in [
        format!("/admin/users/{other}/tokens/{theirs}"),
        format!("/admin/users/{other}/tokens/{theirs}/purge"),
        format!("/admin/machines/{}", their_host.id),
    ] {
        let (code, out) =
            call(db.state.clone(), narrow.token.clone(), Method::DELETE, uri.clone(), None).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "another owner's: {uri}: {out}");
    }
    cleanup(&db.pool, &[admin, other]).await;
}

#[tokio::test]
async fn an_owner_relabels_the_tokens_it_contains() {
    let name = "an_owner_relabels_the_tokens_it_contains";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;
    let (_, narrower) = token(&db.pool, me, &[Scope::Read]).await;
    let (_, wider) = token(&db.pool, me, &USER).await;
    let other = seed_user(&db.pool, &USER).await;
    let (_, theirs) = token(&db.pool, other, &[Scope::Read]).await;
    let relabel = |owner: Uuid, id: Uuid| {
        let uri = format!("/admin/users/{owner}/tokens/{id}");
        call(
            db.state.clone(),
            caller.token.clone(),
            Method::PATCH,
            uri,
            Some(json!({ "label": "renamed" })),
        )
    };

    let (code, out) = relabel(me, narrower).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    let (code, out) = relabel(me, wider).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{out}");
    let (code, out) = relabel(other, theirs).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{out}");
    let labels: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT label FROM user_tokens WHERE id = ANY($1) ORDER BY id = $2 DESC",
    )
    .bind([narrower, wider, theirs].as_slice())
    .bind(narrower)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(labels[0].as_deref(), Some("renamed"));
    assert!(labels[1..].iter().all(|l| l.as_deref() == Some("mirror")), "{labels:?}");
    cleanup(&db.pool, &[me, other]).await;
}

#[tokio::test]
async fn an_owner_renames_a_key_by_the_id_its_listing_returns() {
    let name = "an_owner_renames_a_key_by_the_id_its_listing_returns";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;
    let (wider, _) = token(&db.pool, me, &USER).await;
    let as_me = |method: Method, uri: String, body: Option<Value>| {
        call(db.state.clone(), caller.token.clone(), method, uri, body)
    };
    let label_of = |rows: &Value, id: &Value| {
        let row = rows.as_array().unwrap().iter().find(|r| &r["id"] == id).cloned();
        row.map(|r| r["label"].clone())
    };

    let (code, minted) =
        mint(&db, &caller.token, me, json!({ "label": "before", "scopes": ["read"] })).await;
    assert_eq!(code, StatusCode::OK, "{minted}");
    let (code, listed) = as_me(Method::GET, format!("/users/{me}/keys"), None).await;
    assert_eq!(code, StatusCode::OK, "{listed}");
    let id = &minted["id"];
    assert_eq!(label_of(&listed, id), Some(json!("before")), "{listed}");

    let uri = format!("/admin/users/{me}/tokens/{}", id.as_str().unwrap());
    let (code, out) = as_me(Method::PATCH, uri, Some(json!({ "label": "after" }))).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    let (_, listed) = as_me(Method::GET, format!("/users/{me}/keys"), None).await;
    assert_eq!(label_of(&listed, id), Some(json!("after")), "{listed}");

    let uri = format!("/admin/users/{me}/tokens/{}", id.as_str().unwrap());
    let (code, out) = as_me(Method::PATCH, uri, Some(json!({ "label": "plugin:x" }))).await;
    assert_eq!(code, StatusCode::CONFLICT, "{out}");
    let uri = format!("/admin/users/{me}/tokens/{}", wider.id);
    let (code, out) = as_me(Method::PATCH, uri, Some(json!({ "label": "after" }))).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a key wider than the caller: {out}");
    let (_, listed) = as_me(Method::GET, format!("/users/{me}/keys"), None).await;
    assert_eq!(label_of(&listed, &json!(wider.id)), Some(json!("key-mgmt-tx")), "{listed}");
    cleanup(&db.pool, &[me]).await;
}

async fn machine_key(pool: &sqlx::PgPool, host: Uuid, scopes: &[Scope], expiry: &str) -> Key {
    let token = cctui_server_kernel::auth::machine_token(&mint_secret());
    let new = NewKey {
        user_id: sqlx::query_scalar("SELECT user_id FROM machines WHERE id = $1")
            .bind(host)
            .fetch_one(pool)
            .await
            .unwrap(),
        key_hash: &sha256_hex(&token),
        key_preview: Some("prev"),
        label: Some("host"),
        kind: "machine",
        machine_id: Some(host),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), None);
    let id = register_key(pool, new, grant).await.unwrap();
    set_expiry(pool, id, expiry).await;
    Key { token, id }
}

async fn fresh_grant(pool: &sqlx::PgPool, out: &Value) -> Vec<String> {
    grant_of(pool, key_id(pool, out["key"].as_str().unwrap()).await).await
}

#[tokio::test]
async fn a_rotation_beyond_the_caller_is_refused_before_any_key_is_retired() {
    let name = "a_rotation_beyond_the_caller_is_refused_before_any_key_is_retired";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let host = legacy_machine(&db.pool, admin).await;
    machine_key(&db.pool, host.id, &[Scope::Read, Scope::Spawn], "10 days").await;
    let hash: String = sqlx::query_scalar("SELECT key_hash FROM machines WHERE id = $1")
        .bind(host.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    let (code, out) = rotate(&db, &narrow.token, host.id).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{out}");
    let live_keys: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_keys WHERE machine_id = $1 AND revoked_at IS NULL",
    )
    .bind(host.id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(live_keys, 1, "no key was retired");
    let after: String = sqlx::query_scalar("SELECT key_hash FROM machines WHERE id = $1")
        .bind(host.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(after, hash);
    cleanup(&db.pool, &[admin]).await;
}

#[tokio::test]
async fn a_rotation_renews_only_what_the_current_key_holds() {
    let name = "a_rotation_renews_only_what_the_current_key_holds";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let owner = seed_user(&db.pool, &USER).await;

    let mixed = legacy_machine(&db.pool, owner).await;
    let at = machine_key(&db.pool, mixed.id, &[Scope::Read], "10 days").await;
    machine_key(&db.pool, mixed.id, &[Scope::Read, Scope::Spawn], "-1 day").await;
    let kept = key_expiry(&db.pool, &at.token).await;
    let (code, out) = rotate(&db, &narrow.token, mixed.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    assert_eq!(fresh_grant(&db.pool, &out).await, ["read"], "an expired grant is not unioned");
    assert_eq!(key_expiry(&db.pool, out["key"].as_str().unwrap()).await, kept);

    let expired = machine(&db.pool, owner, Some(chrono::Utc::now())).await;
    let current = key_id(&db.pool, &expired.token).await;
    sqlx::query("INSERT INTO key_acls (key_id, scope) VALUES ($1, 'spawn')")
        .bind(current)
        .execute(&db.pool)
        .await
        .unwrap();
    machine_key(&db.pool, expired.id, &[Scope::Read, Scope::Dispatch], "-2 days").await;
    let (code, out) = rotate(&db, &narrow.token, expired.id).await;
    assert_eq!(code, StatusCode::OK, "a narrowed admin renews another owner's machine: {out}");
    let fresh = out["key"].as_str().unwrap();
    assert!(authenticates(&db.pool, fresh).await);
    assert_eq!(key_expiry(&db.pool, fresh).await, None, "an expired key renews as permanent");
    assert_eq!(fresh_grant(&db.pool, &out).await, ["read", "spawn"], "the key it points at");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_machine_without_a_current_key_is_re_enrolled_not_renewed() {
    let name = "a_machine_without_a_current_key_is_re_enrolled_not_renewed";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = primary(&db.pool, admin).await;
    let owner = seed_user(&db.pool, &USER).await;

    let revoked = machine(&db.pool, owner, None).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE machine_id = $1")
        .bind(revoked.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let ambiguous = legacy_machine(&db.pool, owner).await;
    machine_key(&db.pool, ambiguous.id, &[Scope::Read], "-1 day").await;
    for host in [revoked.id, ambiguous.id] {
        let (code, out) = rotate(&db, &admin_key.token, host).await;
        assert_eq!(code, StatusCode::CONFLICT, "{out}");
        let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE machine_id = $1")
            .bind(host)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(keys, 1, "no key was issued");
    }

    let retired = machine(&db.pool, owner, None).await;
    let retired_key = key_id(&db.pool, &retired.token).await;
    let uri = format!("/users/{owner}/keys/{retired_key}");
    let (code, out) =
        call(db.state.clone(), admin_key.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    let (code, out) = rotate(&db, &admin_key.token, retired.id).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "revoking its key revoked the machine: {out}");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn any_persons_credential_holding_its_ceiling_provisions() {
    let name = "any_persons_credential_holding_its_ceiling_provisions";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let minted = key(&db.pool, admin, &Scope::all()).await;
    let brief = expiring(&db.pool, admin, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let other = seed_user(&db.pool, &USER).await;
    let uri = format!("/admin/users/{other}/rotate");

    for caller in [&minted, &brief] {
        let (code, out) =
            call(db.state.clone(), caller.token.clone(), Method::POST, uri.clone(), None).await;
        assert_eq!(code, StatusCode::OK, "{out}");
        let body = Some(json!({ "name": format!("made-{}", Uuid::new_v4()) }));
        let (code, out) =
            call(db.state.clone(), caller.token.clone(), Method::POST, "/admin/users".into(), body)
                .await;
        assert_eq!(code, StatusCode::OK, "{out}");
        let created: Uuid = serde_json::from_value(out["id"].clone()).unwrap();
        cleanup(&db.pool, &[created]).await;
    }
    let (code, out) = call(db.state.clone(), narrow.token.clone(), Method::POST, uri, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{out}");
    cleanup(&db.pool, &[admin, other]).await;
}

#[tokio::test]
async fn me_reports_a_persons_credential_whatever_its_kind() {
    let name = "me_reports_a_persons_credential_whatever_its_kind";
    let Some(db) = db(name).await else { return };
    let enroller = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Enroll];
    let me = seed_user(&db.pool, &enroller).await;
    let minted = key(&db.pool, me, &enroller).await;
    let narrow = key(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    let plugin = backfilled_plugin_token(&db.pool, me).await;
    let dispatch = dispatcher(&db.pool, me, &USER).await;

    for (token, person, full, provision) in [
        (&minted.token, true, true, true),
        (&narrow.token, true, false, true),
        (&plugin.token, false, false, false),
        (&dispatch.token, false, false, false),
    ] {
        let (code, who) =
            call(db.state.clone(), token.clone(), Method::GET, "/me".into(), None).await;
        assert_eq!(code, StatusCode::OK, "{who}");
        assert_eq!(who["sign_in"], json!(person), "{who}");
        assert_eq!(who["full_scopes"], json!(full), "{who}");
        assert_eq!(who["can_provision"], json!(provision), "{who}");
    }
    cleanup(&db.pool, &[me]).await;
}
