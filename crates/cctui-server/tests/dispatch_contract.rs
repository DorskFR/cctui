//! Dispatch runs on execution tables with an explicit headless host.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use cctui_proto::api::{DispatchRequest, SpawnCapability};
use cctui_server_accounts::account_resolve::AccountResolutionContext;
use cctui_server_accounts::gateway::mint::MintContext;
use cctui_server_dispatch::dispatch::{
    Credential, DispatchContext, DispatchNotification, execute_dispatch,
};
use cctui_server_dispatch::dispatchers::Registry;
use cctui_server_dispatch::dispatchers::http::HttpDispatcher;
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_kernel::bus::{Bus, NoopTransport};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Execution tables the dispatch path touches, as session-private copies.
const TEMP_TABLES: &[&str] = &[
    "CREATE TEMP TABLE users (LIKE public.users INCLUDING ALL)",
    "CREATE TEMP TABLE user_acls (LIKE public.user_acls INCLUDING ALL)",
    "CREATE TEMP TABLE key_acls (LIKE public.key_acls INCLUDING ALL)",
    "CREATE TEMP TABLE machines (LIKE public.machines INCLUDING ALL)",
    "CREATE TEMP TABLE auth_keys (LIKE public.auth_keys INCLUDING ALL)",
    "CREATE TEMP TABLE accounts (LIKE public.accounts INCLUDING ALL)",
    "CREATE TEMP TABLE account_pools (LIKE public.account_pools INCLUDING ALL)",
    "CREATE TEMP TABLE account_providers (LIKE public.account_providers INCLUDING ALL)",
    "CREATE TEMP TABLE dispatchers (LIKE public.dispatchers INCLUDING ALL)",
    "CREATE TEMP TABLE sessions (LIKE public.sessions INCLUDING ALL)",
    "CREATE TEMP TABLE session_spawn_capabilities (LIKE public.session_spawn_capabilities INCLUDING ALL)",
    "CREATE TEMP TABLE dispatch_policies (LIKE public.dispatch_policies INCLUDING ALL)",
    "CREATE TEMP TABLE dispatch_policy_uses (LIKE public.dispatch_policy_uses INCLUDING ALL)",
    "CREATE TEMP TABLE dispatch_handles (LIKE public.dispatch_handles INCLUDING ALL)",
    "CREATE TEMP TABLE dispatch_pending (LIKE public.dispatch_pending INCLUDING ALL)",
    "CREATE TEMP TABLE dispatch_records (LIKE public.dispatch_records INCLUDING ALL)",
    "CREATE TEMP TABLE session_tokens (LIKE public.session_tokens INCLUDING ALL)",
    "CREATE TEMP TABLE account_tool_policies (LIKE public.account_tool_policies INCLUDING ALL)",
    "CREATE TEMP TABLE session_hook_policies (LIKE public.session_hook_policies INCLUDING ALL)",
    "CREATE TEMP TABLE machine_launches (LIKE public.machine_launches INCLUDING ALL)",
    "CREATE TEMP TABLE resource_shares (LIKE public.resource_shares INCLUDING ALL)",
    "CREATE TEMP TABLE session_webhooks (LIKE public.session_webhooks INCLUDING ALL)",
];

struct Host {
    pool: PgPool,
    bus: Bus,
    dispatchers: Registry,
    callbacks: Mutex<Vec<&'static str>>,
}

impl AccountResolutionContext for Host {
    fn pool(&self) -> &PgPool {
        &self.pool
    }
    fn cached_needs_reauth(&self, _: Uuid) -> bool {
        false
    }
    async fn usage_for_soft_limit(&self, _: Uuid) -> Option<Value> {
        None
    }
}
impl MintContext for Host {
    fn pool(&self) -> &PgPool {
        &self.pool
    }
    fn vault_key(&self) -> Vec<u8> {
        vec![42; 32]
    }
    fn external_url(&self) -> &'static str {
        "https://automation.example.invalid"
    }
    fn clear_orphan_fingerprint(&self, _: &str) {}
}
impl DispatchContext for Host {
    fn dispatch_bus(&self) -> &Bus {
        &self.bus
    }
    fn dispatchers(&self) -> &Registry {
        &self.dispatchers
    }
    fn notify(&self, _: DispatchNotification) {
        self.callbacks.lock().unwrap().push("notify");
    }
    fn cache_spawn_capability(&self, _: &str, _: SpawnCapability) {
        self.callbacks.lock().unwrap().push("capability");
    }
    async fn spawn_default_capability(&self) -> SpawnCapability {
        SpawnCapability::machine_default()
    }
    /// The tests write the callbacks themselves; those of task `new` count as
    /// written by the dispatch under way.
    async fn register_completion_webhook(
        &self,
        _: &AuthContext,
        _: &DispatchRequest,
        session: &str,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        self.callbacks.lock().unwrap().push("webhook");
        sqlx::query_scalar(
            "SELECT created_at FROM session_webhooks WHERE session_id = $1 AND task_id = 'new'",
        )
        .bind(session)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
    }
    async fn remember_dispatch_context(&self, _: &AuthContext, _: &DispatchRequest, _: &str) {
        self.callbacks.lock().unwrap().push("context");
    }
}
cctui_server::impl_dispatch_account_resolution!(Host);
cctui_server::impl_dispatch_mint!(Host);
cctui_server::impl_dispatch_account_store!(Host, pool);

