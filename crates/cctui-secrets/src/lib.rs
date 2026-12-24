//! Pluggable secret resolution. Every secret is named by an explicit
//! [`SecretRef`] — engines (env / file / Vault / AWS SM / Kubernetes secrets),
//! never a site-specific taxonomy. Invariants the types cannot express:
//! secrets stay in memory only (TTL cache, never persisted), `Credential`
//! redacts `Debug` so values never reach logs, and an engine failure is
//! `SecretError::Backend` — distinct from `NotFound` — so callers fail closed
//! instead of using a blank secret. A fetch past TTL re-reads the engine, so
//! store-side rotation lands within one TTL; if that re-read hits a backend
//! failure the last good value stays in use, while `NotFound` drops it.
//!
//! Config values go through [`SecretValue`]: a value starting with one of
//! [`SCHEMES`] is a ref, anything else is a literal, and a `literal:` prefix
//! forces the rest to be taken verbatim. Values resolved at startup that must
//! follow a rotation live in a [`SecretRegistry`].
//!
//! The `aws-sm` engine is a cargo feature; a ref to it fails as `Backend` when
//! it is not compiled in. The HTTP engines expect the process to have installed
//! a rustls `CryptoProvider`.

#[cfg(feature = "aws-sm")]
mod aws;
mod bao;
mod k8s;
mod reload;
#[cfg(all(any(test, feature = "test-support"), feature = "aws-sm"))]
pub mod testing;

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

#[cfg(feature = "aws-sm")]
pub use aws::AwsSecretsManager;
pub use bao::VaultClient;
pub use k8s::K8sClient;
pub use reload::{
    ReloadReport, Secret, SecretRegistry, Sighup, TTL_ENV, TTL_ENV_PREFIX, TtlLookup,
};

/// Prefixes that make a config value a [`SecretRef`].
pub const SCHEMES: [&str; 6] = ["env:", "file:", "vault:", "bao:", "aws-sm:", "k8s:"];

/// Escape for a literal config value that would otherwise parse as a ref.
pub const LITERAL_PREFIX: &str = "literal:";

/// A secret value. `Debug` is redacted; use [`Credential::expose`] at the
/// point of use only.
#[derive(Clone)]
pub struct Credential {
    value: String,
}

impl Credential {
    #[must_use]
    pub const fn new(value: String) -> Self {
        Self { value }
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential(<redacted>)")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The referenced secret does not exist. The caller may treat the service
    /// as credential-less.
    #[error("secret not found: {what}")]
    NotFound { what: String },
    /// The engine failed. The caller must fail closed — never use a blank
    /// secret.
    #[error("secret backend failure: {0}")]
    Backend(anyhow::Error),
}

/// Marks a [`SecretError::Backend`] a retry may clear.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Transient(String);

impl SecretError {
    pub(crate) fn not_found(r: &SecretRef) -> Self {
        Self::NotFound { what: r.to_string() }
    }

    /// A backend failure a retry may clear: no answer, a 5xx or a 429.
    pub fn transient(msg: impl Into<String>) -> Self {
        Self::Backend(anyhow::Error::new(Transient(msg.into())))
    }

    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Backend(e) if e.is::<Transient>())
    }

    pub(crate) fn unanswered(context: &str, e: &reqwest::Error) -> Self {
        let msg = format!("{context}: {e}");
        if e.is_builder() { Self::Backend(anyhow::anyhow!(msg)) } else { Self::transient(msg) }
    }

    pub(crate) fn http_status(context: &str, status: reqwest::StatusCode) -> Self {
        let msg = format!("{context}: HTTP {status}");
        if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            Self::transient(msg)
        } else {
            Self::Backend(anyhow::anyhow!(msg))
        }
    }
}

/// An explicit, engine-qualified secret address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretRef {
    /// `env:VAR` — the process's own environment.
    Env { var: String },
    /// `file:<path>` — a file's contents, one trailing newline stripped.
    File { path: String },
    /// `vault:<mount>/data/<path>#<field>` — Vault/OpenBao KV v2, the same
    /// shape the bank-vaults webhook uses.
    Vault { mount: String, path: String, field: String },
    /// `aws-sm:<name>` or `aws-sm:<name>#<json-field>` — AWS Secrets Manager.
    AwsSm { name: String, field: Option<String> },
    /// `k8s:[<namespace>/]<secret>#<key>` — a Kubernetes Secret read via the
    /// pod's own `ServiceAccount`.
    K8s { namespace: Option<String>, name: String, key: String },
}

