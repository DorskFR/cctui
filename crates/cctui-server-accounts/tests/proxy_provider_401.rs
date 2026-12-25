//! A provider 401 on an OAuth account is retried once with a refreshed token.
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use cctui_server_accounts::account_resolve::AccountResolutionContext;
use cctui_server_accounts::gateway::Family;
use cctui_server_accounts::gateway::credentials::{Account, CredentialContext, reload_account};
use cctui_server_accounts::gateway::failover::FailoverContext;
use cctui_server_accounts::gateway::limits::{LimitContext, OrphanSpamMap};
use cctui_server_accounts::gateway::mint::MintContext;
use cctui_server_accounts::gateway::proxy::{ProxyContext, ResponseTee, TraceSink, passthrough};
use cctui_server_accounts::gateway::usage::{CachedUsage, UsageContext, fetch_openai_usage};
use cctui_server_accounts::provider_status::ProviderStatusCache;
use cctui_server_kernel::bus::{Bus, NoopTransport};
use dashmap::DashMap;
use serde_json::Value;
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use uuid::Uuid;

const KEY: [u8; 32] = [42; 32];
const USAGE: &str = r#"{"rate_limit": {"primary_window": {"used_percent": 12.0},
    "secondary_window": {"used_percent": 34.0}}, "rate_limit_reset_credits": {"credits": []}}"#;
const BODY: &str = "{\"model\": \"gpt-fixture\",  \"input\": []}";

#[derive(Clone)]
struct Host(Arc<Resources>);
struct Resources {
    pool: PgPool,
    client: reqwest::Client,
    bus: Bus,
    locks: DashMap<Uuid, Arc<Mutex<()>>>,
    reauth: DashMap<Uuid, ()>,
    usage: DashMap<Uuid, CachedUsage>,
    budgets: DashMap<String, f64>,
    orphans: OrphanSpamMap,
    status: ProviderStatusCache,
    token_url: String,
    usage_url: String,
}
impl CredentialContext for Host {
    fn pool(&self) -> &PgPool {
        &self.0.pool
    }
    fn http_client(&self) -> &reqwest::Client {
        &self.0.client
    }
    fn account_locks(&self) -> &DashMap<Uuid, Arc<Mutex<()>>> {
        &self.0.locks
    }
    fn account_reauth(&self) -> &DashMap<Uuid, ()> {
        &self.0.reauth
    }
    fn vault_key(&self) -> Vec<u8> {
        KEY.to_vec()
    }
    fn openai_token_url(&self) -> String {
        self.0.token_url.clone()
    }
}
impl AccountResolutionContext for Host {
    fn pool(&self) -> &PgPool {
        &self.0.pool
    }
    fn cached_needs_reauth(&self, id: Uuid) -> bool {
        self.0.reauth.contains_key(&id)
    }
    async fn usage_for_soft_limit(&self, _: Uuid) -> Option<Value> {
        None
    }
}
impl MintContext for Host {
    fn pool(&self) -> &PgPool {
        &self.0.pool
    }
    fn vault_key(&self) -> Vec<u8> {
        KEY.to_vec()
    }
    fn external_url(&self) -> &'static str {
        "https://automation.example.invalid"
    }
    fn clear_orphan_fingerprint(&self, fp: &str) {
        self.0.orphans.remove(fp);
    }
}
impl UsageContext for Host {
    fn usage_cache(&self) -> &DashMap<Uuid, CachedUsage> {
        &self.0.usage
    }
    fn probe_client(&self) -> &reqwest::Client {
        &self.0.client
    }
    fn probe_url_permitted(&self, _: &str) -> Result<(), String> {
        Err("no probes".into())
    }
    fn openai_usage_url(&self) -> String {
        self.0.usage_url.clone()
    }
    async fn usage_updated(&self, _: Uuid, _: String, _: Option<&Value>) {}
}
impl LimitContext for Host {
    fn limit_bus(&self) -> &Bus {
        &self.0.bus
    }
    fn session_usd_budgets(&self) -> &DashMap<String, f64> {
        &self.0.budgets
    }
    fn orphan_spam(&self) -> &OrphanSpamMap {
        &self.0.orphans
    }
}
impl FailoverContext for Host {
    fn provider_status(&self) -> &ProviderStatusCache {
        &self.0.status
    }
    async fn clear_failover_signals(&self, _: &str) {}
}
impl ProxyContext for Host {
    fn upstream_url_permitted(
        &self,
        _: &str,
    ) -> Result<(), cctui_server_kernel::outbound::OutboundUrlError> {
        Ok(())
    }
    fn upstream_client(&self) -> &reqwest::Client {
        &self.0.client
    }
    fn trace_sink(&self) -> Option<Arc<dyn TraceSink>> {
        None
    }
    fn any_voice_watch(&self) -> bool {
        false
    }
    fn watched_session(&self, _: Option<String>) -> Option<String> {
        None
    }
    fn voice_from_request(&self, _: String, _: &Value) -> Option<Box<dyn ResponseTee>> {
        None
    }
    async fn deliver_usage_notice(&self, _: &Account, _: &str) {}
}