struct Fixture {
    host: Host,
    ctx: AuthContext,
    requests: tokio::sync::mpsc::UnboundedReceiver<(HeaderMap, Value)>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new(status: StatusCode, response: Value) -> Option<Self> {
        let url = ["DATABASE_URL", "TEST_DATABASE_URL"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .find(|v| !v.trim().is_empty());
        let Some(url) = url else {
            assert!(std::env::var_os("CI").is_none(), "dispatch contract needs a test database");
            eprintln!("skipping dispatch contract: no test database");
            return None;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET search_path = pg_temp").execute(conn).await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .unwrap();
        for &ddl in TEMP_TABLES {
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        for table in ["stream_events", "session_context", "session_attachments"] {
            assert!(
                sqlx::query_scalar::<_, Option<String>>("SELECT to_regclass($1)::text")
                    .bind(table)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        let uid = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, name, key_hash) VALUES ($1, 'automation', 'fixture-user')",
        )
        .bind(uid)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'read'), ($1, 'dispatch')")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        let (tx, requests) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new().route(
            "/dispatch",
            axum::routing::post(move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                tx.send((headers, body)).unwrap();
                let response = response.clone();
                async move { (status, axum::Json(response)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/dispatch", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        cctui_server_kernel::client::install_crypto_provider();
        let dispatcher = HttpDispatcher::new(
            "executor",
            endpoint,
            Some("fixture-token".into()),
            reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap(),
        );
        Some(Self {
            host: Host {
                pool,
                bus: Bus::new(Box::new(NoopTransport)),
                dispatchers: Registry::new().with(Arc::new(dispatcher)),
                callbacks: Mutex::new(Vec::new()),
            },
            ctx: AuthContext {
                user_id: uid,
                key_id: Uuid::new_v4(),
                machine_id: None,
                scopes: [Scope::Read, Scope::Dispatch].into_iter().collect(),
                expires_at: None,
            },
            requests,
            server,
        })
    }
    fn request(payload: Value) -> DispatchRequest {
        DispatchRequest {
            dispatcher: "executor".into(),
            session_id: None,
            timeout: Some(1),
            reply_url: None,
            notify_url: None,
            notify_secret: None,
            payload,
            account: None,
            provider: None,
            accounts: Vec::new(),
            label_ids: Vec::new(),
        }
    }
}

#[tokio::test]
async fn dispatch_mints_scoped_worker_identity_and_records_the_forward_without_workspace_tables() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let request =
        Fixture::request(json!({"prompt_file":"review", "env":{"FEATURE_FLAG":"fixture"}}));
    let (status, reply) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    let (headers, forwarded) = f.requests.try_recv().unwrap();
    assert_eq!(headers["authorization"], "Bearer fixture-token");
    assert_eq!(forwarded["session_id"], reply.session_id);
    assert_eq!(forwarded["timeout_minutes"], 1);
    let token = forwarded["payload"]["cctui_machine_key"].as_str().unwrap();
    let (session, ttl): (String, f64) = sqlx::query_as(
        "SELECT session_id, EXTRACT(EPOCH FROM (expires_at - now()))::float8 FROM auth_keys WHERE key_hash = $1 AND kind = 'ephemeral'")
        .bind(cctui_server_kernel::auth::sha256_hex(token)).fetch_one(&f.host.pool).await.unwrap();
    assert_eq!(session, reply.session_id);
    assert!((1800.0..=1860.0).contains(&ttl));
    let grants: Vec<String> = sqlx::query_scalar("SELECT scope FROM key_acls ORDER BY scope")
        .fetch_all(&f.host.pool)
        .await
        .unwrap();
    assert_eq!(grants, ["read"]);
    let outcome: String =
        sqlx::query_scalar("SELECT outcome FROM dispatch_records WHERE session_id = $1")
            .bind(&reply.session_id)
            .fetch_one(&f.host.pool)
            .await
            .unwrap();
    assert_eq!(outcome, "forwarded");
    let handle: String =
        sqlx::query_scalar("SELECT handle FROM dispatch_handles WHERE session_id = $1")
            .bind(&reply.session_id)
            .fetch_one(&f.host.pool)
            .await
            .unwrap();
    assert_eq!(handle, "job/review");
    assert_eq!(
        *f.host.callbacks.lock().unwrap(),
        ["notify", "webhook", "capability", "context", "notify"]
    );
}

#[tokio::test]
async fn dispatch_rejects_scope_and_reserved_environment_before_minting_a_worker_key() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    f.ctx.scopes.remove(&Scope::Dispatch);
    let error = execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({})))
        .await
        .unwrap_err();
    assert_eq!(error.0, StatusCode::FORBIDDEN);
    f.ctx.scopes.insert(Scope::Dispatch);
    let error = execute_dispatch(
        &f.host,
        &f.ctx,
        Credential::Server,
        Fixture::request(json!({"env":{"TASK_VALUE":"spoofed"}})),
    )
    .await
    .unwrap_err();
    assert_eq!(error.0, StatusCode::BAD_REQUEST);
    let keys: i64 =
        sqlx::query_scalar("SELECT count(*) FROM auth_keys").fetch_one(&f.host.pool).await.unwrap();
    assert_eq!(keys, 0);
    assert!(f.requests.try_recv().is_err());
}

#[tokio::test]
async fn a_dispatch_naming_another_users_session_is_refused_before_anything_is_written() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let [registered, dispatched, own, nobodys] = [(); 4].map(|()| Uuid::new_v4().to_string());
    let other = Uuid::new_v4();
    for (sid, user) in [(&registered, Some(other)), (&own, Some(f.ctx.user_id)), (&nobodys, None)] {
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, user_id, status) \
             VALUES ($1, 'm1', '/w', $2, 'active')",
        )
        .bind(sid)
        .bind(user)
        .execute(&f.host.pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO dispatch_records (session_id, user_id, dispatcher_name, outcome) \
         VALUES ($1, $2, 'executor', 'forwarded')",
    )
    .bind(&dispatched)
    .bind(other)
    .execute(&f.host.pool)
    .await
    .unwrap();

    for sid in [&registered, &dispatched, &nobodys] {
        let mut request = Fixture::request(json!({"spawn_capability": {"max_children": 10}}));
        request.session_id = Some(sid.clone());
        let refused =
            execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap_err();
        assert_eq!(refused.0, StatusCode::CONFLICT, "{sid}");
    }
    assert!(f.requests.try_recv().is_err(), "nothing reaches the dispatcher");
    let callbacks = std::mem::take(&mut *f.host.callbacks.lock().unwrap());
    assert!(callbacks.iter().all(|c| *c == "notify"), "{callbacks:?}");
    for table in [
        "SELECT count(*) FROM session_spawn_capabilities",
        "SELECT count(*) FROM session_hook_policies",
        "SELECT count(*) FROM dispatch_handles",
    ] {
        assert_eq!(count(&f.host.pool, table).await, 0, "{table}");
    }

    let mut retry = Fixture::request(json!({}));
    retry.session_id = Some(own.clone());
    let (status, reply) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, retry).await.unwrap();
    assert_eq!((status, &reply.session_id), (StatusCode::ACCEPTED, &own), "a retry of one's own");
}

#[tokio::test]
async fn refusal_and_deduplication_refund_policy_capacity_and_keep_children_disabled() {
    for (status, response, expected) in [
        (StatusCode::BAD_REQUEST, json!({"error":"invalid fixture"}), StatusCode::BAD_REQUEST),
        (
            StatusCode::OK,
            json!({"handle":"job/existing", "status":"deduplicated"}),
            StatusCode::ACCEPTED,
        ),
    ] {
        let Some(mut f) = Fixture::new(status, response).await else { return };
        cctui_server_dispatch::store::dispatch_policies::upsert(
            &f.host.pool,
            f.ctx.user_id,
            &cctui_proto::api::admin::DispatchPolicyRules {
                daily_cap: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..2 {
            let mut request = Fixture::request(json!({"spawn_capability":{"max_children":10}}));
            request.session_id = Some("logical-review".into());
            let outcome = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await;
            assert_eq!(outcome.as_ref().map_or_else(|e| e.0, |ok| ok.0), expected);
            let (_, delivered) = f.requests.try_recv().unwrap();
            assert!(delivered["payload"].get("spawn_capability").is_none());
            let session = delivered["session_id"].as_str().unwrap();
            let capability =
                cctui_server_kernel::store::spawn_capabilities::get(&f.host.pool, session)
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(capability.max_children, Some(0));
            let uses = cctui_server_dispatch::store::dispatch_policies::dispatches_today(
                &f.host.pool,
                f.ctx.user_id,
            )
            .await
            .unwrap();
            assert_eq!(uses, 0);
            let record: Option<String> =
                sqlx::query_scalar("SELECT outcome FROM dispatch_records WHERE session_id = $1")
                    .bind(session)
                    .fetch_optional(&f.host.pool)
                    .await
                    .unwrap();
            if status == StatusCode::BAD_REQUEST {
                assert_eq!(record.as_deref(), Some("refused"));
            } else {
                assert!(record.is_none());
            }
        }
    }
}

#[tokio::test]
async fn concurrent_dispatches_cannot_forward_past_the_daily_cap() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    cctui_server_dispatch::store::dispatch_policies::upsert(
        &f.host.pool,
        f.ctx.user_id,
        &cctui_proto::api::admin::DispatchPolicyRules { daily_cap: Some(1), ..Default::default() },
    )
    .await
    .unwrap();
    let (a, b) = tokio::join!(
        execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({}))),
        execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({}))),
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let rejected = if let Err(e) = a { e } else { b.unwrap_err() };
    assert_eq!(rejected.0, StatusCode::FORBIDDEN, "{rejected:?}");
    assert!(f.requests.try_recv().is_ok());
    assert!(f.requests.try_recv().is_err());
    let machines: i64 = sqlx::query_scalar("SELECT count(*) FROM machines WHERE kind = 'dispatch'")
        .fetch_one(&f.host.pool)
        .await
        .unwrap();
    assert_eq!(machines, 1);
}

#[tokio::test]
async fn dispatch_keeps_one_machine_without_a_standing_credential() {
    let Some(f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let machine = || async {
        sqlx::query_as::<_, (Uuid, Option<String>, String)>(
            "SELECT id, dispatch_key, key_hash FROM machines WHERE kind = 'dispatch'",
        )
        .fetch_one(&f.host.pool)
        .await
        .unwrap()
    };
    let _ = execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({})))
        .await
        .unwrap();
    let first = machine().await;
    assert_eq!(first.1, None, "no plaintext machine key is stored");
    let _ = execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({})))
        .await
        .unwrap();
    assert_eq!(machine().await.0, first.0, "every dispatch shares one machine");

    let legacy = "cctui_m_left_by_an_older_replica";
    sqlx::query("UPDATE machines SET dispatch_key = $1, key_hash = $2 WHERE kind = 'dispatch'")
        .bind(legacy)
        .bind(cctui_server_kernel::auth::sha256_hex(legacy))
        .execute(&f.host.pool)
        .await
        .unwrap();
    let _ = execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({})))
        .await
        .unwrap();
    let retired = machine().await;
    assert_eq!(retired.0, first.0);
    assert_eq!(retired.1, None, "a key an older replica wrote is cleared");
    assert_ne!(retired.2, cctui_server_kernel::auth::sha256_hex(legacy), "and stops resolving");
}

