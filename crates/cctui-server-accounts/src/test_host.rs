use std::sync::Arc;

use dashmap::DashMap;
use sqlx::PgPool;
use uuid::Uuid;

use crate::account_resolve::AccountResolutionContext;
use crate::accounts::AccountsContext;
use crate::context::AccountsHost;
use crate::gateway::credentials::{Account, CredentialContext};
use crate::gateway::failover::FailoverContext;
use crate::gateway::limits::{LimitContext, OrphanSpamMap};
use crate::gateway::mint::MintContext;
use crate::gateway::proxy::{ProxyContext, ResponseTee, TraceSink};
use crate::gateway::ratelimit::RateWindow;
use crate::gateway::usage::{CachedUsage, UsageContext};
use crate::provider_status::ProviderStatusCache;
use crate::session_credentials::SessionCredentialContext;
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::test_support::TestHost;

pub const VAULT_KEY: [u8; 32] = [42; 32];

#[derive(Clone)]
pub struct Host(Arc<Inner>);

pub struct Inner {
    kernel: TestHost,
    locks: DashMap<Uuid, Arc<tokio::sync::Mutex<()>>>,
    reauth: DashMap<Uuid, ()>,
    usage: DashMap<Uuid, CachedUsage>,
    orphans: OrphanSpamMap,
    windows: Arc<DashMap<Uuid, RateWindow>>,
    status: ProviderStatusCache,
}

impl Host {
    pub fn new(pool: PgPool) -> Self {
        cctui_server_kernel::client::install_crypto_provider();
        let mut kernel = TestHost::new(pool);
        kernel.http_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("test http client");
        Self(Arc::new(Inner {
            kernel,
            locks: DashMap::new(),
            reauth: DashMap::new(),
            usage: DashMap::new(),
            orphans: DashMap::new(),
            windows: Arc::new(DashMap::new()),
            status: ProviderStatusCache::default(),
        }))
    }
}

impl KernelContext for Host {
    fn pool(&self) -> &PgPool {
        &self.0.kernel.pool
    }
    fn bus(&self) -> &cctui_server_kernel::bus::Bus {
        &self.0.kernel.bus
    }
    fn auth_config(&self) -> &cctui_server_kernel::auth::AuthConfig {
        &self.0.kernel.auth_config
    }
    fn config(&self) -> &cctui_server_kernel::config::Config {
        &self.0.kernel.config
    }
    fn http_client(&self) -> &reqwest::Client {
        &self.0.kernel.http_client
    }
    fn registry(&self) -> &cctui_server_kernel::registry::SharedRegistry {
        &self.0.kernel.registry
    }
    fn pending_commands(&self) -> &DashMap<Uuid, cctui_server_kernel::commands::PendingCommand> {
        &self.0.kernel.pending_commands
    }
    fn command_waiters(&self) -> &cctui_server_kernel::commands::CommandWaiters {
        &self.0.kernel.command_waiters
    }
    fn spawn_capabilities(&self) -> &DashMap<String, cctui_proto::api::SpawnCapability> {
        &self.0.kernel.spawn_capabilities
    }
    fn session_usd_budgets(&self) -> &DashMap<String, f64> {
        &self.0.kernel.session_usd_budgets
    }
}

impl CredentialContext for Host {
    fn pool(&self) -> &PgPool {
        &self.0.kernel.pool
    }
    fn http_client(&self) -> &reqwest::Client {
        &self.0.kernel.http_client
    }
    fn account_locks(&self) -> &DashMap<Uuid, Arc<tokio::sync::Mutex<()>>> {
        &self.0.locks
    }
    fn account_reauth(&self) -> &DashMap<Uuid, ()> {
        &self.0.reauth
    }
    fn vault_key(&self) -> Vec<u8> {
        VAULT_KEY.to_vec()
    }
}

impl UsageContext for Host {
    fn usage_cache(&self) -> &DashMap<Uuid, CachedUsage> {
        &self.0.usage
    }
    fn probe_client(&self) -> &reqwest::Client {
        &self.0.kernel.http_client
    }
    fn probe_url_permitted(&self, _: &str) -> Result<(), String> {
        Err("no probes".into())
    }
    async fn usage_updated(&self, _: Uuid, _: String, _: Option<&serde_json::Value>) {}
}

impl LimitContext for Host {
    fn limit_bus(&self) -> &cctui_server_kernel::bus::Bus {
        &self.0.kernel.bus
    }
    fn session_usd_budgets(&self) -> &DashMap<String, f64> {
        &self.0.kernel.session_usd_budgets
    }
    fn orphan_spam(&self) -> &OrphanSpamMap {
        &self.0.orphans
    }
}

impl AccountsContext for Host {}

impl AccountResolutionContext for Host {
    fn pool(&self) -> &PgPool {
        &self.0.kernel.pool
    }
    fn cached_needs_reauth(&self, id: Uuid) -> bool {
        self.0.reauth.contains_key(&id)
    }
    async fn usage_for_soft_limit(&self, _: Uuid) -> Option<serde_json::Value> {
        None
    }
}

impl MintContext for Host {
    fn pool(&self) -> &PgPool {
        &self.0.kernel.pool
    }
    fn vault_key(&self) -> Vec<u8> {
        VAULT_KEY.to_vec()
    }
    fn external_url(&self) -> &'static str {
        "https://cctui.example.invalid"
    }
    fn clear_orphan_fingerprint(&self, fp: &str) {
        self.0.orphans.remove(fp);
    }
}

impl FailoverContext for Host {
    fn provider_status(&self) -> &ProviderStatusCache {
        &self.0.status
    }
    async fn clear_failover_signals(&self, _: &str) {}
}

impl ProxyContext for Host {
    fn rate_windows(&self) -> &Arc<DashMap<Uuid, RateWindow>> {
        &self.0.windows
    }
    fn upstream_url_permitted(
        &self,
        _: &str,
    ) -> Result<(), cctui_server_kernel::outbound::OutboundUrlError> {
        Ok(())
    }
    fn upstream_client(&self) -> &reqwest::Client {
        &self.0.kernel.http_client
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
    fn voice_from_request(&self, _: String, _: &serde_json::Value) -> Option<Box<dyn ResponseTee>> {
        None
    }
    async fn deliver_usage_notice(&self, _: &Account, _: &str) {}
}

impl SessionCredentialContext for Host {
    fn token_pool(&self) -> &PgPool {
        &self.0.kernel.pool
    }
    fn spawn_capabilities(&self) -> &DashMap<String, cctui_proto::api::SpawnCapability> {
        &self.0.kernel.spawn_capabilities
    }
    fn session_budgets(&self) -> &DashMap<String, f64> {
        &self.0.kernel.session_usd_budgets
    }
    async fn after_execution_rebind(&self, _: &str, _: &str) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

impl AccountsHost for Host {
    fn passkeys(&self) -> Option<&crate::relying_party::Passkeys> {
        None
    }
}