/// An OAuth `openai` account whose stored access token the provider refuses.
struct Fixture {
    host: Host,
    provider: Uuid,
    token: String,
    upstream_calls: Arc<AtomicUsize>,
    refreshes: Arc<AtomicUsize>,
    received: tokio::sync::mpsc::UnboundedReceiver<(String, Bytes)>,
    servers: Vec<tokio::task::JoinHandle<()>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}

async fn serve(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (url, tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }))
}

impl Fixture {
    // Keep the schema and both fake servers together.
    #[allow(clippy::too_many_lines)]
    async fn new(provider_accepts_fresh: bool) -> Option<Self> {
        let url = ["DATABASE_URL", "TEST_DATABASE_URL"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .find(|v| !v.trim().is_empty());
        let Some(url) = url else {
            assert!(std::env::var_os("CI").is_none(), "provider 401 contract requires a database");
            eprintln!("skipping provider 401 contract: no database");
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
        for ddl in [
            "CREATE TEMP TABLE users (LIKE public.users INCLUDING ALL)",
            "CREATE TEMP TABLE machines (LIKE public.machines INCLUDING ALL)",
            "CREATE TEMP TABLE machine_launches (LIKE public.machine_launches INCLUDING ALL)",
            "CREATE TEMP TABLE accounts (LIKE public.accounts INCLUDING ALL)",
            "CREATE TEMP TABLE account_providers (LIKE public.account_providers INCLUDING ALL)",
            "CREATE TEMP TABLE session_tokens (LIKE public.session_tokens INCLUDING ALL)",
            "CREATE TEMP TABLE sessions (LIKE public.sessions INCLUDING ALL)",
            "CREATE TEMP TABLE resource_shares (LIKE public.resource_shares INCLUDING ALL)",
            "CREATE TEMP TABLE account_tool_policies (LIKE public.account_tool_policies INCLUDING ALL)",
            "CREATE TEMP TABLE gateway_blocks (LIKE public.gateway_blocks INCLUDING ALL)",
            "CREATE TEMP TABLE events (LIKE public.events INCLUDING ALL)",
            "CREATE TEMP TABLE session_token_usage (LIKE public.session_token_usage INCLUDING ALL)",
            "CREATE TEMP TABLE gateway_rate_budget (LIKE public.gateway_rate_budget INCLUDING ALL)",
        ] {
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }

        let upstream_calls = Arc::new(AtomicUsize::new(0));
        let accepts_fresh = Arc::new(AtomicBool::new(provider_accepts_fresh));
        let (tx, received) = tokio::sync::mpsc::unbounded_channel();
        let upstream_app = axum::Router::new().fallback(axum::routing::any({
            let calls = upstream_calls.clone();
            move |method: Method, headers: HeaderMap, body: Bytes| {
                calls.fetch_add(1, Ordering::SeqCst);
                let bearer = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let ok = bearer == "Bearer fresh-access" && accepts_fresh.load(Ordering::SeqCst);
                tx.send((bearer, body)).unwrap();
                async move {
                    if ok && method == Method::GET {
                        (StatusCode::OK, USAGE)
                    } else if ok {
                        (StatusCode::OK, "{\"output\": []}")
                    } else {
                        (StatusCode::UNAUTHORIZED, "{\"error\": \"token revoked\"}")
                    }
                }
            }
        }));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let token_app = axum::Router::new().route(
            "/token",
            axum::routing::post({
                let refreshes = refreshes.clone();
                move |axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| {
                    assert_eq!(form.get("refresh_token").map(String::as_str), Some("old-refresh"));
                    refreshes.fetch_add(1, Ordering::SeqCst);
                    async {
                        axum::Json(serde_json::json!({
                            "access_token": "fresh-access",
                            "refresh_token": "rotated-refresh",
                            "expires_in": 3600,
                        }))
                    }
                }
            }),
        );
        let (upstream, upstream_server) = serve(upstream_app).await;
        let (token_base, token_server) = serve(token_app).await;
        cctui_server_kernel::client::install_crypto_provider();
        let client =
            reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
        let host = Host(Arc::new(Resources {
            pool,
            client,
            bus: Bus::new(Box::new(NoopTransport)),
            locks: DashMap::new(),
            reauth: DashMap::new(),
            usage: DashMap::new(),
            budgets: DashMap::new(),
            orphans: DashMap::new(),
            status: ProviderStatusCache::default(),
            token_url: format!("{token_base}/token"),
            usage_url: format!("{upstream}/usage"),
        }));
        let (provider, account, uid) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let db = &host.0.pool;
        sqlx::query("INSERT INTO users (id,name,key_hash) VALUES ($1,'automation',$2)")
            .bind(uid)
            .bind(uid.to_string())
            .execute(db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO accounts (id,user_id,name) VALUES ($1,$2,'automation')")
            .bind(account)
            .bind(uid)
            .execute(db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO account_providers (id,user_id,account_id,provider,auth_scheme, \
                 encrypted_access_token,encrypted_refresh_token,expires_at,base_url) \
             VALUES ($1,$2,$3,'openai','oauth',$4,$5,now() + interval '1 hour',$6)",
        )
        .bind(provider)
        .bind(uid)
        .bind(account)
        .bind(cctui_crypto::encrypt("revoked-access", &KEY))
        .bind(cctui_crypto::encrypt("old-refresh", &KEY))
        .bind(upstream)
        .execute(db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO sessions (id,machine_id,user_id,working_dir,status) VALUES ('run','fixture',$1,'/work','active')")
            .bind(uid).execute(db).await.unwrap();
        let token = format!("cctui_s_{}", Uuid::new_v4());
        sqlx::query("INSERT INTO session_tokens (token_hash,session_id,account_id,user_id) VALUES ($1,'run',$2,$3)")
            .bind(cctui_server_kernel::auth::sha256_hex(&token)).bind(provider).bind(uid).execute(db).await.unwrap();
        Some(Self {
            host,
            provider,
            token,
            upstream_calls,
            refreshes,
            received,
            servers: vec![upstream_server, token_server],
        })
    }

    async fn respond(&self) -> Response {
        let request = Request::builder()
            .method("POST")
            .uri("/gateway/openai/responses")
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", "application/json")
            .body(Body::from(BODY))
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(8),
            passthrough(
                self.host.clone(),
                request,
                Family::Openai,
                "/gateway/openai",
                "https://unused.invalid",
            ),
        )
        .await
        .expect("bounded proxy")
        .unwrap_or_else(|status| Response::builder().status(status).body(Body::empty()).unwrap())
    }
}

#[tokio::test]
async fn a_provider_401_refreshes_once_and_replays_the_request() {
    let Some(mut f) = Fixture::new(true).await else { return };
    let reply = f.respond().await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(axum::body::to_bytes(reply.into_body(), 4096).await.unwrap(), "{\"output\": []}");
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1, "one forced refresh");
    assert_eq!(f.upstream_calls.load(Ordering::SeqCst), 2, "the refused request and its replay");
    let (first_bearer, first_body) = f.received.recv().await.unwrap();
    let (replay_bearer, replay_body) = f.received.recv().await.unwrap();
    assert_eq!(first_bearer, "Bearer revoked-access");
    assert_eq!(replay_bearer, "Bearer fresh-access");
    assert_eq!(first_body, BODY);
    assert_eq!(replay_body, BODY, "the replay carries the client's bytes");
    assert!(!f.host.0.reauth.contains_key(&f.provider), "a recovered account is not flagged");
}

#[tokio::test]
async fn a_second_provider_401_after_the_refresh_flags_the_account() {
    let Some(f) = Fixture::new(false).await else { return };
    let reply = f.respond().await;
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(reply.headers()["x-cctui-auth-stage"], "provider-oauth");
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(f.upstream_calls.load(Ordering::SeqCst), 2);
    assert!(f.host.0.reauth.contains_key(&f.provider), "the account needs a new login");

    let reply = f.respond().await;
    assert_eq!(reply.headers()["x-cctui-auth-stage"], "provider-oauth");
    assert_eq!(
        f.refreshes.load(Ordering::SeqCst),
        1,
        "a refused fresh token is not refreshed again"
    );
    assert_eq!(f.upstream_calls.load(Ordering::SeqCst), 3, "nor replayed");
}

#[tokio::test]
async fn a_used_up_child_budget_is_refused_as_its_own() {
    let Some(f) = Fixture::new(true).await else { return };
    f.host.0.budgets.insert("run".into(), 2.0);
    sqlx::query("UPDATE account_providers SET models = $2 WHERE id = $1")
        .bind(f.provider)
        .bind(serde_json::json!([{ "model": "gpt-fixture", "price_input_per_mtok": 1.0 }]))
        .execute(&f.host.0.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_token_usage (session_id,message_id,input_tokens,model) \
         VALUES ('run','spent',3000000,'gpt-fixture')",
    )
    .execute(&f.host.0.pool)
    .await
    .unwrap();
    let reply = f.respond().await;
    assert_eq!(reply.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("budget this session was started with"), "{text}");
}

#[tokio::test]
async fn an_account_flagged_without_a_refresh_still_recovers() {
    let Some(f) = Fixture::new(true).await else { return };
    f.host.0.reauth.insert(f.provider, ());
    let reply = f.respond().await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
    assert!(!f.host.0.reauth.contains_key(&f.provider), "the flag goes with the recovery");
}

#[tokio::test]
async fn a_usage_read_refreshes_a_revoked_token_instead_of_flagging() {
    let Some(f) = Fixture::new(true).await else { return };
    let acct = reload_account(&f.host, f.provider).await.unwrap();
    let usage = fetch_openai_usage(&f.host, &acct, "chatgpt-acct").await.unwrap();
    assert_eq!(usage["five_hour"]["utilization"], 12.0);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(f.upstream_calls.load(Ordering::SeqCst), 2, "the refused read and its replay");
    assert!(!f.host.0.reauth.contains_key(&f.provider));
}

#[tokio::test]
async fn a_usage_read_refused_after_the_refresh_flags_once() {
    let Some(f) = Fixture::new(false).await else { return };
    for calls in [2, 3] {
        let acct = reload_account(&f.host, f.provider).await.unwrap();
        assert_eq!(
            fetch_openai_usage(&f.host, &acct, "chatgpt-acct").await,
            Err(StatusCode::UNAUTHORIZED)
        );
        assert!(f.host.0.reauth.contains_key(&f.provider));
        assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(f.upstream_calls.load(Ordering::SeqCst), calls);
    }
}