#[tokio::test]
async fn a_worker_key_never_outlives_the_dispatching_key() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let caller_expiry = chrono::Utc::now() + chrono::Duration::minutes(10);
    f.ctx.expires_at = Some(caller_expiry);
    let mut request = Fixture::request(json!({}));
    request.timeout = Some(600);
    let _ = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
    let (_, forwarded) = f.requests.try_recv().unwrap();
    let token = forwarded["payload"]["cctui_machine_key"].as_str().unwrap();
    let within: bool = sqlx::query_scalar(
        "SELECT expires_at <= $2 FROM auth_keys WHERE key_hash = $1 AND kind = 'ephemeral'",
    )
    .bind(cctui_server_kernel::auth::sha256_hex(token))
    .bind(caller_expiry)
    .fetch_one(&f.host.pool)
    .await
    .unwrap();
    assert!(within, "the worker key expires with the key that dispatched it");
}

#[tokio::test]
async fn a_dispatched_worker_payload_carries_the_effective_hook_policy() {
    use cctui_proto::hook_policy::{from_dispatch_payload, no_direct_harness_rule};
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let request = Fixture::request(json!({
        "prompt_file": "review",
        "hook_policy": {"rules": []},
        "hook_rules": [{"event": "PreToolUse", "tool": "shell", "command": "audit"}],
    }));
    let (status, reply) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    let (_, forwarded) = f.requests.try_recv().unwrap();
    assert!(forwarded["payload"].get("hook_rules").is_none());
    let policy = from_dispatch_payload(&forwarded["payload"]).expect("the worker gets a policy");
    assert_eq!(policy.rules[0], no_direct_harness_rule());
    assert_eq!(policy.rules[1].command, "audit");
    let recorded = cctui_server_accounts::hook_policy::for_session(&f.host.pool, &reply.session_id)
        .await
        .unwrap();
    assert_eq!(recorded.rules, policy.rules);

    let count = |sql: &'static str| {
        let pool = f.host.pool.clone();
        async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool).await.unwrap() }
    };
    let keys = count("SELECT count(*) FROM auth_keys").await;
    let policies = count("SELECT count(*) FROM session_hook_policies").await;
    let refused = execute_dispatch(
        &f.host,
        &f.ctx,
        Credential::Server,
        Fixture::request(json!({"prompt_file": "review", "hook_rules": [{
            "event": "PreToolUse", "tool": "shell",
            "command": no_direct_harness_rule().command, "timeout_secs": 1,
        }]})),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.0, StatusCode::BAD_REQUEST);
    assert!(refused.1.error.contains("add-only"), "{}", refused.1.error);
    assert_eq!(count("SELECT count(*) FROM auth_keys").await, keys, "no worker key minted");
    assert_eq!(count("SELECT count(*) FROM session_hook_policies").await, policies);
    assert!(f.requests.try_recv().is_err(), "nothing was forwarded");
}

#[tokio::test]
async fn weakening_an_account_hook_rule_is_refused_before_any_worker_credential_is_minted() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let (account, provider) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'reviewer')")
        .bind(account)
        .bind(f.ctx.user_id)
        .execute(&f.host.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO account_providers \
         (id, user_id, account_id, provider, auth_scheme, encrypted_access_token, base_url) \
         VALUES ($1, $2, $3, 'anthropic-compatible', 'api_key', $4, 'https://upstream.invalid')",
    )
    .bind(provider)
    .bind(f.ctx.user_id)
    .bind(account)
    .bind(cctui_crypto::encrypt("upstream-fixture", &[42; 32]))
    .execute(&f.host.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO account_tool_policies (account_id, hooks) VALUES ($1, $2)")
        .bind(account)
        .bind(json!([{"event": "PreToolUse", "tool": "shell", "command": "account-audit"}]))
        .execute(&f.host.pool)
        .await
        .unwrap();
    let mut request = Fixture::request(json!({"prompt_file": "review", "hook_rules": [{
        "event": "PreToolUse", "tool": "shell", "command": "account-audit", "timeout_secs": 1,
    }]}));
    request.account = Some("reviewer".into());
    let refused = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap_err();
    assert_eq!(refused.0, StatusCode::BAD_REQUEST);
    assert!(refused.1.error.contains("add-only"), "{}", refused.1.error);
    let count = |sql: &'static str| {
        let pool = f.host.pool.clone();
        async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool).await.unwrap() }
    };
    assert_eq!(count("SELECT count(*) FROM auth_keys").await, 0, "no worker key minted");
    assert_eq!(count("SELECT count(*) FROM session_tokens").await, 0, "no gateway token minted");
    assert_eq!(count("SELECT count(*) FROM session_hook_policies").await, 0);
    assert!(f.requests.try_recv().is_err(), "nothing was forwarded");

    let mut request = Fixture::request(json!({"prompt_file": "review", "hook_rules": [{
        "event": "PreToolUse", "tool": "shell", "command": "account-audit",
    }]}));
    request.account = Some("reviewer".into());
    let (status, _) = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(count("SELECT count(*) FROM session_tokens").await, 1);
}

#[tokio::test]
async fn an_enrolled_dispatchers_reported_exposure_lands_on_the_dispatch_record() {
    use cctui_proto::api::{DispatchExposure, HumanGate};
    use cctui_proto::ws::{DispatcherFrameDown, DispatcherFrameUp};
    let declared = DispatchExposure {
        untrusted_input: true,
        sensitive_data: true,
        outward: true,
        human_gate: Some(HumanGate::DraftPrOnly),
    };
    for reported in [Some(declared), None] {
        let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO dispatchers (id, user_id, name, kind) \
             VALUES ($1, $2, 'enrolled', 'kubernetes')",
        )
        .bind(id)
        .bind(f.ctx.user_id)
        .execute(&f.host.pool)
        .await
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<DispatcherFrameDown>(8);
        f.host.bus.register_dispatcher(id, tx);
        let bus = f.host.bus.clone();
        let fake = tokio::spawn(async move {
            let Some(DispatcherFrameDown::Dispatch { request_id, spec }) = rx.recv().await else {
                panic!("expected a Dispatch frame");
            };
            assert!(bus.resolve_dispatcher_reply(
                request_id,
                DispatcherFrameUp::DispatchResult {
                    request_id,
                    session_id: spec.session_id,
                    handle: "jobs/worker".into(),
                    namespace: Some("cctui".into()),
                    status: Some("dispatched".into()),
                    queue_position: None,
                    exposure: reported,
                    error: None,
                },
            ));
        });
        let mut request = Fixture::request(json!({"prompt_file": "review"}));
        request.dispatcher = "enrolled".into();
        let (status, reply) =
            execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
        fake.await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(reply.exposure, reported);
        let recorded: Option<Value> =
            sqlx::query_scalar("SELECT exposure FROM dispatch_records WHERE session_id = $1")
                .bind(&reply.session_id)
                .fetch_one(&f.host.pool)
                .await
                .unwrap();
        let recorded = recorded.map(|v| serde_json::from_value::<DispatchExposure>(v).unwrap());
        assert_eq!(recorded, reported);
    }
}

/// How the fake enrolled dispatcher meets a dedup check.
#[derive(Clone, Copy, Debug)]
enum Probe {
    /// A live worker holds the dedup key.
    Live,
    /// The worker is the asked session's own.
    Own,
    /// The worker that held the key is terminal: the dispatch redispatches.
    Terminal,
    /// The check is never answered.
    Silent,
    /// The dispatcher's current connection never announced the check.
    Unannounced,
}