impl SecretRef {
    /// Parses the canonical string form (see variant docs).
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let s = s.trim();
        if let Some(var) = s.strip_prefix("env:") {
            anyhow::ensure!(!var.is_empty(), "empty env ref");
            return Ok(Self::Env { var: var.to_owned() });
        }
        if let Some(path) = s.strip_prefix("file:") {
            anyhow::ensure!(!path.is_empty(), "empty file ref");
            return Ok(Self::File { path: path.to_owned() });
        }
        // `bao:` aliases `vault:` for refs carried in POD ENV VALUES: the
        // bank-vaults webhook mutates any env value with a literal `vault:`
        // prefix, which would hijack the ref before it is ever read.
        if let Some(rest) = s.strip_prefix("vault:").or_else(|| s.strip_prefix("bao:")) {
            let (path_part, field) = rest
                .split_once('#')
                .ok_or_else(|| anyhow::anyhow!("vault ref {s:?} needs #<field>"))?;
            let (mount, path) = path_part
                .split_once("/data/")
                .ok_or_else(|| anyhow::anyhow!("vault ref {s:?} must be <mount>/data/<path>"))?;
            anyhow::ensure!(
                !mount.is_empty() && !path.is_empty() && !field.is_empty(),
                "vault ref {s:?} has an empty mount/path/field"
            );
            return Ok(Self::Vault {
                mount: mount.trim_matches('/').to_owned(),
                path: path.trim_matches('/').to_owned(),
                field: field.to_owned(),
            });
        }
        if let Some(rest) = s.strip_prefix("aws-sm:") {
            let (name, field) =
                rest.split_once('#').map_or((rest, None), |(n, f)| (n, Some(f.to_owned())));
            anyhow::ensure!(!name.is_empty(), "empty aws-sm ref");
            anyhow::ensure!(field.as_deref() != Some(""), "aws-sm ref {s:?} has an empty field");
            return Ok(Self::AwsSm { name: name.to_owned(), field });
        }
        if let Some(rest) = s.strip_prefix("k8s:") {
            let (left, key) = rest
                .split_once('#')
                .ok_or_else(|| anyhow::anyhow!("k8s ref {s:?} needs #<key>"))?;
            let (namespace, name) =
                left.rsplit_once('/').map_or((None, left), |(ns, n)| (Some(ns.to_owned()), n));
            anyhow::ensure!(
                !name.is_empty() && !key.is_empty() && namespace.as_deref() != Some(""),
                "k8s ref {s:?} has an empty secret/key/namespace"
            );
            return Ok(Self::K8s { namespace, name: name.to_owned(), key: key.to_owned() });
        }
        anyhow::bail!(
            "unknown secret ref scheme in {s:?} (expected env:/file:/vault:/bao:/aws-sm:/k8s:)"
        )
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env { var } => write!(f, "env:{var}"),
            Self::File { path } => write!(f, "file:{path}"),
            Self::Vault { mount, path, field } => write!(f, "vault:{mount}/data/{path}#{field}"),
            Self::AwsSm { name, field: None } => write!(f, "aws-sm:{name}"),
            Self::AwsSm { name, field: Some(field) } => write!(f, "aws-sm:{name}#{field}"),
            Self::K8s { namespace: None, name, key } => write!(f, "k8s:{name}#{key}"),
            Self::K8s { namespace: Some(ns), name, key } => write!(f, "k8s:{ns}/{name}#{key}"),
        }
    }
}

/// A config value: either used as written, or a ref to resolve.
#[derive(Debug, PartialEq, Eq)]
pub enum SecretValue<'a> {
    Literal(&'a str),
    Ref(SecretRef),
}

