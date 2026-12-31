//! The model a program names at a start: one that its profile's account offers,
//! and never one of another account.

use super::*;

const MODELS: &str = "/api/v1/client/models";

async fn account(pool: &PgPool, user: Uuid, models: Value) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $1::text)")
        .bind(id)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    let sealed = cctui_crypto::encrypt("k", &cctui_server_kernel::crypto::vault_key());
    sqlx::query(
        "INSERT INTO account_providers (id, user_id, account_id, provider, auth_scheme, \
           encrypted_access_token, base_url, models) \
         VALUES ($1, $2, $3, 'anthropic-compatible', 'api_key', $4, 'http://127.0.0.1:9', $5)",
    )
    .bind(Uuid::new_v4())
    .bind(user)
    .bind(id)
    .bind(sealed)
    .bind(models)
    .execute(pool)
    .await
    .unwrap();
    id
}

impl World {
    async fn offered(&self, key: &Minted) -> Vec<String> {
        let (code, res) = self.call(&key.token, Method::GET, MODELS, None).await;
        assert_eq!(code, StatusCode::OK, "{res}");
        let models = res["models"].as_array().unwrap();
        models.iter().map(|m| m["v"].as_str().unwrap().to_owned()).collect()
    }

    async fn with_model(&self, key: &Minted, model: &str) -> (StatusCode, Value) {
        self.spawn(&key.token, json!({ "prompt": "p", "model": model })).await
    }

    async fn ran(&mut self) -> SessionSpec {
        let AdapterCommand::Spawn { spec, .. } = self.command().await else { panic!("a spawn") };
        spec
    }
}

#[tokio::test]
async fn a_client_key_names_a_model_of_its_own_account_only() {
    let Some(mut w) = world("client_key_names_a_model").await else { return };
    let (stranger, _) = user_with_key(&w.pool, &[Scope::Read, Scope::Spawn]).await;
    account(&w.pool, stranger, json!([{ "model": "theirs" }])).await;
    account(&w.pool, w.user, json!([{ "model": "other-account" }])).await;
    let local = account(&w.pool, w.user, json!([{ "model": "qwen-3", "label": "Qwen" }])).await;
    let spec = json!({ "no_account": false, "account_id": local, "model_alias": null });
    let profile = w.profile(spec).await;
    let key = w.client_on(profile).await;

    assert_eq!(w.offered(&key).await, ["qwen-3"]);
    for model in ["theirs", "other-account", "opus", "Qwen", "", " qwen-3"] {
        let (code, res) = w.with_model(&key, model).await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{model:?}: {res}");
    }
    assert!(w.commands.try_recv().is_err(), "nothing was started");

    // A model that the account gets later is there by itself, one that it loses is refused.
    sqlx::query("UPDATE account_providers SET models = $2 WHERE account_id = $1")
        .bind(local)
        .bind(json!([{ "model": "glm" }]))
        .execute(&w.pool)
        .await
        .unwrap();
    assert_eq!(w.offered(&key).await, ["glm"]);
    assert_eq!(w.with_model(&key, "qwen-3").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (code, res) = w.with_model(&key, "glm").await;
    assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    assert_eq!(w.ran().await.model.as_deref(), Some("glm"));
    w.gone().await;
}

/// A model that the profile names is its owner's word, also for a cheaper one.
#[tokio::test]
async fn a_profile_that_names_a_model_fixes_it() {
    let Some(mut w) = world("client_key_model_fixed").await else { return };
    let key = w.client().await;
    let (code, res) = w.call(&key.token, Method::GET, MODELS, None).await;
    assert_eq!(code, StatusCode::OK, "{res}");
    assert_eq!((&res["fixed"], &res["models"][0]["v"]), (&json!(true), &json!("opus")));
    assert_eq!(w.offered(&key).await, ["opus"]);
    for model in ["haiku", "fable", ""] {
        let (code, res) = w.with_model(&key, model).await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{model:?}: {res}");
        assert_eq!(res["error"], "this key's profile fixes the model");
    }
    assert!(w.commands.try_recv().is_err(), "nothing was started");
    let (code, res) = w.with_model(&key, "opus").await;
    assert_eq!(code, StatusCode::ACCEPTED, "its own may be repeated: {res}");
    assert_eq!(w.ran().await.model.as_deref(), Some("opus"));
    w.gone().await;
}

/// Only the model is the program's choice; the rest stays with the profile.
#[tokio::test]
async fn a_named_model_changes_nothing_else() {
    let Some(mut w) = world("client_key_model_only").await else { return };
    let profile = w.profile(json!({ "model_alias": null })).await;
    let key = w.client_on(profile).await;
    assert_eq!(w.offered(&key).await, ["haiku", "sonnet", "opus", "fable"]);
    let (code, res) = w.with_model(&key, "haiku").await;
    assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    let spec = w.ran().await;
    assert_eq!(spec.model.as_deref(), Some("haiku"));
    assert_eq!(spec.effort.as_deref(), Some("high"));
    assert_eq!(spec.permission_mode, Some(cctui_proto::adapter::PermissionMode::Ask));
    assert_eq!(spec.working_dir.as_deref(), Some(FOLDER));

    let (code, res) = w.call(&w.person, Method::GET, MODELS, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a person has the pickers of the page: {res}");
    w.gone().await;
}