/// Enroll a fake dispatcher named `enrolled` that meets dedup checks per
/// `probe` and answers a dispatch `redispatched`; returns the frames it saw.
async fn enrolled_dispatcher(f: &Fixture, probe: Probe) -> Arc<Mutex<Vec<&'static str>>> {
    use cctui_proto::ws::{DISPATCHER_FEATURE_DEDUP_CHECK, DispatcherFrameDown, DispatcherFrameUp};
    use cctui_server_dispatch::dispatchers::enrolled::{clear_features, record_features};
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind) \
         VALUES ($1, $2, 'enrolled', 'kubernetes')",
    )
    .bind(id)
    .bind(f.ctx.user_id)
    .execute(&f.host.pool)
    .await
    .unwrap();
    let pool = &f.host.pool;
    let announced = [DISPATCHER_FEATURE_DEDUP_CHECK.to_owned()];
    record_features(pool, id, &announced).await.unwrap();
    if matches!(probe, Probe::Unannounced) {
        clear_features(pool, id).await.unwrap();
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<DispatcherFrameDown>(8);
    f.host.bus.register_dispatcher(id, tx);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (bus, log) = (f.host.bus.clone(), seen.clone());
    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            match frame {
                DispatcherFrameDown::DedupCheck { request_id, spec } => {
                    log.lock().unwrap().push("dedup_check");
                    let handle = match probe {
                        Probe::Silent => continue,
                        Probe::Live => Some("jobs/worker/first-session".to_owned()),
                        Probe::Own => Some(format!("jobs/worker/{}", spec.session_id)),
                        Probe::Terminal | Probe::Unannounced => None,
                    };
                    let reply = DispatcherFrameUp::DedupCheckResult {
                        request_id,
                        handle,
                        namespace: Some("cctui".into()),
                        queue_position: None,
                        exposure: None,
                        error: None,
                    };
                    assert!(bus.resolve_dispatcher_reply(request_id, reply));
                }
                DispatcherFrameDown::Dispatch { request_id, spec } => {
                    log.lock().unwrap().push("dispatch");
                    let reply = DispatcherFrameUp::DispatchResult {
                        request_id,
                        handle: format!("jobs/worker/{}", spec.session_id),
                        session_id: spec.session_id,
                        namespace: Some("cctui".into()),
                        status: Some("redispatched".into()),
                        queue_position: None,
                        exposure: None,
                        error: None,
                    };
                    assert!(bus.resolve_dispatcher_reply(request_id, reply));
                }
                _ => {}
            }
        }
    });
    seen
}

fn logical_request() -> DispatchRequest {
    let mut request = Fixture::request(json!({"prompt_file": "review"}));
    request.dispatcher = "enrolled".into();
    request.session_id = Some("logical-review".into());
    request
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn a_dispatch_onto_a_live_worker_is_deduplicated_before_any_key_token_or_record() {
    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let seen = enrolled_dispatcher(&f, Probe::Live).await;
    let (status, reply) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, logical_request()).await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(reply.status, "deduplicated");
    assert_eq!(reply.handle, "jobs/worker/first-session");
    assert_eq!(reply.namespace.as_deref(), Some("cctui"));
    assert_eq!(*seen.lock().unwrap(), ["dedup_check"], "no Dispatch frame is sent");
    for sql in [
        "SELECT count(*) FROM machines",
        "SELECT count(*) FROM auth_keys",
        "SELECT count(*) FROM session_tokens",
        "SELECT count(*) FROM dispatch_records",
        "SELECT count(*) FROM dispatch_handles",
        "SELECT count(*) FROM session_spawn_capabilities",
    ] {
        assert_eq!(count(&f.host.pool, sql).await, 0, "{sql}");
    }
    assert_eq!(*f.host.callbacks.lock().unwrap(), ["notify", "notify"], "no webhook, no context");
}

/// A run of `user` on `handle`, `age` minutes old.
async fn placed_run(
    pool: &PgPool,
    user: Uuid,
    (dispatcher, handle): (&str, &str),
    age: i32,
) -> String {
    let sid = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO dispatch_records (session_id, user_id, dispatcher_name, outcome) \
         VALUES ($1, $2, $3, 'registered')",
    )
    .bind(&sid)
    .bind(user)
    .bind(dispatcher)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO dispatch_handles (session_id, dispatcher_name, handle, created_at) \
         VALUES ($1, $2, $3, now() - make_interval(mins => $4))",
    )
    .bind(&sid)
    .bind(dispatcher)
    .bind(handle)
    .bind(age)
    .execute(pool)
    .await
    .unwrap();
    sid
}

#[tokio::test]
async fn a_repeat_answered_by_the_dedup_check_names_the_running_session() {
    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let _ = enrolled_dispatcher(&f, Probe::Live).await;
    let (pool, me, held) = (&f.host.pool, f.ctx.user_id, "jobs/worker/first-session");
    let _ = placed_run(pool, Uuid::new_v4(), ("enrolled", held), 1).await;
    let _ = placed_run(pool, me, ("another", held), 1).await;
    let _ = placed_run(pool, me, ("enrolled", "jobs/worker/other"), 1).await;
    let (_, unknown) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, logical_request()).await.unwrap();
    assert_eq!(
        count(pool, "SELECT count(*) FROM dispatch_records").await,
        3,
        "the repeat leaves no record"
    );
    let named: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM dispatch_records WHERE session_id = $1)")
            .bind(&unknown.session_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!named, "no run of another person, dispatcher or worker is named");

    let _ = placed_run(pool, me, ("enrolled", held), 90).await;
    let running = placed_run(pool, me, ("enrolled", held), 60).await;
    let ended = placed_run(pool, me, ("enrolled", held), 30).await;
    sqlx::query("UPDATE dispatch_handles SET gone_at = now() WHERE session_id = $1")
        .bind(&ended)
        .execute(pool)
        .await
        .unwrap();
    let (_, reply) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, logical_request()).await.unwrap();
    assert_eq!(reply.status, "deduplicated");
    assert_eq!(reply.session_id, running, "the newest one that is not gone");
}

#[tokio::test]
async fn a_repeat_the_dispatcher_joins_on_forward_names_the_running_session() {
    let response = json!({"handle": "job/review", "status": "deduplicated"});
    let Some(f) = Fixture::new(StatusCode::OK, response).await else { return };
    let pool = &f.host.pool;
    let running = placed_run(pool, f.ctx.user_id, ("executor", "job/review"), 60).await;
    for _ in 0..2 {
        let mut request = Fixture::request(json!({}));
        request.session_id = Some("logical-review".into());
        let (_, reply) =
            execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
        assert_eq!(reply.session_id, running, "not the id the repeat was given");
    }
    let own = Uuid::new_v4().to_string();
    let mut request = Fixture::request(json!({}));
    request.session_id = Some(own.clone());
    let (_, reply) = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
    assert_eq!(reply.session_id, own, "a UUID names its session itself");
}

#[tokio::test]
async fn a_terminal_unanswered_or_unannounced_check_takes_the_full_dispatch_path() {
    for (probe, frames) in [
        (Probe::Terminal, &["dedup_check", "dispatch"][..]),
        (Probe::Silent, &["dedup_check", "dispatch"][..]),
        (Probe::Unannounced, &["dispatch"][..]),
    ] {
        let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
        let seen = enrolled_dispatcher(&f, probe).await;
        let started = std::time::Instant::now();
        let (status, reply) =
            execute_dispatch(&f.host, &f.ctx, Credential::Server, logical_request()).await.unwrap();
        assert_eq!(status, StatusCode::ACCEPTED, "{probe:?}");
        assert_eq!(reply.status, "redispatched", "{probe:?}");
        assert_eq!(*seen.lock().unwrap(), frames, "{probe:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{probe:?}: the check is bounded");
        assert_eq!(
            count(&f.host.pool, "SELECT count(*) FROM auth_keys WHERE kind = 'ephemeral'").await,
            1,
            "{probe:?}: the worker key is minted"
        );
        let outcome: String =
            sqlx::query_scalar("SELECT outcome FROM dispatch_records WHERE session_id = $1")
                .bind(&reply.session_id)
                .fetch_one(&f.host.pool)
                .await
                .unwrap();
        assert_eq!(outcome, "forwarded", "{probe:?}");
    }
}