impl<'a> SecretValue<'a> {
    /// Only the exact [`SCHEMES`] make a ref, so `postgres://u:p@h/db` or a
    /// token containing `:` stay literals. A malformed ref is an error, not a
    /// silent literal.
    pub fn parse(raw: &'a str) -> anyhow::Result<Self> {
        if let Some(literal) = raw.strip_prefix(LITERAL_PREFIX) {
            return Ok(Self::Literal(literal));
        }
        let head = raw.trim_start();
        if SCHEMES.iter().any(|scheme| head.starts_with(scheme)) {
            return SecretRef::parse(raw).map(Self::Ref);
        }
        Ok(Self::Literal(raw))
    }
}

/// Resolves a [`SecretRef`] to a [`Credential`]. Object-safe so the TTL cache
/// and tests can wrap/mock it.
#[async_trait::async_trait]
pub trait RefResolver: Send + Sync {
    async fn resolve(&self, r: &SecretRef) -> Result<Credential, SecretError>;
}

/// TTL-cached front for a [`RefResolver`], keyed by the ref's canonical string.
/// In-memory only.
pub struct SecretSource {
    resolver: Box<dyn RefResolver>,
    ttl: Duration,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

struct CacheEntry {
    fetched_at: Instant,
    reference: SecretRef,
    credential: Credential,
}

impl SecretSource {
    #[must_use]
    pub fn new(resolver: Box<dyn RefResolver>, ttl: Duration) -> Self {
        Self { resolver, ttl, cache: Mutex::new(HashMap::new()) }
    }

    pub async fn fetch(&self, r: &SecretRef) -> Result<Credential, SecretError> {
        let key = r.to_string();
        let mut cache = self.cache.lock().await;
        if let Some(entry) = cache.get(&key)
            && entry.fetched_at.elapsed() < self.ttl
        {
            return Ok(entry.credential.clone());
        }
        let result = self.resolver.resolve(r).await;
        let out = settle(&mut cache, key, r, result);
        drop(cache);
        out
    }

    /// Re-resolves every cached ref now, as a TTL expiry would.
    pub async fn refresh_all(&self) -> ReloadReport {
        let mut cache = self.cache.lock().await;
        let refs: Vec<(String, SecretRef)> =
            cache.iter().map(|(k, e)| (k.clone(), e.reference.clone())).collect();
        let mut report = ReloadReport::default();
        for (key, r) in refs {
            let before = cache.get(&key).map(|e| e.credential.value.clone());
            let result = self.resolver.resolve(&r).await;
            let resolved = result.is_ok();
            match settle(&mut cache, key, &r, result) {
                Ok(c) if resolved && before.as_deref() != Some(c.expose()) => report.changed += 1,
                Ok(_) if resolved => report.unchanged += 1,
                _ => report.failed += 1,
            }
        }
        drop(cache);
        report
    }

    /// Runs [`Self::refresh_all`] on every SIGHUP until the runtime stops.
    pub fn spawn_sighup_refresh(self: &std::sync::Arc<Self>) -> tokio::task::JoinHandle<()> {
        let source = std::sync::Arc::clone(self);
        let mut hup = Sighup::new();
        tokio::spawn(async move {
            loop {
                hup.recv().await;
                let report = source.refresh_all().await;
                tracing::info!(?report, "SIGHUP: cached secrets refreshed");
            }
        })
    }
}

/// Applies one engine answer to the cache. A backend failure keeps serving the
/// previous value (retried after another TTL); `NotFound` drops it.
fn settle(
    cache: &mut HashMap<String, CacheEntry>,
    key: String,
    r: &SecretRef,
    result: Result<Credential, SecretError>,
) -> Result<Credential, SecretError> {
    match result {
        Ok(credential) => {
            cache.insert(
                key,
                CacheEntry {
                    fetched_at: Instant::now(),
                    reference: r.clone(),
                    credential: credential.clone(),
                },
            );
            Ok(credential)
        }
        Err(SecretError::Backend(e)) => match cache.get_mut(&key) {
            Some(entry) => {
                tracing::warn!(
                    reference = %r,
                    "secret refresh failed, keeping the previous value: {e:#}"
                );
                entry.fetched_at = Instant::now();
                Ok(entry.credential.clone())
            }
            None => Err(SecretError::Backend(e)),
        },
        Err(e) => {
            if cache.remove(&key).is_some() {
                tracing::warn!(reference = %r, "cached secret dropped: {e}");
            }
            Err(e)
        }
    }
}

pub type EnvLookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// All engines behind one resolver.
///
/// A ref names its engine, so one process serves `env:` and `vault:` refs side
/// by side. An engine that is not configured fails its refs as `Backend`.
pub struct Engines {
    env_lookup: EnvLookup,
    vault: Option<VaultClient>,
    #[cfg(feature = "aws-sm")]
    aws: tokio::sync::OnceCell<AwsSecretsManager>,
    k8s: Option<K8sClient>,
}

impl fmt::Debug for Engines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("Engines");
        d.field("vault", &self.vault.is_some());
        d.field("k8s", &self.k8s.is_some());
        d.finish_non_exhaustive()
    }
}