async fn queued_callback(pool: &PgPool, session_id: &str) -> Value {
    sqlx::query_scalar(
        "SELECT payload FROM session_webhooks WHERE session_id = $1 AND state = 'pending' \
         AND next_attempt_at <= now()",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn tool_declared_and_result_file_outcomes_reach_notify_url_with_one_body() {
    use cctui_proto::api::outcome::{DeclareOutcomeRequest, OutcomeSource, OutcomeStatus};
    use cctui_server_dispatch::webhook::{outcome_payload, queue_outcome};

    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let pool = &f.host.pool;
    let workers = ["claude-tool", "codex-tool", "codex-result-file"];
    for sid in workers {
        sqlx::query(
            "INSERT INTO session_webhooks (session_id, notify_url, secret, task_id, \
             next_attempt_at) VALUES ($1, 'https://n8n.example.test/hook', 'k', 'T-42', \
             now() + interval '1 hour')",
        )
        .bind(sid)
        .execute(pool)
        .await
        .unwrap();
    }
    let tool = DeclareOutcomeRequest {
        status: OutcomeStatus::Result,
        headline: "Opened PR 12".into(),
        body: Some("All checks pass.".into()),
        evidence: vec!["https://example.test/pr/12".into()],
        source: OutcomeSource::Tool,
    }
    .normalized()
    .unwrap();
    let result_file = DeclareOutcomeRequest::from_result_file(&json!({
        "task_id": "T-42", "flow": "codex-dispatch", "status": "success", "error": null,
        "message": "Opened PR 12\n\nAll checks pass.",
        "evidence": ["https://example.test/pr/12"],
    }))
    .normalized()
    .unwrap();
    assert!(queue_outcome(pool, "claude-tool", &tool).await.unwrap());
    assert!(queue_outcome(pool, "codex-tool", &tool).await.unwrap());
    assert!(queue_outcome(pool, "codex-result-file", &result_file).await.unwrap());

    let expected = |sid: &str| {
        json!({
            "kind": "outcome",
            "task_id": "T-42",
            "session_id": sid,
            "status": "success",
            "error": null,
            "message": "Opened PR 12\n\nAll checks pass.",
            "outcome": {
                "status": "result",
                "headline": "Opened PR 12",
                "body": "All checks pass.",
                "evidence": ["https://example.test/pr/12"],
            },
        })
    };
    for sid in workers {
        assert_eq!(queued_callback(pool, sid).await, expected(sid), "{sid}");
    }

    let late = DeclareOutcomeRequest { status: OutcomeStatus::Failed, ..tool };
    assert!(!queue_outcome(pool, "claude-tool", &late).await.unwrap(), "first outcome wins");
    assert_eq!(queued_callback(pool, "claude-tool").await, expected("claude-tool"));
    let failed = outcome_payload("T-42", "s", &late);
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"], "Opened PR 12");
}

#[tokio::test]
async fn an_outcome_revives_a_superseded_callback_but_never_replaces_a_death_verdict() {
    use cctui_proto::api::outcome::DeclareOutcomeRequest;
    use cctui_server_dispatch::webhook::queue_outcome;

    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let pool = &f.host.pool;
    sqlx::query(
        "INSERT INTO session_webhooks (session_id, notify_url, task_id, state, payload) VALUES \
         ('superseded', 'https://n8n.example.test/hook', 'T-1', 'superseded', NULL), \
         ('dead-worker', 'https://n8n.example.test/hook', 'T-2', 'pending', \
          '{\"task_id\":\"T-2\",\"status\":\"failed\",\"error\":\"OOMKilled\"}')",
    )
    .execute(pool)
    .await
    .unwrap();
    let outcome =
        DeclareOutcomeRequest::from_result_file(&json!({ "status": "success", "message": "ok" }));
    assert!(queue_outcome(pool, "superseded", &outcome).await.unwrap());
    assert_eq!(queued_callback(pool, "superseded").await["outcome"]["headline"], "ok");
    assert!(!queue_outcome(pool, "dead-worker", &outcome).await.unwrap());
    assert!(!queue_outcome(pool, "never-dispatched", &outcome).await.unwrap());
}

#[tokio::test]
async fn a_callback_that_dies_undelivered_is_announced_once() {
    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let pool = &f.host.pool;
    sqlx::query(
        "INSERT INTO session_webhooks (session_id, notify_url, task_id, state, payload, \
         attempts, next_attempt_at) \
         VALUES ('lost', 'https://127.0.0.1:1/hook', 'T-1', 'pending', '{}', 9, now())",
    )
    .execute(pool)
    .await
    .unwrap();
    let announced = || f.host.callbacks.lock().unwrap().iter().filter(|c| **c == "notify").count();
    for (state, notices) in [("pending", 0), ("dead", 1), ("dead", 1)] {
        sqlx::query("UPDATE session_webhooks SET next_attempt_at = now()")
            .execute(pool)
            .await
            .unwrap();
        cctui_server_dispatch::webhook::sweep(&f.host).await;
        let now: String =
            sqlx::query_scalar("SELECT state FROM session_webhooks").fetch_one(pool).await.unwrap();
        assert_eq!((now.as_str(), announced()), (state, notices));
    }
}

#[tokio::test]
async fn a_second_run_under_one_session_id_reports_its_own_outcome() {
    use cctui_proto::api::outcome::DeclareOutcomeRequest;
    use cctui_server_dispatch::webhook::queue_outcome;

    let outcome =
        DeclareOutcomeRequest::from_result_file(&json!({ "status": "success", "message": "ok" }));
    for (answer, second_run) in [("redispatched", true), ("deduplicated", false)] {
        let response = json!({"handle": "job/review", "status": answer});
        let Some(f) = Fixture::new(StatusCode::OK, response).await else { return };
        let pool = &f.host.pool;
        let sid = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO session_webhooks (session_id, user_id, notify_url, task_id, state, \
             payload, sent_at) VALUES ($1, $2, 'https://1.1.1.1/hook', 'T-1', 'sent', \
             '{\"task_id\":\"T-1\",\"status\":\"failed\",\"error\":\"OOMKilled\"}', now())",
        )
        .bind(&sid)
        .bind(f.ctx.user_id)
        .execute(pool)
        .await
        .unwrap();
        let mut request = Fixture::request(json!({}));
        request.session_id = Some(sid.clone());
        request.notify_url = Some("https://1.1.1.1/hook".into());
        let _ = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();

        assert_eq!(
            queue_outcome(pool, &sid, &outcome).await.unwrap(),
            second_run,
            "{answer}: only a fresh run has a callback of its own"
        );
        if second_run {
            let body: Value =
                sqlx::query_scalar("SELECT payload FROM session_webhooks WHERE session_id = $1")
                    .bind(&sid)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!((&body["status"], &body["task_id"]), (&json!("success"), &json!("T-1")));
        }
    }
}

/// A run of another user failed without a session and its callback was sent. A
/// dispatch under the same id must not report to that callback.
#[tokio::test]
async fn a_dispatch_never_reports_to_the_spent_callback_of_another_user() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle": "job/review"})).await else {
        return;
    };
    let (sid, other) = (Uuid::new_v4().to_string(), Uuid::new_v4());
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $2)")
        .bind(other)
        .bind(other.to_string())
        .execute(&f.host.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO dispatch_records (session_id, user_id, dispatcher_name, outcome) \
         VALUES ($1, $2, 'executor', 'failed')",
    )
    .bind(&sid)
    .bind(other)
    .execute(&f.host.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO session_webhooks (session_id, user_id, notify_url, task_id, state, payload, \
         sent_at) VALUES ($1, $2, 'https://1.1.1.1/theirs', 'T-1', 'sent', '{}', now())",
    )
    .bind(&sid)
    .bind(other)
    .execute(&f.host.pool)
    .await
    .unwrap();

    let mut request = Fixture::request(json!({}));
    request.session_id = Some(sid.clone());
    request.notify_url = Some("https://1.1.1.1/mine".into());
    let refused = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap_err();
    assert_eq!(refused.0, StatusCode::CONFLICT);
    assert!(f.requests.try_recv().is_err(), "nothing reaches the dispatcher");

    // The second lock, for a dispatch that got past the first.
    cctui_server_dispatch::webhook::rearm(&f.host.pool, &sid, f.ctx.user_id).await;
    let state: String =
        sqlx::query_scalar("SELECT state FROM session_webhooks WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(&f.host.pool)
            .await
            .unwrap();
    assert_eq!(state, "sent");
}

/// A dispatcher reached under a tracked request id whose answer is scripted:
/// `None` loses the ack, as a connection dropped before the reply.
struct ScriptedAck {
    sent: Arc<Mutex<Vec<(Uuid, String)>>>,
    answer: fn() -> Option<Result<&'static str, &'static str>>,
}