impl Default for Engines {
    fn default() -> Self {
        Self::new()
    }
}

impl Engines {
    /// `env:` and `file:` only; add the others with the `with_*` builders.
    #[must_use]
    pub fn new() -> Self {
        Self {
            env_lookup: Box::new(|name| std::env::var(name).ok()),
            vault: None,
            #[cfg(feature = "aws-sm")]
            aws: tokio::sync::OnceCell::new(),
            k8s: None,
        }
    }

    /// The engine set for a process resolving its own config: the `vault:`
    /// engine from `CCTUI_SECRETS_VAULT_ADDR` + `CCTUI_SECRETS_VAULT_ROLE`
    /// (+ optional `CCTUI_SECRETS_VAULT_TOKEN_PATH`), the `k8s:` engine when
    /// in-cluster, `aws-sm:` from the ambient AWS credentials.
    pub fn from_env() -> anyhow::Result<Self> {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let vault = match (get("CCTUI_SECRETS_VAULT_ADDR"), get("CCTUI_SECRETS_VAULT_ROLE")) {
            (Some(addr), Some(role)) => {
                let token_path = get("CCTUI_SECRETS_VAULT_TOKEN_PATH")
                    .map_or_else(|| bao::DEFAULT_TOKEN_PATH.into(), Into::into);
                Some(VaultClient::new(addr, role, token_path)?)
            }
            (Some(_), None) => {
                anyhow::bail!("CCTUI_SECRETS_VAULT_ROLE is required with CCTUI_SECRETS_VAULT_ADDR")
            }
            (None, _) => None,
        };
        Ok(Self::new().with_vault(vault).with_k8s(K8sClient::in_cluster().ok()))
    }

    #[must_use]
    pub fn with_env_lookup(mut self, lookup: EnvLookup) -> Self {
        self.env_lookup = lookup;
        self
    }

    #[must_use]
    pub fn with_vault(mut self, vault: Option<VaultClient>) -> Self {
        self.vault = vault;
        self
    }

    #[must_use]
    pub fn with_k8s(mut self, k8s: Option<K8sClient>) -> Self {
        self.k8s = k8s;
        self
    }

    /// Pins the Secrets Manager client instead of building it from the
    /// process environment on first use.
    #[cfg(feature = "aws-sm")]
    #[must_use]
    pub fn with_aws(mut self, sm: AwsSecretsManager) -> Self {
        self.aws = tokio::sync::OnceCell::new_with(Some(sm));
        self
    }

    async fn resolve_vault(
        &self,
        r: &SecretRef,
        mount: &str,
        path: &str,
        field: &str,
    ) -> Result<Credential, SecretError> {
        let Some(vault) = &self.vault else {
            return Err(SecretError::Backend(anyhow::anyhow!(
                "vault engine not configured (need a vault address and role) for {r}"
            )));
        };
        vault.read_kv2(r, mount, path, field).await
    }

    #[cfg_attr(not(feature = "aws-sm"), allow(clippy::unused_async))]
    async fn resolve_aws(
        &self,
        r: &SecretRef,
        name: &str,
        field: Option<&str>,
    ) -> Result<Credential, SecretError> {
        #[cfg(feature = "aws-sm")]
        {
            let sm = self
                .aws
                .get_or_try_init(|| async { AwsSecretsManager::from_process_env() })
                .await
                .map_err(|e| {
                    SecretError::Backend(anyhow::anyhow!("aws-sm engine for {r}: {e:#}"))
                })?;
            sm.get(r, name, field).await
        }
        #[cfg(not(feature = "aws-sm"))]
        {
            let _ = (name, field);
            Err(SecretError::Backend(anyhow::anyhow!(
                "{r}: engine not compiled in (cctui-secrets feature `aws-sm`)"
            )))
        }
    }