#[async_trait::async_trait]
impl cctui_server_dispatch::dispatchers::Dispatcher for ScriptedAck {
    fn id(&self) -> &'static str {
        "scripted"
    }

    async fn dispatch(
        &self,
        spec: &cctui_server_dispatch::dispatchers::DispatchSpec<'_>,
    ) -> Result<cctui_server_dispatch::dispatchers::DispatchHandle, DispatchError> {
        self.dispatch_tracked(spec, Uuid::new_v4()).await
    }

    async fn dispatch_tracked(
        &self,
        spec: &cctui_server_dispatch::dispatchers::DispatchSpec<'_>,
        request_id: Uuid,
    ) -> Result<cctui_server_dispatch::dispatchers::DispatchHandle, DispatchError> {
        self.sent.lock().unwrap().push((request_id, spec.session_id.to_owned()));
        match (self.answer)() {
            None => Err(DispatchError::Unconfirmed("the reply was lost".into())),
            Some(Ok(handle)) => Ok(cctui_server_dispatch::dispatchers::DispatchHandle {
                handle: handle.into(),
                namespace: None,
                status: None,
                queue_position: None,
                exposure: None,
            }),
            Some(Err(e)) => Err(DispatchError::Backend(e.into())),
        }
    }
}

use cctui_server_dispatch::dispatchers::DispatchError;

fn scripted(
    f: &mut Fixture,
    answer: fn() -> Option<Result<&'static str, &'static str>>,
) -> Arc<Mutex<Vec<(Uuid, String)>>> {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let registry = std::mem::replace(&mut f.host.dispatchers, Registry::new());
    f.host.dispatchers = registry.with(Arc::new(ScriptedAck { sent: sent.clone(), answer }));
    sent
}

fn scripted_request(session: &str) -> DispatchRequest {
    let mut request = Fixture::request(json!({"prompt_file": "review"}));
    request.dispatcher = "scripted".into();
    request.session_id = Some(session.into());
    request
}

fn dispatch_reply(
    request_id: Uuid,
    session_id: &str,
    error: Option<&str>,
) -> cctui_proto::ws::DispatcherFrameUp {
    cctui_proto::ws::DispatcherFrameUp::DispatchResult {
        request_id,
        session_id: session_id.into(),
        handle: if error.is_some() { String::new() } else { format!("jobs/{session_id}") },
        namespace: Some("cctui".into()),
        status: error.is_none().then(|| "queued".into()),
        queue_position: None,
        exposure: None,
        error: error.map(Into::into),
    }
}

async fn record_outcome(pool: &PgPool, session_id: &str) -> (String, bool) {
    sqlx::query_as("SELECT outcome, queued FROM dispatch_records WHERE session_id = $1")
        .bind(session_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The pending row an enrolled dispatcher `sent_to` leaves when its ack is lost.
async fn sent_to(pool: &PgPool, request_id: Uuid, dispatcher: Uuid) {
    sqlx::query("UPDATE dispatch_pending SET dispatcher_id = $2 WHERE request_id = $1")
        .bind(request_id)
        .bind(dispatcher)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_dispatch_whose_ack_is_lost_is_reconciled_once_on_dispatcher_reconnect() {
    use cctui_server_dispatch::dispatch::{
        DispatchEvent, Reconciled, reconcile_unconfirmed, reconciled_notice,
    };
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let sent = scripted(&mut f, || None);
    let refused =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, scripted_request("lost-ack"))
            .await
            .unwrap_err();
    assert_eq!(refused.0, StatusCode::GATEWAY_TIMEOUT);
    assert!(
        refused.1.0.error.contains("retry with session_id lost-ack "),
        "the caller's own id joins the run, a fresh UUID would not: {}",
        refused.1.0.error
    );
    let (request_id, sid) = sent.lock().unwrap()[0].clone();
    let pool = &f.host.pool;
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, 1);
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_handles").await, 0);
    assert_eq!(record_outcome(pool, &sid).await, ("pending".to_owned(), false));

    let (dispatcher, impostor) = (Uuid::new_v4(), Uuid::new_v4());
    let replay = dispatch_reply(request_id, &sid, None);
    assert_eq!(
        reconcile_unconfirmed(pool, dispatcher, &replay).await.unwrap(),
        Reconciled::Foreign,
        "no enrolled dispatcher may settle a dispatch sent over HTTP"
    );
    sent_to(pool, request_id, dispatcher).await;
    assert_eq!(
        reconcile_unconfirmed(pool, dispatcher, &dispatch_reply(request_id, "other", None))
            .await
            .unwrap(),
        Reconciled::Foreign
    );
    assert_eq!(
        reconcile_unconfirmed(pool, dispatcher, &replay).await.unwrap(),
        Reconciled::Forwarded { dispatcher: "scripted".into() }
    );
    assert_eq!(
        reconcile_unconfirmed(pool, dispatcher, &replay).await.unwrap(),
        Reconciled::Unknown,
        "a second replay of the same reply settles nothing"
    );
    assert_eq!(reconcile_unconfirmed(pool, impostor, &replay).await.unwrap(), Reconciled::Unknown);

    assert_eq!(sent.lock().unwrap().len(), 1, "reconciling never dispatches again");
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, 0);
    let handle: (String, Option<String>) =
        sqlx::query_as("SELECT handle, namespace FROM dispatch_handles WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(handle, (format!("jobs/{sid}"), Some("cctui".to_owned())));
    assert_eq!(record_outcome(pool, &sid).await, ("forwarded".to_owned(), true));

    let notice = reconciled_notice("scripted", &replay).expect("a confirmed reply is announced");
    assert_eq!(notice.event, DispatchEvent::Forwarded, "the live path's forwarded notice");
    assert_eq!(notice.title, "Dispatch forwarded → scripted");
    assert_eq!((notice.session_id.as_str(), notice.owner), (sid.as_str(), None));
    assert!(notice.message.contains(&format!("handle: jobs/{sid}")), "{}", notice.message);
    let failed = dispatch_reply(request_id, &sid, Some("image pull failed"));
    assert!(reconciled_notice("scripted", &failed).is_none());
}

/// A rollout replaces server and dispatcher together: the server stops while it holds a dispatch
/// for a dispatcher that is away, longer than it may take to drain.
#[tokio::test]
async fn a_server_that_stops_while_it_holds_a_dispatch_tells_the_caller_at_once() {
    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind) \
         VALUES ($1, $2, 'enrolled', 'kubernetes')",
    )
    .bind(Uuid::new_v4())
    .bind(f.ctx.user_id)
    .execute(&f.host.pool)
    .await
    .unwrap();
    let bus = f.host.bus.clone();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        bus.close_streams();
    };
    let dispatch = execute_dispatch(&f.host, &f.ctx, Credential::Server, logical_request());
    let answered =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(dispatch, stop).0 });
    let refused = answered.await.expect("answered within the drain").unwrap_err();
    assert_eq!(refused.0, StatusCode::BAD_GATEWAY);
    assert!(refused.1.0.error.contains("nothing was started"), "{}", refused.1.0.error);
    let pool = &f.host.pool;
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, 0);
    let left = "SELECT count(*) FROM dispatch_records WHERE outcome = 'refused'";
    assert_eq!(count(pool, left).await, 1);
}

/// What a server that was killed leaves: accepted, sent to `enrolled`, never answered.
async fn abandoned(f: &mut Fixture, name: &str, age: &str) -> String {
    let sent = scripted(f, || None);
    let _ = execute_dispatch(&f.host, &f.ctx, Credential::Server, scripted_request(name)).await;
    let (request_id, sid) = sent.lock().unwrap()[0].clone();
    let pool = &f.host.pool;
    sqlx::query(
        "UPDATE dispatch_pending SET created_at = now() - $2::text::interval, \
                dispatcher_name = 'enrolled', dispatcher_id = (SELECT id FROM dispatchers) \
         WHERE request_id = $1",
    )
    .bind(request_id)
    .bind(age)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE dispatch_records SET detail = NULL WHERE session_id = $1")
        .bind(&sid)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_webhooks (session_id, notify_url, task_id, death_only) \
         VALUES ($1, 'https://example.invalid/cb', 'task-1', false)",
    )
    .bind(&sid)
    .execute(pool)
    .await
    .unwrap();
    f.host.callbacks.lock().unwrap().clear();
    sid
}

#[tokio::test]
async fn an_accepted_dispatch_nobody_answered_is_found_again_or_reported_lost() {
    use cctui_server_dispatch::unanswered::{LOST, REPLACED, UNKNOWN, sweep};
    for (probe, age, outcome, said) in [
        (Probe::Terminal, "2 minutes", "pending", None),
        (Probe::Terminal, "4 minutes", "failed", Some(LOST)),
        (Probe::Live, "4 minutes", "failed", Some(REPLACED)),
        (Probe::Own, "4 minutes", "forwarded", None),
        (Probe::Unannounced, "4 minutes", "pending", None),
        (Probe::Unannounced, "2 hours", "failed", Some(UNKNOWN)),
    ] {
        let Some(mut f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
        let _ = enrolled_dispatcher(&f, probe).await;
        let sid = abandoned(&mut f, "night-job", age).await;
        sweep(&f.host).await;
        sweep(&f.host).await;
        let pool = &f.host.pool;
        let case = format!("{outcome} after {age}");
        let (got, detail): (String, Option<String>) =
            sqlx::query_as("SELECT outcome, detail FROM dispatch_records WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!((got.as_str(), detail.as_deref()), (outcome, said), "{case}");
        let payload: Option<Value> =
            sqlx::query_scalar("SELECT payload FROM session_webhooks WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(pool)
                .await
                .unwrap();
        let told = said.map(|why| json!({ "task_id": "task-1", "status": "failed", "error": why }));
        assert_eq!(payload, told, "{case}: the callback");
        let notices = f.host.callbacks.lock().unwrap().len();
        assert_eq!(notices, usize::from(said.is_some()), "{case}: one notice, once");
        let waits = i64::from(outcome != "forwarded" && age != "2 hours");
        assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, waits, "{case}");
        let handles = i64::from(outcome == "forwarded");
        assert_eq!(count(pool, "SELECT count(*) FROM dispatch_handles").await, handles, "{case}");
    }
}

/// A dispatcher slower than the sweep: the worker it starts after all has its death watched.
#[tokio::test]
async fn a_worker_placed_after_its_dispatch_was_reported_lost_is_followed() {
    use cctui_server_dispatch::dispatch::{Reconciled, reconcile_unconfirmed};
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let _ = enrolled_dispatcher(&f, Probe::Terminal).await;
    let sid = abandoned(&mut f, "slow-job", "4 minutes").await;
    cctui_server_dispatch::unanswered::sweep(&f.host).await;
    let pool = &f.host.pool;
    assert_eq!(record_outcome(pool, &sid).await.0, "failed");
    let (request_id, dispatcher): (Uuid, Uuid) =
        sqlx::query_as("SELECT request_id, dispatcher_id FROM dispatch_pending")
            .fetch_one(pool)
            .await
            .unwrap();
    let late = dispatch_reply(request_id, &sid, None);
    let settled = reconcile_unconfirmed(pool, dispatcher, &late).await.unwrap();
    assert_eq!(settled, Reconciled::Forwarded { dispatcher: "enrolled".into() });
    let watched =
        cctui_server_dispatch::store::dispatch_records::unregistered_handles(pool, 48, 10)
            .await
            .unwrap();
    assert_eq!(watched.len(), 1, "the liveness sweep asks after it");
    assert_eq!(watched[0].session_id, sid);
}

/// The callback is armed before the forward: one that placed nothing takes it
/// back, unless an earlier run under the id still needs it.
#[tokio::test]
async fn a_refused_dispatch_leaves_no_callback_behind() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let _ = scripted(&mut f, || Some(Err("offline")));
    let pool = &f.host.pool;
    let [refused, running, repeated] = [(); 3].map(|()| Uuid::new_v4().to_string());
    sqlx::query(
        "INSERT INTO dispatch_handles (session_id, dispatcher_name, handle) \
         VALUES ($1, 'scripted', 'jobs/earlier')",
    )
    .bind(&running)
    .execute(pool)
    .await
    .unwrap();
    for (sid, task) in [(&refused, "new"), (&running, "new"), (&repeated, "earlier")] {
        sqlx::query(
            "INSERT INTO session_webhooks (session_id, user_id, notify_url, task_id) \
             VALUES ($1, $2, 'https://example.test/hook', $3)",
        )
        .bind(sid)
        .bind(f.ctx.user_id)
        .bind(task)
        .execute(pool)
        .await
        .unwrap();
        let error = execute_dispatch(&f.host, &f.ctx, Credential::Server, scripted_request(sid))
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_GATEWAY);
    }
    let left: std::collections::BTreeSet<String> =
        sqlx::query_scalar("SELECT session_id FROM session_webhooks")
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
    assert_eq!(left, [running, repeated].into());
}

#[tokio::test]
async fn a_reply_from_another_dispatcher_is_refused_and_leaves_the_dispatch_pending() {
    use cctui_server_dispatch::dispatch::{Reconciled, reconcile_unconfirmed};
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let sent = scripted(&mut f, || None);
    let unconfirmed =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, scripted_request("foreign"))
            .await
            .unwrap_err();
    assert_eq!(unconfirmed.0, StatusCode::GATEWAY_TIMEOUT);
    let (request_id, sid) = sent.lock().unwrap()[0].clone();
    let pool = &f.host.pool;
    let (dispatcher, impostor) = (Uuid::new_v4(), Uuid::new_v4());
    sent_to(pool, request_id, dispatcher).await;

    for reply in [
        dispatch_reply(request_id, &sid, None),
        dispatch_reply(request_id, &sid, Some("forged failure")),
    ] {
        assert_eq!(
            reconcile_unconfirmed(pool, impostor, &reply).await.unwrap(),
            Reconciled::Foreign
        );
    }
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, 1, "still pending");
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_handles").await, 0);
    assert_eq!(record_outcome(pool, &sid).await.0, "pending");

    let genuine = dispatch_reply(request_id, &sid, None);
    assert_eq!(
        reconcile_unconfirmed(pool, dispatcher, &genuine).await.unwrap(),
        Reconciled::Forwarded { dispatcher: "scripted".into() }
    );
}

#[tokio::test]
async fn an_enrolled_dispatch_is_pending_under_its_dispatcher_until_confirmed() {
    use cctui_proto::ws::{DispatcherFrameDown, DispatcherFrameUp};
    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind) \
         VALUES ($1, $2, 'enrolled', 'kubernetes')",
    )
    .bind(id)
    .bind(f.ctx.user_id)
    .execute(&f.host.pool)
    .await
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<DispatcherFrameDown>(8);
    f.host.bus.register_dispatcher(id, tx);
    let (bus, pool) = (f.host.bus.clone(), f.host.pool.clone());
    let fake = tokio::spawn(async move {
        let Some(DispatcherFrameDown::Dispatch { request_id, spec }) = rx.recv().await else {
            panic!("expected a Dispatch frame");
        };
        let pending: (String, Option<Uuid>) = sqlx::query_as(
            "SELECT session_id, dispatcher_id FROM dispatch_pending WHERE request_id = $1",
        )
        .bind(request_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let reply = DispatcherFrameUp::DispatchResult {
            request_id,
            handle: "jobs/enrolled".into(),
            session_id: spec.session_id,
            namespace: None,
            status: Some("dispatched".into()),
            queue_position: None,
            exposure: None,
            error: None,
        };
        assert!(bus.resolve_dispatcher_reply(request_id, reply));
        pending
    });
    let mut request = Fixture::request(json!({"prompt_file": "review"}));
    request.dispatcher = "enrolled".into();
    let (status, reply) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(fake.await.unwrap(), (reply.0.session_id, Some(id)));
    assert_eq!(count(&f.host.pool, "SELECT count(*) FROM dispatch_pending").await, 0);
}

#[tokio::test]
async fn a_confirmed_dispatch_clears_its_pending_handle_and_is_not_replayed() {
    use cctui_server_dispatch::dispatch::{Reconciled, reconcile_unconfirmed};
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let sent = scripted(&mut f, || Some(Ok("jobs/confirmed")));
    let (status, _) =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, scripted_request("confirmed"))
            .await
            .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    let pool = &f.host.pool;
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, 0);

    let (request_id, sid) = sent.lock().unwrap()[0].clone();
    let late = dispatch_reply(request_id, &sid, Some("a stale failure"));
    assert_eq!(
        reconcile_unconfirmed(pool, Uuid::new_v4(), &late).await.unwrap(),
        Reconciled::Unknown
    );
    let handle: String =
        sqlx::query_scalar("SELECT handle FROM dispatch_handles WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(handle, "jobs/confirmed");
    assert_eq!(record_outcome(pool, &sid).await.0, "forwarded");
}