    async fn resolve_k8s(
        &self,
        r: &SecretRef,
        namespace: Option<&str>,
        name: &str,
        key: &str,
    ) -> Result<Credential, SecretError> {
        let Some(k8s) = &self.k8s else {
            return Err(SecretError::Backend(anyhow::anyhow!(
                "kubernetes engine not available (not in-cluster?) for {r}"
            )));
        };
        k8s.read(r, namespace, name, key).await
    }
}

async fn read_file(r: &SecretRef, path: &str) -> Result<Credential, SecretError> {
    match tokio::fs::read_to_string(path).await {
        Ok(raw) => {
            let value =
                raw.strip_suffix('\n').map_or(raw.as_str(), |v| v.strip_suffix('\r').unwrap_or(v));
            if value.is_empty() {
                Err(SecretError::not_found(r))
            } else {
                Ok(Credential::new(value.to_owned()))
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(SecretError::not_found(r)),
        Err(e) => Err(SecretError::Backend(anyhow::anyhow!("reading {r}: {e}"))),
    }
}

#[async_trait::async_trait]
impl RefResolver for Engines {
    async fn resolve(&self, r: &SecretRef) -> Result<Credential, SecretError> {
        match r {
            SecretRef::Env { var } => match (self.env_lookup)(var) {
                Some(value) if !value.is_empty() => Ok(Credential::new(value)),
                _ => Err(SecretError::not_found(r)),
            },
            SecretRef::File { path } => read_file(r, path).await,
            SecretRef::Vault { mount, path, field } => {
                self.resolve_vault(r, mount, path, field).await
            }
            SecretRef::AwsSm { name, field } => self.resolve_aws(r, name, field.as_deref()).await,
            SecretRef::K8s { namespace, name, key } => {
                self.resolve_k8s(r, namespace.as_deref(), name, key).await
            }
        }
    }
}

/// Resolves one config value against `resolver`: literals pass through, refs
/// are fetched. Errors name the ref, never the value.
pub async fn resolve_value(resolver: &dyn RefResolver, raw: &str) -> anyhow::Result<String> {
    match SecretValue::parse(raw)? {
        SecretValue::Literal(value) => Ok(value.to_owned()),
        SecretValue::Ref(r) => resolve_ref(resolver, &r).await,
    }
}

async fn resolve_ref(resolver: &dyn RefResolver, r: &SecretRef) -> anyhow::Result<String> {
    resolver.resolve(r).await.map(|c| c.value).map_err(|e| anyhow::anyhow!("secret ref {r}: {e}"))
}

/// One config value for sync callers; safe inside or outside a tokio runtime.
/// The engines are built only when a ref needs them.
pub fn resolve_blocking(raw: &str) -> anyhow::Result<String> {
    match SecretValue::parse(raw)? {
        SecretValue::Literal(value) => Ok(value.to_owned()),
        SecretValue::Ref(r) => {
            block_on(async { resolve_ref(&engines_for(&r, Engines::from_env)?, &r).await })
        }
    }
}

/// `env:` and `file:` need no configured engine, so a half-configured vault
/// cannot fail them.
fn engines_for(
    r: &SecretRef,
    configured: impl FnOnce() -> anyhow::Result<Engines>,
) -> anyhow::Result<Engines> {
    match r {
        SecretRef::Env { .. } | SecretRef::File { .. } => Ok(Engines::new()),
        _ => configured(),
    }
}

/// Runs `fut` on a private current-thread runtime in a scoped thread, so it
/// never nests inside the caller's runtime.
fn block_on<T: Send>(fut: impl Future<Output = anyhow::Result<T>> + Send) -> anyhow::Result<T> {
    std::thread::scope(|s| {
        s.spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(fut)
        })
        .join()
    })
    .map_err(|_| anyhow::anyhow!("secret resolver thread panicked"))?
}

#[cfg(test)]
mod tests;