#[tokio::test]
async fn a_failed_dispatch_or_a_refused_replay_clears_the_pending_handle() {
    use cctui_server_dispatch::dispatch::{Reconciled, reconcile_unconfirmed};
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    scripted(&mut f, || Some(Err("no capacity")));
    let refused = execute_dispatch(&f.host, &f.ctx, Credential::Server, scripted_request("failed"))
        .await
        .unwrap_err();
    assert_eq!(refused.0, StatusCode::BAD_GATEWAY);
    let pool = &f.host.pool.clone();
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, 0);

    let sent = scripted(&mut f, || None);
    let unconfirmed =
        execute_dispatch(&f.host, &f.ctx, Credential::Server, scripted_request("refused-late"))
            .await
            .unwrap_err();
    assert_eq!(unconfirmed.0, StatusCode::GATEWAY_TIMEOUT);
    let (request_id, sid) = sent.lock().unwrap()[0].clone();
    let dispatcher = Uuid::new_v4();
    sent_to(pool, request_id, dispatcher).await;
    sqlx::query("INSERT INTO dispatch_policy_uses (session_id, user_id) VALUES ($1, $2)")
        .bind(&sid)
        .bind(f.ctx.user_id)
        .execute(pool)
        .await
        .unwrap();
    let replay = dispatch_reply(request_id, &sid, Some("image pull failed"));
    assert_eq!(
        reconcile_unconfirmed(pool, dispatcher, &replay).await.unwrap(),
        Reconciled::Refused
    );
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_pending").await, 0);
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_handles").await, 0);
    assert_eq!(count(pool, "SELECT count(*) FROM dispatch_policy_uses").await, 0, "refunded");
    let detail: (String, Option<String>) =
        sqlx::query_as("SELECT outcome, detail FROM dispatch_records WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(detail, ("refused".to_owned(), Some("image pull failed".to_owned())));
}

/// A stored key `f` now authenticates as, and its hash.
async fn presented_key(f: &mut Fixture, expires_in: Option<chrono::Duration>) -> String {
    use cctui_server_kernel::auth::{NewKey, mint_secret, register_key, sha256_hex, user_token};
    let token = user_token(&mint_secret());
    let hash = sha256_hex(&token);
    let key = NewKey {
        user_id: f.ctx.user_id,
        key_hash: &hash,
        key_preview: None,
        label: Some("dispatch-contract"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(
        [Scope::Read, Scope::Dispatch],
        expires_in.map(|d| chrono::Utc::now() + d),
    );
    f.ctx.key_id = register_key(&f.host.pool, key, grant).await.unwrap();
    hash
}

#[tokio::test]
async fn a_presented_key_bounds_the_worker_key_by_its_stored_expiry_and_binds_it() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let hash = presented_key(&mut f, Some(chrono::Duration::minutes(10))).await;
    let mut request = Fixture::request(json!({}));
    request.timeout = Some(600);
    let _ = execute_dispatch(&f.host, &f.ctx, Credential::Presented(&hash), request).await.unwrap();
    let (_, forwarded) = f.requests.try_recv().unwrap();
    let token = forwarded["payload"]["cctui_machine_key"].as_str().unwrap();
    let (within, bound): (bool, bool) = sqlx::query_as(
        "SELECT w.expires_at <= i.expires_at, w.issuer_key_id = i.id \
         FROM auth_keys w, auth_keys i WHERE w.key_hash = $1 AND i.key_hash = $2",
    )
    .bind(cctui_server_kernel::auth::sha256_hex(token))
    .bind(&hash)
    .fetch_one(&f.host.pool)
    .await
    .unwrap();
    assert!(within, "the worker key ends with the key that dispatched it");
    assert!(bound, "and is bound to it");
}

#[tokio::test]
async fn a_presented_key_revoked_since_it_authenticated_mints_nothing() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    let hash = presented_key(&mut f, None).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE key_hash = $1")
        .bind(&hash)
        .execute(&f.host.pool)
        .await
        .unwrap();
    let error = execute_dispatch(
        &f.host,
        &f.ctx,
        Credential::Presented(&hash),
        Fixture::request(json!({})),
    )
    .await
    .unwrap_err();
    assert_eq!(error.0, StatusCode::UNAUTHORIZED);
    let workers: i64 =
        sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE kind = 'ephemeral'")
            .fetch_one(&f.host.pool)
            .await
            .unwrap();
    assert_eq!(workers, 0);
}

async fn worker_row(f: &mut Fixture) -> (Option<Uuid>, Vec<String>) {
    let (_, forwarded) = f.requests.try_recv().unwrap();
    let token = forwarded["payload"]["cctui_machine_key"].as_str().unwrap();
    let hash = cctui_server_kernel::auth::sha256_hex(token);
    let issuer: Option<Uuid> =
        sqlx::query_scalar("SELECT issuer_key_id FROM auth_keys WHERE key_hash = $1")
            .bind(&hash)
            .fetch_one(&f.host.pool)
            .await
            .unwrap();
    let scopes: Vec<String> = sqlx::query_scalar(
        "SELECT a.scope FROM key_acls a JOIN auth_keys k ON k.id = a.key_id WHERE k.key_hash = $1",
    )
    .bind(&hash)
    .fetch_all(&f.host.pool)
    .await
    .unwrap();
    (issuer, scopes)
}

#[tokio::test]
async fn a_server_issued_worker_holds_nothing_its_acting_scopes_lack_and_binds_no_key() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    f.ctx.scopes = [Scope::Dispatch].into();
    let _ = execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({})))
        .await
        .unwrap();
    let (issuer, scopes) = worker_row(&mut f).await;
    assert_eq!(issuer, None, "a server-issued worker ends with its dispatcher, not a key");
    assert!(scopes.is_empty(), "the acting scopes never held read: {scopes:?}");
}

#[tokio::test]
async fn a_server_issued_run_without_dispatch_never_dispatches() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    f.ctx.scopes = [Scope::Read].into();
    let error = execute_dispatch(&f.host, &f.ctx, Credential::Server, Fixture::request(json!({})))
        .await
        .unwrap_err();
    assert_eq!(error.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_admins_unsafe_notify_url_is_refused_like_anyone_elses() {
    let Some(mut f) = Fixture::new(StatusCode::OK, json!({"handle":"job/review"})).await else {
        return;
    };
    f.ctx.scopes.insert(Scope::Admin);
    let mut request = Fixture::request(json!({}));
    request.notify_url = Some("https://10.0.0.1/hook".into());
    let error = execute_dispatch(&f.host, &f.ctx, Credential::Server, request).await.unwrap_err();
    assert_eq!(error.0, StatusCode::BAD_REQUEST);
    assert!(f.requests.try_recv().is_err(), "nothing was forwarded");
}

/// An admin reaches another user's dispatcher, so its callback must ask there
/// about a worker that never registered.
#[tokio::test]
async fn a_worker_lost_on_another_users_dispatcher_fires_the_admins_callback() {
    use cctui_proto::ws::{DispatcherFrameDown, DispatcherFrameUp};
    let Some(f) = Fixture::new(StatusCode::OK, json!({})).await else { return };
    let pool = &f.host.pool;
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind) \
         VALUES ($1, $2, 'theirs', 'kubernetes')",
    )
    .bind(id)
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO dispatch_handles (session_id, dispatcher_name, handle) \
         VALUES ('lost', 'theirs', 'jobs/lost')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO session_webhooks (session_id, user_id, notify_url, task_id) \
         VALUES ('lost', $1, 'https://hook.invalid/', 'T-7')",
    )
    .bind(f.ctx.user_id)
    .execute(pool)
    .await
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<DispatcherFrameDown>(8);
    f.host.bus.register_dispatcher(id, tx);
    let bus = f.host.bus.clone();
    let fake = tokio::spawn(async move {
        while let Some(DispatcherFrameDown::Status { request_id, handle }) = rx.recv().await {
            let reply = DispatcherFrameUp::StatusResult {
                request_id,
                handle,
                state: Some("failed".into()),
                error: Some("ImagePullBackOff".into()),
                worker_exit: None,
            };
            assert!(bus.resolve_dispatcher_reply(request_id, reply));
        }
    });
    cctui_server_dispatch::webhook::sweep(&f.host).await;
    fake.abort();
    let payload: Option<Value> =
        sqlx::query_scalar("SELECT payload FROM session_webhooks WHERE session_id = 'lost'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        payload,
        Some(json!({"task_id": "T-7", "status": "failed", "error": "ImagePullBackOff"}))
    );
}
