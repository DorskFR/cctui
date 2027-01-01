//! TLS-terminating credential injection (phantom-token pattern).
//!
//! For hosts on the injection allow-list the proxy terminates TLS with a leaf
//! signed by the per-pod CA, strips the agent's credential, substitutes the real
//! one looked up by the rule's [`SecretRef`] via [`SecretSource`], and forwards
//! over verified TLS. Other hosts stay on the passthrough splice in
//! `transparent.rs`.
//!
//! A lookup miss or backend error forwards the ORIGINAL request head unchanged,
//! never a blank secret. Cert-pinning services must never be listed here.

#![allow(clippy::large_futures)]

mod default_branch;

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use cctui_aws::sigv4;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::crypto::aws_lc_rs::sign::any_supported_type;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::aws_creds::{AmbientAws, AwsCredentials};
use crate::gate::{self, GatePolicy, Review};
use crate::ghapp::GhAppMinter;
use crate::secrets::{Credential, SecretError, SecretRef, SecretSource, render_identity};

/// How to shape the injected credential for a given host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthShape {
    /// `Authorization: Bearer <cred>` — GitHub API, npm registry, Sentry,
    /// `YouTrack`, Figma, most REST APIs. npm's on-disk `_authToken` is sent as a
    /// bearer header, so this covers it too.
    Bearer,
    /// `Authorization: Basic base64(<username>:<cred>)` — git-over-HTTPS. GitHub
    /// accepts any username with a token as the password; the convention is
    /// `x-access-token`.
    Basic { username: String },
    /// `Authorization: Bearer <cred>` plus a `<cookie_name>=<value>` cookie from
    /// the rule's companion `cookie_secret` — e.g. Slack's browser (`xoxc`)
    /// session tokens need their `d` cookie.
    BearerCookie { cookie_name: String },
    /// AWS `SigV4` request signing — Secrets Manager and other AWS APIs. The
    /// rule's `secret` is the secret access key and `key_id_secret` the access
    /// key id; with neither, the sidecar's ambient AWS credentials sign. The
    /// signature covers the body's SHA-256, so these requests are buffered
    /// (bounded) instead of streamed.
    SigV4 { region: String, service: String },
    /// Named non-`Authorization` headers, one secret each (Datadog's
    /// `DD-API-KEY` + `DD-APPLICATION-KEY`). Every ref must resolve or none is injected.
    Headers { headers: Vec<(String, SecretRef)> },
}

/// One allow-listed host and how to inject its credential. The secret is an
/// explicit engine-qualified [`SecretRef`] — the proxy carries no service
/// taxonomy of its own.
#[derive(Debug, Clone)]
pub struct InjectionRule {
    pub host: String,
    /// `None` matches every path; the longest matching prefix wins per request.
    pub path_prefix: Option<String>,
    /// Label for logs and provider matching (the GitHub-App minter), not a
    /// lookup key.
    pub service: String,
    pub shape: AuthShape,
    /// `None` only for a `SigV4` rule signing with ambient credentials.
    pub secret: Option<SecretRef>,
    /// Companion cookie value; required by [`AuthShape::BearerCookie`].
    pub cookie_secret: Option<SecretRef>,
    /// Companion access key id of a static-key [`AuthShape::SigV4`] rule.
    pub key_id_secret: Option<SecretRef>,
}

impl InjectionRule {
    const fn signs_with_ambient_aws(&self) -> bool {
        matches!(self.shape, AuthShape::SigV4 { .. })
            && self.key_id_secret.is_none()
            && self.secret.is_none()
    }
}

/// One entry of the JSON inject config: which host, what auth shape, and the
/// explicit secret ref(s) to inject. `${IDENTITY}`/`${identity}` templating
/// applies to the refs.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InjectEntry {
    host: String,
    path_prefix: Option<String>,
    service: Option<String>,
    /// `bearer` (default) | `basic`/`git` | `bearer+cookie`/`cookie` | `sigv4` | `headers`.
    shape: Option<String>,
    /// `headers` shape: header name → secret ref.
    headers: Option<BTreeMap<String, String>>,
    /// Basic-auth username; default `x-access-token`.
    username: Option<String>,
    /// Cookie name for `bearer+cookie`; default `d`.
    cookie_name: Option<String>,
    /// `SigV4` region/signing-name; default derived from a
    /// `<service>.<region>.amazonaws.com` host.
    region: Option<String>,
    aws_service: Option<String>,
    secret: Option<String>,
    cookie_secret: Option<String>,
    key_id_secret: Option<String>,
}

impl InjectEntry {
    fn into_rule(self, identity: &str) -> anyhow::Result<InjectionRule> {
        let host = self.host.trim().to_ascii_lowercase();
        anyhow::ensure!(!host.is_empty(), "inject entry with an empty host");
        let parse_ref = |s: &str| SecretRef::parse(&render_identity(s, identity)?);
        let shape = match self
            .shape
            .as_deref()
            .unwrap_or("bearer")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "bearer" => AuthShape::Bearer,
            "basic" | "git" | "gitbasic" | "git-basic" => AuthShape::Basic {
                username: self.username.unwrap_or_else(|| "x-access-token".to_owned()),
            },
            "bearer+cookie" | "cookie" | "slack" => AuthShape::BearerCookie {
                cookie_name: self.cookie_name.unwrap_or_else(|| "d".to_owned()),
            },
            "sigv4" => {
                let derived = derive_aws_host(&host);
                let region =
                    self.region.or_else(|| derived.as_ref().map(|(_, r)| r.clone())).ok_or_else(
                        || anyhow::anyhow!("inject entry for {host}: sigv4 needs region"),
                    )?;
                let service =
                    self.aws_service.or_else(|| derived.map(|(s, _)| s)).ok_or_else(|| {
                        anyhow::anyhow!("inject entry for {host}: sigv4 needs aws_service")
                    })?;
                AuthShape::SigV4 { region, service }
            }
            "headers" => {
                let mut headers = Vec::new();
                for (name, r) in self.headers.iter().flatten() {
                    let name = name.trim();
                    anyhow::ensure!(
                        !name.is_empty()
                            && !name.eq_ignore_ascii_case("authorization")
                            && name.bytes().all(|b| b.is_ascii_graphic() && b != b':'),
                        "inject entry for {host}: headers shape has an invalid header name {name:?}"
                    );
                    headers.push((name.to_owned(), parse_ref(r)?));
                }
                anyhow::ensure!(
                    !headers.is_empty(),
                    "inject entry for {host}: headers shape needs a non-empty headers map"
                );
                AuthShape::Headers { headers }
            }
            other => anyhow::bail!("inject entry for {host}: unknown shape {other:?}"),
        };
        let secret = match (&shape, self.secret) {
            (AuthShape::Headers { headers }, None) => Some(headers[0].1.clone()),
            (AuthShape::Headers { .. }, Some(_)) => {
                anyhow::bail!(
                    "inject entry for {host}: headers shape takes `headers`, not `secret`"
                )
            }
            (_, Some(s)) => Some(parse_ref(&s)?),
            (AuthShape::SigV4 { .. }, None) => None,
            (_, None) => anyhow::bail!("inject entry for {host}: missing `secret`"),
        };
        let cookie_secret = self.cookie_secret.as_deref().map(parse_ref).transpose()?;
        anyhow::ensure!(
            !matches!(shape, AuthShape::BearerCookie { .. }) || cookie_secret.is_some(),
            "inject entry for {host}: bearer+cookie shape needs cookie_secret"
        );
        let key_id_secret = self.key_id_secret.as_deref().map(parse_ref).transpose()?;
        anyhow::ensure!(
            !matches!(shape, AuthShape::SigV4 { .. })
                || key_id_secret.is_some() == secret.is_some(),
            "inject entry for {host}: sigv4 takes both key_id_secret and secret, or neither \
             (ambient AWS credentials)"
        );
        let path_prefix = self
            .path_prefix
            .map(|p| {
                let p = p.trim().to_owned();
                anyhow::ensure!(
                    p.starts_with('/'),
                    "inject entry for {host}: path_prefix must start with '/'"
                );
                Ok(p)
            })
            .transpose()?;
        Ok(InjectionRule {
            service: self.service.unwrap_or_else(|| host.clone()),
            host,
            path_prefix,
            shape,
            secret,
            cookie_secret,
            key_id_secret,
        })
    }
}

/// `<service>.<region>.amazonaws.com` → `(service, region)`.
fn derive_aws_host(host: &str) -> Option<(String, String)> {
    let rest = host.strip_suffix(".amazonaws.com")?;
    let (service, region) = rest.rsplit_once('.')?;
    (!service.is_empty() && !region.is_empty()).then(|| (service.to_owned(), region.to_owned()))
}

/// Parses the JSON inject config (an array of entries) into rules, applying
/// identity templating to every secret ref. Any malformed entry fails the whole
/// load — a partially applied credential config is worse than none.
pub fn load_inject_config(json: &str, identity: &str) -> anyhow::Result<Vec<InjectionRule>> {
    let entries: Vec<InjectEntry> =
        serde_json::from_str(json).map_err(|e| anyhow::anyhow!("parsing inject config: {e}"))?;
    entries.into_iter().map(|e| e.into_rule(identity)).collect()
}

/// The injection allow-list. Hosts NOT listed here keep today's SNI-peek
/// passthrough (no TLS termination).
#[derive(Debug, Clone)]
pub struct InjectionPolicy {
    rules: Vec<InjectionRule>,
    by_host: HashMap<String, Vec<usize>>,
}

impl InjectionPolicy {
    #[must_use]
    pub fn new(rules: Vec<InjectionRule>) -> Self {
        let mut by_host: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in rules.iter().enumerate() {
            by_host.entry(r.host.to_ascii_lowercase()).or_default().push(i);
        }
        Self { rules, by_host }
    }

    /// Rules for `host` (case-insensitive) in config order; empty ⇒ passthrough.
    #[must_use]
    pub fn rules_for(&self, host: &str) -> Vec<&InjectionRule> {
        self.by_host
            .get(&host.to_ascii_lowercase())
            .map(|idxs| idxs.iter().map(|&i| &self.rules[i]).collect())
            .unwrap_or_default()
    }
}

/// Longest matching `path_prefix` wins; ties keep config order. A path the
/// upstream could resolve differently (dot segments, `//`, encoded `/`, `.`,
/// `\\` or `%`) matches no scoped rule, only an unscoped one.
fn select_rule<'a>(rules: &'a [InjectionRule], path: &str) -> Option<&'a InjectionRule> {
    let plain = is_plain_path(path);
    let mut best: Option<&InjectionRule> = None;
    for r in rules {
        if r.path_prefix.as_deref().is_none_or(|p| plain && path_in_scope(path, p)) {
            let len = r.path_prefix.as_deref().map_or(0, str::len);
            if best.is_none_or(|b| len > b.path_prefix.as_deref().map_or(0, str::len)) {
                best = Some(r);
            }
        }
    }
    best
}

fn path_in_scope(path: &str, prefix: &str) -> bool {
    let scope = prefix.trim_end_matches('/');
    scope.is_empty()
        || path.strip_prefix(scope).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn is_plain_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    path.starts_with('/')
        && !path.contains("//")
        && !path.contains('\\')
        && !["%2f", "%2e", "%5c", "%25"].iter().any(|e| lower.contains(e))
        && path.split('/').all(|seg| !matches!(seg.split(';').next(), Some("." | "..")))
}

/// A per-pod CA (minted once at boot). The private key stays in memory here and
/// is NEVER written to disk — only the public cert PEM is exported. Leaf certs
/// for injection hosts are generated on demand and cached by SNI.
pub struct PerPodCa {
    issuer: Issuer<'static, KeyPair>,
    ca_pem: String,
    #[cfg_attr(not(test), allow(dead_code))]
    ca_der: CertificateDer<'static>,
    leaf_cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl PerPodCa {
    /// Mints a fresh CA. Call once per process boot.
    pub fn generate() -> anyhow::Result<Self> {
        let ca_key = KeyPair::generate()?;
        let mut params = CertificateParams::new(Vec::new())?;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        params.distinguished_name.push(DnType::CommonName, "cctui guard-proxy per-pod CA");
        let ca_cert = params.self_signed(&ca_key)?;
        let ca_pem = ca_cert.pem();
        let ca_der = ca_cert.der().clone();
        let issuer = Issuer::new(params, ca_key);
        Ok(Self { issuer, ca_pem, ca_der, leaf_cache: Mutex::new(HashMap::new()) })
    }

    /// The public CA cert in PEM (safe to write to the shared emptyDir).
    #[must_use]
    pub fn ca_pem(&self) -> &str {
        &self.ca_pem
    }

    /// The public CA cert in DER (used to trust the injector in tests).
    #[cfg(test)]
    #[must_use]
    pub const fn ca_der(&self) -> &CertificateDer<'static> {
        &self.ca_der
    }

    /// Returns (minting + caching) a leaf `CertifiedKey` for `host`, signed by
    /// this CA. Repeat calls for the same host return the cached `Arc`.
    pub fn leaf_for(&self, host: &str) -> anyhow::Result<Arc<CertifiedKey>> {
        {
            let cache = self.leaf_cache.lock().expect("leaf cache poisoned");
            if let Some(ck) = cache.get(host) {
                return Ok(ck.clone());
            }
        }
        let leaf_key = KeyPair::generate()?;
        let mut params = CertificateParams::new(vec![host.to_owned()])?;
        params.distinguished_name.push(DnType::CommonName, host);
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let leaf = params.signed_by(&leaf_key, &self.issuer)?;

        let key_der = PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into());
        let signing_key = any_supported_type(&key_der)
            .map_err(|e| anyhow::anyhow!("unsupported leaf key: {e}"))?;
        let certified = Arc::new(CertifiedKey::new(vec![leaf.der().clone()], signing_key));

        let mut cache = self.leaf_cache.lock().expect("leaf cache poisoned");
        Ok(cache.entry(host.to_owned()).or_insert(certified).clone())
    }
}

impl std::fmt::Debug for PerPodCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PerPodCa").finish_non_exhaustive()
    }
}

/// rustls cert resolver minting per-SNI leaf certs from the per-pod CA.
#[derive(Debug)]
pub struct SniResolver(pub Arc<PerPodCa>);

impl ResolvesServerCert for SniResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = client_hello.server_name()?.to_owned();
        match self.0.leaf_for(&host) {
            Ok(ck) => Some(ck),
            Err(e) => {
                tracing::warn!("leaf mint for {host} failed: {e}");
                None
            }
        }
    }
}

/// Ensures a process-default rustls crypto provider is installed. Idempotent.
pub fn install_crypto() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

pub fn server_config(certs: Arc<dyn ResolvesServerCert>) -> Result<ServerConfig, rustls::Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certs);
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

fn client_config(roots: RootCertStore) -> Result<ClientConfig, rustls::Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// Buffers as much of the body as the human gate needs, without consuming it,
/// so an allowed request is relayed byte for byte.
async fn review_request<C>(
    gate: &GatePolicy,
    client: &mut C,
    host: &str,
    head: &[u8],
    cbuf: &mut HttpBuf,
) -> anyhow::Result<Option<String>>
where
    C: AsyncRead + Unpin,
{
    let mut review = gate.review_head(host, head);
    let framing = body_framing(head, false);
    while review == Review::NeedBody {
        review = {
            let (body, complete) = gate::body_prefix(cbuf.buffered(), framing);
            gate.review_body(host, head, &body, complete)
        };
        if review == Review::NeedBody
            && (cbuf.buffered().len() > gate::MAX_REVIEW_BYTES || !cbuf.fill(client).await?)
        {
            review = Review::Refuse(UNREVIEWABLE_BODY.to_owned());
        }
    }
    Ok(match review {
        Review::Refuse(reason) => Some(reason),
        Review::Allow | Review::NeedBody => None,
    })
}

/// TLS-terminating credential injector for the configured host set.
pub struct Injector {
    acceptor: TlsAcceptor,
    connector: TlsConnector,
    secrets: Arc<SecretSource>,
    policy: InjectionPolicy,
    /// When present, the `github` service is served a freshly-minted GitHub App
    /// installation token instead of the stored `github` credential.
    ghapp: Option<Arc<GhAppMinter>>,
    /// Built only when a `SigV4` rule signs with ambient credentials.
    ambient: Option<Arc<AmbientAws>>,
    gate: Arc<GatePolicy>,
    /// Default branches found out so far, by host and repository.
    defaults: Mutex<HashMap<String, String>>,
}

impl Injector {
    pub fn new(
        ca: Arc<PerPodCa>,
        secrets: Arc<SecretSource>,
        policy: InjectionPolicy,
        ghapp: Option<Arc<GhAppMinter>>,
    ) -> anyhow::Result<Self> {
        install_crypto();
        let acceptor = TlsAcceptor::from(Arc::new(server_config(Arc::new(SniResolver(ca)))?));
        let connector = Self::build_connector(Vec::new())?;
        let ambient = policy
            .rules
            .iter()
            .any(InjectionRule::signs_with_ambient_aws)
            .then(AmbientAws::default_chain)
            .transpose()?
            .map(Arc::new);
        let gate = Arc::new(GatePolicy::default());
        Ok(Self {
            acceptor,
            connector,
            secrets,
            policy,
            ghapp,
            ambient,
            gate,
            defaults: Mutex::default(),
        })
    }

    #[must_use]
    pub fn with_gate(mut self, gate: Arc<GatePolicy>) -> Self {
        self.gate = gate;
        self
    }

    pub fn build_connector(
        extra_roots: Vec<CertificateDer<'static>>,
    ) -> anyhow::Result<TlsConnector> {
        install_crypto();
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        for cert in extra_roots {
            roots.add(cert).map_err(|e| {
                anyhow::anyhow!(
                    "rejecting extra trust root; refusing an incomplete trust store: {e}"
                )
            })?;
        }
        let mut config = client_config(roots)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(TlsConnector::from(Arc::new(config)))
    }

    /// True if `host` (no port) is on the injection allow-list.
    #[must_use]
    pub fn should_inject(&self, host: &str) -> bool {
        !self.policy.rules_for(host).is_empty()
    }

    /// Terminates TLS on `conn`, injects credentials per request, and forwards
    /// upstream to `addrs` (already checked by the caller; never re-resolved).
    /// `prefix` is the bytes already peeked off `conn` (the `ClientHello`) that
    /// must be replayed into the TLS handshake.
    pub async fn handle(
        &self,
        conn: TcpStream,
        prefix: Vec<u8>,
        host: &str,
        addrs: &[SocketAddr],
    ) -> anyhow::Result<()> {
        let host = host.to_ascii_lowercase();
        let rules: Vec<InjectionRule> = self.policy.rules_for(&host).into_iter().cloned().collect();
        anyhow::ensure!(!rules.is_empty(), "no injection rule for {host}");

        let mut client = self.acceptor.accept(PrefixedStream::new(conn, prefix)).await?;
        let dialer = Dialer {
            connector: &self.connector,
            server_name: ServerName::try_from(host.clone())?,
            host: &host,
            addrs,
        };
        self.pump(&mut client, &dialer, &rules).await
    }

    /// An upstream that closes an idle keep-alive is dropped and redialled on
    /// the next request: the client must never see a bare EOF.
    async fn pump<C>(
        &self,
        client: &mut C,
        dialer: &Dialer<'_>,
        rules: &[InjectionRule],
    ) -> anyhow::Result<()>
    where
        C: AsyncRead + AsyncWrite + Unpin,
    {
        let mut cbuf = HttpBuf::default();
        let mut upstream: Option<UpstreamConn<UpstreamTls>> = None;
        loop {
            let head = match next_request(&mut cbuf, client, upstream.as_mut()).await? {
                Idle::Request(head) => head,
                Idle::ClientClosed => return Ok(()),
                Idle::UpstreamClosed => {
                    tracing::debug!("inject upstream {} closed an idle keep-alive", dialer.host);
                    upstream = None;
                    continue;
                }
            };
            match self.serve_one(client, upstream.take(), dialer, rules, &head, &mut cbuf).await? {
                Step::KeepAlive(conn) => upstream = Some(*conn),
                Step::Close => return Ok(()),
            }
        }
    }

    async fn serve_one<C>(
        &self,
        client: &mut C,
        upstream: Option<UpstreamConn<UpstreamTls>>,
        dialer: &Dialer<'_>,
        rules: &[InjectionRule],
        head: &[u8],
        cbuf: &mut HttpBuf,
    ) -> anyhow::Result<Step<UpstreamTls>>
    where
        C: AsyncRead + AsyncWrite + Unpin,
    {
        if !host_is_only(head, dialer.host) {
            tracing::warn!("REFUSE {}: inner Host names another host", dialer.host);
            refuse_request(client, "Host is not the intercepted host").await?;
            return Ok(Step::Close);
        }
        if let Some(reason) = self.gate_refusal(client, dialer, rules, head, cbuf).await? {
            tracing::warn!(
                "REFUSE {} {}: {reason}",
                dialer.host,
                request_path(head).unwrap_or_default()
            );
            refuse_request(client, &reason).await?;
            return Ok(Step::Close);
        }
        let upstream = if upstream.is_some() { upstream } else { dialer.dial().await };
        let Some(mut conn) = upstream else {
            bad_gateway(client).await?;
            return Ok(Step::Close);
        };
        let sent =
            self.send_request(client, &mut conn.stream, dialer.host, rules, head, cbuf).await?;
        let Some(resp_head) = conn.await_response(sent, dialer).await else {
            bad_gateway(client).await?;
            return Ok(Step::Close);
        };
        let framing = response_framing(&resp_head, request_method(head).as_deref());
        client.write_all(&resp_head).await?;
        conn.ubuf.relay_body(&mut conn.stream, client, framing).await?;
        client.flush().await?;
        conn.reused = true;

        if framing == Framing::UntilClose || wants_close(head) || wants_close(&resp_head) {
            return Ok(Step::Close);
        }
        Ok(Step::KeepAlive(Box::new(conn)))
    }

    /// The configured list decides first, so what it refuses costs no lookup.
    async fn gate_refusal<C>(
        &self,
        client: &mut C,
        dialer: &Dialer<'_>,
        rules: &[InjectionRule],
        head: &[u8],
        cbuf: &mut HttpBuf,
    ) -> anyhow::Result<Option<String>>
    where
        C: AsyncRead + Unpin,
    {
        let refusal = review_request(&self.gate, client, dialer.host, head, cbuf).await?;
        if refusal.is_some() {
            return Ok(refusal);
        }
        let Some(query) = self.gate.default_branch_query(dialer.host, head) else {
            return Ok(None);
        };
        let default = self.default_branch(dialer, rules, &query).await;
        let gate = self.gate.with_default_branch(default);
        review_request(&gate, client, dialer.host, head, cbuf).await
    }

    async fn send_request<C, U>(
        &self,
        client: &mut C,
        upstream: &mut U,
        host: &str,
        rules: &[InjectionRule],
        head: &[u8],
        cbuf: &mut HttpBuf,
    ) -> anyhow::Result<Sent>
    where
        C: AsyncRead + Unpin,
        U: AsyncWrite + Unpin,
    {
        let mut tee = ReplayTee::new(upstream);
        // Every rule path-scoped and none matching ⇒ forward the agent's
        // head unchanged (same fail-closed stance as a credential miss).
        match select_rule(rules, &request_path(head).unwrap_or_default()) {
            Some(rule) if matches!(rule.shape, AuthShape::SigV4 { .. }) => {
                self.forward_sigv4(client, &mut tee, host, rule, head, cbuf).await?;
            }
            rule => {
                let outbound = match rule {
                    Some(rule) => self.inject_head(host, rule, head).await,
                    None => head.to_vec(),
                };
                tee.write_all(&outbound).await?;
                cbuf.relay_body(client, &mut tee, body_framing(head, false)).await?;
            }
        }
        tee.flush().await?;
        Ok(tee.into_sent())
    }

    /// Builds the outbound request head. On a successful fetch: strip the
    /// agent's auth and substitute the real credential. On NotFound/Backend:
    /// forward the ORIGINAL head unchanged (fail-closed — never a blank secret).
    #[allow(clippy::cognitive_complexity)]
    async fn inject_head(&self, host: &str, rule: &InjectionRule, head: &[u8]) -> Vec<u8> {
        if let AuthShape::Headers { headers } = &rule.shape {
            let mut pairs: Vec<(&str, Credential)> = Vec::with_capacity(headers.len());
            for (name, r) in headers {
                match self.secrets.fetch(r).await {
                    Ok(c) => pairs.push((name, c)),
                    Err(e) => {
                        tracing::warn!(
                            "header {name} fetch for {}/{host} failed; forwarding agent headers \
                             unchanged (fail closed): {e}",
                            rule.service
                        );
                        return head.to_vec();
                    }
                }
            }
            let pairs: Vec<(&str, &str)> = pairs.iter().map(|(n, c)| (*n, c.expose())).collect();
            return rewrite_head_named(head, &pairs);
        }
        match self.resolve_credential(rule).await {
            Ok(cred) => {
                let cookie = match (&rule.shape, &rule.cookie_secret) {
                    (AuthShape::BearerCookie { .. }, Some(r)) => {
                        match self.secrets.fetch(r).await {
                            Ok(c) => Some(c.expose().to_owned()),
                            Err(e) => {
                                tracing::warn!(
                                    "companion cookie fetch for {}/{host} failed; forwarding agent \
                                 header unchanged (fail closed): {e}",
                                    rule.service
                                );
                                return head.to_vec();
                            }
                        }
                    }
                    _ => None,
                };
                rewrite_head(head, &rule.shape, cred.expose(), cookie.as_deref())
            }
            Err(SecretError::NotFound { .. }) => {
                tracing::debug!(
                    "no credential for {}/{host}; forwarding agent header unchanged",
                    rule.service
                );
                head.to_vec()
            }
            Err(SecretError::Backend(e)) => {
                tracing::warn!(
                    "secret backend error for {}/{host} (forwarding agent header): {e}",
                    rule.service
                );
                head.to_vec()
            }
        }
    }

    /// Resolves the credential for a rule. A configured GitHub-App provider
    /// mints a short-lived installation token for its service label; a
    /// `NotFound` there (no App key provisioned) falls back to the rule's own
    /// secret ref, which is what keeps the App path inert until an operator
    /// wires it up.
    async fn resolve_credential(&self, rule: &InjectionRule) -> Result<Credential, SecretError> {
        if let Some(app) = &self.ghapp
            && app.handles(&rule.service)
        {
            match app.mint().await {
                Ok(cred) => return Ok(cred),
                Err(SecretError::NotFound { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        let Some(secret) = &rule.secret else {
            return Err(SecretError::NotFound { what: format!("{} has no secret", rule.service) });
        };
        self.secrets.fetch(secret).await
    }

    /// `SigV4` signs the body hash, so the body is buffered (≤ [`MAX_SIGV4_BODY`])
    /// before the head is rewritten; the buffered bytes are forwarded verbatim.
    /// Chunked or oversized bodies can't be hashed — those forward unchanged,
    /// like a credential miss.
    async fn forward_sigv4<C, U>(
        &self,
        client: &mut C,
        upstream: &mut U,
        host: &str,
        rule: &InjectionRule,
        head: &[u8],
        cbuf: &mut HttpBuf,
    ) -> anyhow::Result<()>
    where
        C: AsyncRead + Unpin,
        U: AsyncWrite + Unpin,
    {
        let body = match body_framing(head, false) {
            Framing::None => Some(Vec::new()),
            Framing::Length(n) if n <= MAX_SIGV4_BODY => {
                let mut body = Vec::with_capacity(n);
                cbuf.relay_counted(client, &mut body, n).await?;
                Some(body)
            }
            framing => {
                tracing::warn!(
                    "sigv4 for {}/{host}: unbufferable body ({framing:?}); forwarding unchanged",
                    rule.service
                );
                upstream.write_all(head).await?;
                cbuf.relay_body(client, upstream, framing).await?;
                None
            }
        };
        if let Some(body) = body {
            let outbound = self.sign_sigv4(host, rule, head, &body).await;
            upstream.write_all(&outbound).await?;
            upstream.write_all(&body).await?;
        }
        Ok(())
    }

    /// Fail-closed like [`Self::inject_head`]: any credential or signing
    /// failure forwards the agent's original head unchanged.
    async fn sign_sigv4(
        &self,
        host: &str,
        rule: &InjectionRule,
        head: &[u8],
        body: &[u8],
    ) -> Vec<u8> {
        let AuthShape::SigV4 { region, service } = &rule.shape else {
            return head.to_vec();
        };
        let creds = match self.sigv4_credentials(rule).await {
            Ok(creds) => creds,
            Err(e) => {
                tracing::warn!(
                    "sigv4 credentials for {}/{host} (forwarding agent header): {e:#}",
                    rule.service
                );
                return head.to_vec();
            }
        };
        match sigv4_head(head, host, region, service, &creds, body) {
            Ok(signed) => signed,
            Err(e) => {
                tracing::warn!(
                    "sigv4 signing for {}/{host} (forwarding agent header): {e}",
                    rule.service
                );
                head.to_vec()
            }
        }
    }

    async fn sigv4_credentials(&self, rule: &InjectionRule) -> anyhow::Result<AwsCredentials> {
        match (&rule.key_id_secret, &rule.secret, &self.ambient) {
            (Some(key_id_ref), Some(secret_ref), _) => {
                match (self.secrets.fetch(key_id_ref).await, self.secrets.fetch(secret_ref).await) {
                    (Ok(k), Ok(s)) => Ok(AwsCredentials::new(k.expose(), s.expose())),
                    (Err(e), _) | (_, Err(e)) => Err(anyhow::anyhow!("{e}")),
                }
            }
            (None, None, Some(ambient)) => ambient.credentials().await,
            _ => anyhow::bail!("no AWS credential source for this rule"),
        }
    }
}

const MAX_SIGV4_BODY: usize = 1024 * 1024;

pub const MAX_REPLAY_BYTES: usize = 1024 * 1024;

const BAD_GATEWAY: &[u8] = b"HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\n\
Content-Length: 37\r\nConnection: close\r\n\r\nupstream closed without a response.\r\n";

type UpstreamTls = tokio_rustls::client::TlsStream<TcpStream>;

/// Opens fresh upstream connections for a forwarding loop that must survive
/// the upstream closing an idle keep-alive.
pub trait Redial: Sync {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send;

    fn host(&self) -> &str;

    fn dial(&self) -> impl Future<Output = Option<UpstreamConn<Self::Stream>>> + Send;
}

pub struct Dialer<'a> {
    pub connector: &'a TlsConnector,
    pub server_name: ServerName<'static>,
    pub host: &'a str,
    pub addrs: &'a [SocketAddr],
}

/// Plain TCP to a fixed address list.
pub struct TcpDialer<'a> {
    pub host: &'a str,
    pub addrs: &'a [SocketAddr],
}

async fn connect_tcp(host: &str, addrs: &[SocketAddr]) -> Option<TcpStream> {
    match tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(addrs)).await {
        Ok(Ok(s)) => Some(s),
        Ok(Err(e)) => {
            tracing::warn!("dial upstream {host} failed: {e}");
            None
        }
        Err(_) => {
            tracing::warn!("dial upstream {host} timed out ({} address(es))", addrs.len());
            None
        }
    }
}

impl Redial for TcpDialer<'_> {
    type Stream = TcpStream;

    fn host(&self) -> &str {
        self.host
    }

    async fn dial(&self) -> Option<UpstreamConn<TcpStream>> {
        connect_tcp(self.host, self.addrs).await.map(UpstreamConn::fresh)
    }
}

impl Redial for Dialer<'_> {
    type Stream = UpstreamTls;

    fn host(&self) -> &str {
        self.host
    }

    async fn dial(&self) -> Option<UpstreamConn<UpstreamTls>> {
        let host = self.host;
        let tcp = connect_tcp(host, self.addrs).await?;
        match self.connector.connect(self.server_name.clone(), tcp).await {
            Ok(stream) => Some(UpstreamConn::fresh(stream)),
            Err(e) => {
                tracing::warn!("upstream TLS to {host} failed: {e}");
                None
            }
        }
    }
}

pub struct UpstreamConn<S> {
    pub stream: S,
    pub ubuf: HttpBuf,
    pub reused: bool,
}

enum ResponseHead {
    Head(Vec<u8>),
    ClosedEarly,
    Broken,
}

impl<S: AsyncRead + AsyncWrite + Unpin> UpstreamConn<S> {
    pub const fn fresh(stream: S) -> Self {
        Self { stream, ubuf: HttpBuf { buf: Vec::new() }, reused: false }
    }

    /// The final response head. Interim ones are dropped: by now the request is
    /// sent whole, so its client no longer waits for a `100 Continue`.
    async fn read_response_head(&mut self, host: &str) -> ResponseHead {
        let mut interim = false;
        loop {
            match self.ubuf.read_head(&mut self.stream).await {
                Ok(Some(head)) if is_interim(&head) => interim = true,
                Ok(Some(head)) => return ResponseHead::Head(head),
                // An upstream that said `100` has taken the request: no replay.
                Ok(None) if interim => {
                    tracing::warn!("upstream {host} closed after an interim response");
                    return ResponseHead::Broken;
                }
                Ok(None) => return ResponseHead::ClosedEarly,
                Err(_) if !interim && self.ubuf.buf.is_empty() => {
                    return ResponseHead::ClosedEarly;
                }
                Err(e) => {
                    tracing::warn!("upstream {host} broke mid response head: {e}");
                    return ResponseHead::Broken;
                }
            }
        }
    }

    /// The response head for `sent`, replaying it once on a fresh connection
    /// when a reused one closed before answering. `None` ⇒ answer 502.
    #[allow(clippy::cognitive_complexity)]
    pub async fn await_response<D>(&mut self, sent: Sent, dialer: &D) -> Option<Vec<u8>>
    where
        D: Redial<Stream = S>,
    {
        let host = dialer.host();
        let first = if sent.upstream_failed {
            ResponseHead::ClosedEarly
        } else {
            self.read_response_head(host).await
        };
        match first {
            ResponseHead::Head(head) => return Some(head),
            ResponseHead::Broken => return None,
            ResponseHead::ClosedEarly => {}
        }
        if !self.reused {
            tracing::warn!("upstream {host} closed a fresh connection before responding");
            return None;
        }
        let Some(replay) = sent.replay else {
            tracing::warn!(
                "upstream {host} dropped a reused connection before responding; request \
                 exceeds the {MAX_REPLAY_BYTES}-byte replay cap"
            );
            return None;
        };
        tracing::info!("upstream {host} dropped a reused connection before responding; replaying");
        let mut fresh = dialer.dial().await?;
        let written = async {
            fresh.stream.write_all(&replay).await?;
            fresh.stream.flush().await
        }
        .await;
        if let Err(e) = written {
            tracing::warn!("replay to {host} failed: {e}");
            return None;
        }
        match fresh.read_response_head(host).await {
            ResponseHead::Head(head) => {
                *self = fresh;
                Some(head)
            }
            ResponseHead::ClosedEarly | ResponseHead::Broken => {
                tracing::warn!("replay to {host} got no response");
                None
            }
        }
    }
}

pub enum Step<S> {
    KeepAlive(Box<UpstreamConn<S>>),
    Close,
}

pub enum Idle {
    Request(Vec<u8>),
    ClientClosed,
    UpstreamClosed,
}

/// Waits for the next client request head while watching the idle upstream.
/// Any upstream readiness counts as closed: a stray byte would desync framing.
pub async fn next_request<C, S>(
    cbuf: &mut HttpBuf,
    client: &mut C,
    upstream: Option<&mut UpstreamConn<S>>,
) -> anyhow::Result<Idle>
where
    C: AsyncRead + Unpin,
    S: AsyncRead + Unpin,
{
    let Some(up) = upstream else {
        return Ok(cbuf.read_head(client).await?.map_or(Idle::ClientClosed, Idle::Request));
    };
    let mut probe = [0u8; 1];
    tokio::select! {
        biased;
        head = cbuf.read_head(client) => Ok(head?.map_or(Idle::ClientClosed, Idle::Request)),
        _ = up.stream.read(&mut probe) => Ok(Idle::UpstreamClosed),
    }
}

const UNREVIEWABLE_BODY: &str = "human gate refuses a request body it could not review";

async fn refuse_request<C: AsyncWrite + Unpin>(client: &mut C, reason: &str) -> anyhow::Result<()> {
    let body = serde_json::json!({ "message": reason }).to_string();
    let head = format!(
        "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    client.write_all(head.as_bytes()).await?;
    client.write_all(body.as_bytes()).await?;
    client.flush().await?;
    let _ = client.shutdown().await;
    Ok(())
}

pub async fn bad_gateway<C: AsyncWrite + Unpin>(client: &mut C) -> anyhow::Result<()> {
    client.write_all(BAD_GATEWAY).await?;
    client.flush().await?;
    let _ = client.shutdown().await;
    Ok(())
}

pub struct Sent {
    replay: Option<Vec<u8>>,
    upstream_failed: bool,
}

/// Writes through to the upstream while keeping a capped copy for a replay.
/// An upstream write error is recorded, not returned, so the client's body is
/// still drained and the exchange can be replayed or answered with a 502.
pub struct ReplayTee<'a, W> {
    inner: &'a mut W,
    copy: Vec<u8>,
    overflow: bool,
    failed: bool,
}

impl<'a, W> ReplayTee<'a, W> {
    pub const fn new(inner: &'a mut W) -> Self {
        Self { inner, copy: Vec::new(), overflow: false, failed: false }
    }

    fn record(&mut self, bytes: &[u8]) {
        if self.overflow {
            return;
        }
        if self.copy.len() + bytes.len() > MAX_REPLAY_BYTES {
            self.overflow = true;
            self.copy = Vec::new();
        } else {
            self.copy.extend_from_slice(bytes);
        }
    }

    pub fn into_sent(self) -> Sent {
        Sent { replay: (!self.overflow).then_some(self.copy), upstream_failed: self.failed }
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for ReplayTee<'_, W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let n = if this.failed {
            buf.len()
        } else {
            match Pin::new(&mut *this.inner).poll_write(cx, buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(n)) if n > 0 || buf.is_empty() => n,
                Poll::Ready(Ok(_) | Err(_)) => {
                    this.failed = true;
                    buf.len()
                }
            }
        };
        this.record(&buf[..n]);
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if !this.failed {
            match Pin::new(&mut *this.inner).poll_flush(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(_)) => this.failed = true,
            }
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.get_mut().inner).poll_shutdown(cx)
    }
}

/// The request line, and the header lines up to the end of the header block.
fn split_head(text: &str) -> (&str, impl Iterator<Item = &str>) {
    let mut lines = text.split("\r\n");
    (lines.next().unwrap_or_default(), lines.take_while(|line| !line.is_empty()))
}

/// Rebuilds a request head with a fresh `SigV4` signature over `body`: the
/// agent's `Authorization` and `x-amz-*` signing artifacts are stripped, every
/// other header is forwarded, and only `host`, `content-type`, and the
/// remaining `x-amz-*` headers are covered by the signature (AWS requires all
/// `x-amz-*` headers present in the request to be signed). A session token
/// adds a signed `x-amz-security-token`.
fn sigv4_head(
    head: &[u8],
    host: &str,
    region: &str,
    service: &str,
    creds: &AwsCredentials,
    body: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let text = String::from_utf8_lossy(head);
    let (request_line, lines) = split_head(&text);
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default();
    let target = parts.next().ok_or_else(|| anyhow::anyhow!("bad request line"))?;
    anyhow::ensure!(!method.is_empty(), "bad request line");

    let mut kept: Vec<(String, String)> = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let name = name.trim();
        if name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("x-amz-date")
            || name.eq_ignore_ascii_case("x-amz-content-sha256")
            || name.eq_ignore_ascii_case("x-amz-security-token")
        {
            continue;
        }
        kept.push((name.to_owned(), value.trim().to_owned()));
    }

    let signed_host = kept
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("host"))
        .map_or(host, |(_, v)| v.as_str())
        .to_owned();
    let signable: Vec<(&str, &str)> = kept
        .iter()
        .filter(|(n, _)| {
            n.eq_ignore_ascii_case("content-type")
                || n.len() >= 6 && n.as_bytes()[..6].eq_ignore_ascii_case(b"x-amz-")
        })
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = sigv4::canonical_uri(path);
    let query = sigv4::canonical_query(query);
    let req = sigv4::Request {
        method,
        host: &signed_host,
        path: &path,
        query: &query,
        headers: &signable,
        body,
    };
    let signed = sigv4::sign(creds, sigv4::Scope { region, service }, &req, SystemTime::now());
    for (name, value) in signed {
        kept.push((name.to_owned(), value));
    }

    let mut out = String::with_capacity(head.len() + 256);
    out.push_str(request_line);
    out.push_str("\r\n");
    for (name, value) in kept {
        out.push_str(&name);
        out.push_str(": ");
        out.push_str(&value);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    Ok(out.into_bytes())
}

/// Rebuilds an HTTP/1.1 request head, removing every agent-supplied auth carrier
/// and substituting the injected one. Operates on the head bytes only; the body
/// is streamed untouched. Only ever called with a real `credential`.
pub fn rewrite_head(
    head: &[u8],
    shape: &AuthShape,
    credential: &str,
    cookie: Option<&str>,
) -> Vec<u8> {
    let text = String::from_utf8_lossy(head);
    let (request_line, lines) = split_head(&text);

    let mut kept: Vec<String> = Vec::new();
    for line in lines {
        let name = line.split(':').next().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case("authorization") {
            continue; // always strip the agent's Authorization
        }
        if let AuthShape::BearerCookie { cookie_name } = shape
            && name.eq_ignore_ascii_case("cookie")
        {
            if let Some(rewritten) = strip_named_cookie(line, cookie_name)
                && !rewritten.is_empty()
            {
                kept.push(rewritten);
            }
            continue;
        }
        kept.push(line.to_owned());
    }

    match shape {
        AuthShape::Bearer | AuthShape::BearerCookie { .. } => {
            kept.push(format!("Authorization: Bearer {credential}"));
        }
        AuthShape::Basic { username } => {
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("{username}:{credential}"));
            kept.push(format!("Authorization: Basic {encoded}"));
        }
        AuthShape::SigV4 { .. } => unreachable!("sigv4 is routed through forward_sigv4"),
        AuthShape::Headers { .. } => unreachable!("headers is routed through rewrite_head_named"),
    }
    if let AuthShape::BearerCookie { cookie_name } = shape
        && let Some(c) = cookie
    {
        kept.push(format!("Cookie: {cookie_name}={c}"));
    }

    assemble_head(head.len(), request_line, &kept)
}

fn rewrite_head_named(head: &[u8], pairs: &[(&str, &str)]) -> Vec<u8> {
    let text = String::from_utf8_lossy(head);
    let (request_line, lines) = split_head(&text);

    let mut kept: Vec<String> = Vec::new();
    for line in lines {
        let name = line.split(':').next().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case("authorization")
            || pairs.iter().any(|(n, _)| name.eq_ignore_ascii_case(n))
        {
            continue;
        }
        kept.push(line.to_owned());
    }
    for (name, value) in pairs {
        kept.push(format!("{name}: {value}"));
    }
    assemble_head(head.len(), request_line, &kept)
}

fn assemble_head(capacity_hint: usize, request_line: &str, kept: &[String]) -> Vec<u8> {
    let mut out = String::with_capacity(capacity_hint + 128);
    out.push_str(request_line);
    out.push_str("\r\n");
    for line in kept {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// Removes the `<name>=<value>` pair from a `Cookie:` header line, returning
/// the line without it, or `Some("")` if nothing but that cookie remained.
fn strip_named_cookie(line: &str, name: &str) -> Option<String> {
    let value = line.split_once(':')?.1.trim();
    let prefix = format!("{name}=");
    let kept: Vec<&str> = value
        .split(';')
        .map(str::trim)
        .filter(|pair| !pair.is_empty() && !pair.starts_with(&prefix))
        .collect();
    if kept.is_empty() { Some(String::new()) } else { Some(format!("Cookie: {}", kept.join("; "))) }
}

// ---- HTTP/1.1 message framing ----------------------------------------------

/// Body framing of an HTTP/1.1 message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    None,
    Length(usize),
    Chunked,
    UntilClose,
}

const MAX_HEAD: usize = 64 * 1024;

/// A tiny buffered HTTP reader: reads a message head (up to `\r\n\r\n`) and
/// keeps any bytes read past it for the body relay.
#[derive(Default)]
pub struct HttpBuf {
    buf: Vec<u8>,
}

impl HttpBuf {
    /// Reads bytes until the end of the header block. Returns the head bytes
    /// (including the terminating `\r\n\r\n`), or `None` on a clean EOF before
    /// any head. Leftover bytes stay in `self.buf` for the body relay.
    pub async fn read_head<S: AsyncRead + Unpin>(
        &mut self,
        stream: &mut S,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let mut scan_from = 0usize;
        loop {
            if let Some(pos) = find_head_end(&self.buf, scan_from) {
                return Ok(Some(self.buf.drain(..pos).collect()));
            }
            scan_from = self.buf.len().saturating_sub(3);
            if self.buf.len() > MAX_HEAD {
                anyhow::bail!("HTTP head exceeds {MAX_HEAD} bytes");
            }
            let mut chunk = [0u8; 8192];
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                anyhow::bail!("connection closed mid-head");
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Relays a message body from `src` to `dst` per `framing`, draining any
    /// buffered leftover first.
    pub async fn relay_body<S, D>(
        &mut self,
        src: &mut S,
        dst: &mut D,
        framing: Framing,
    ) -> anyhow::Result<()>
    where
        S: AsyncRead + Unpin,
        D: AsyncWrite + Unpin,
    {
        match framing {
            Framing::None => Ok(()),
            Framing::Length(remaining) => self.relay_counted(src, dst, remaining).await,
            Framing::Chunked => self.relay_chunked(src, dst).await,
            Framing::UntilClose => {
                if !self.buf.is_empty() {
                    dst.write_all(&self.buf).await?;
                    self.buf.clear();
                }
                let mut chunk = [0u8; 8192];
                loop {
                    let n = src.read(&mut chunk).await?;
                    if n == 0 {
                        return Ok(());
                    }
                    dst.write_all(&chunk[..n]).await?;
                }
            }
        }
    }

    pub const fn buffered(&self) -> &[u8] {
        self.buf.as_slice()
    }

    /// Reads more of `src` into the buffer, consuming nothing; `false` on EOF.
    pub async fn fill<S: AsyncRead + Unpin>(&mut self, src: &mut S) -> anyhow::Result<bool> {
        let mut chunk = [0u8; 8192];
        let n = src.read(&mut chunk).await?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n > 0)
    }

    /// Bytes read past the last message head, e.g. the first frames after a
    /// protocol switch.
    pub fn take_buffered(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }

    async fn relay_counted<S, D>(
        &mut self,
        src: &mut S,
        dst: &mut D,
        mut remaining: usize,
    ) -> anyhow::Result<()>
    where
        S: AsyncRead + Unpin,
        D: AsyncWrite + Unpin,
    {
        if !self.buf.is_empty() {
            let take = self.buf.len().min(remaining);
            dst.write_all(&self.buf[..take]).await?;
            self.buf.drain(..take);
            remaining -= take;
        }
        let mut chunk = [0u8; 8192];
        while remaining > 0 {
            // Never read past `remaining`: the excess belongs to the next
            // message/chunk head and would be dropped.
            let cap = remaining.min(chunk.len());
            let n = src.read(&mut chunk[..cap]).await?;
            if n == 0 {
                anyhow::bail!("closed with {remaining} body bytes outstanding");
            }
            dst.write_all(&chunk[..n]).await?;
            remaining -= n;
        }
        Ok(())
    }

    /// Relays a chunked body verbatim, stopping after the terminating
    /// zero-length chunk and its trailers.
    async fn relay_chunked<S, D>(&mut self, src: &mut S, dst: &mut D) -> anyhow::Result<()>
    where
        S: AsyncRead + Unpin,
        D: AsyncWrite + Unpin,
    {
        loop {
            let line = self.read_line(src).await?;
            dst.write_all(&line).await?;
            let size_str =
                std::str::from_utf8(&line).unwrap_or("").split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_str, 16)
                .map_err(|_| anyhow::anyhow!("bad chunk size {size_str:?}"))?;
            if size == 0 {
                loop {
                    let trailer = self.read_line(src).await?;
                    dst.write_all(&trailer).await?;
                    if trailer == b"\r\n" || trailer == b"\n" {
                        return Ok(());
                    }
                }
            }
            self.relay_counted(src, dst, size + 2).await?; // chunk data + CRLF
        }
    }

    /// Reads a single LF-terminated line (including the terminator).
    async fn read_line<S: AsyncRead + Unpin>(&mut self, src: &mut S) -> anyhow::Result<Vec<u8>> {
        loop {
            if let Some(idx) = self.buf.iter().position(|&b| b == b'\n') {
                return Ok(self.buf.drain(..=idx).collect());
            }
            let mut chunk = [0u8; 512];
            let n = src.read(&mut chunk).await?;
            if n == 0 {
                anyhow::bail!("closed mid-line");
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }
}

fn find_head_end(buf: &[u8], from: usize) -> Option<usize> {
    if buf.len() < 4 {
        return None;
    }
    let start = from.min(buf.len());
    buf[start..].windows(4).position(|w| w == b"\r\n\r\n").map(|p| start + p + 4)
}

/// The request method (uppercased) from a request head.
pub fn request_method(head: &[u8]) -> Option<String> {
    let line = head.split(|&b| b == b'\n').next()?;
    let method = line.split(|&b| b == b' ').next()?;
    Some(String::from_utf8_lossy(method).trim().to_ascii_uppercase())
}

/// The request path (query string stripped) from a request head.
pub fn request_path(head: &[u8]) -> Option<String> {
    let line = head.split(|&b| b == b'\n').next()?;
    let target = line.split(|&b| b == b' ').nth(1)?;
    let target = String::from_utf8_lossy(target);
    Some(target.split('?').next().unwrap_or_default().to_owned())
}

/// True when every `Host` header (at most one) names `host`.
fn host_is_only(head: &[u8], host: &str) -> bool {
    let mut values = head.split(|&b| b == b'\n').skip(1).filter_map(|line| {
        let line = line.trim_ascii();
        let colon = line.iter().position(|&b| b == b':')?;
        line[..colon].eq_ignore_ascii_case(b"host").then(|| line[colon + 1..].trim_ascii())
    });
    let first = values.next();
    values.next().is_none()
        && first.is_none_or(|v| {
            let v = String::from_utf8_lossy(v);
            crate::forward::http1::same_host(crate::forward::http1::split_host_header(&v).0, host)
        })
}

/// Case-insensitive header value lookup within a message head.
pub fn header_value<'a>(head: &'a [u8], name: &str) -> Option<&'a [u8]> {
    for line in head.split(|&b| b == b'\n').skip(1) {
        let line = line.trim_ascii();
        if let Some(colon) = line.iter().position(|&b| b == b':')
            && line[..colon].eq_ignore_ascii_case(name.as_bytes())
        {
            return Some(line[colon + 1..].trim_ascii());
        }
    }
    None
}

fn contains_token(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

pub fn body_framing(head: &[u8], is_response: bool) -> Framing {
    if header_value(head, "transfer-encoding").is_some_and(|v| contains_token(v, b"chunked")) {
        return Framing::Chunked;
    }
    if let Some(len) = header_value(head, "content-length")
        .and_then(|v| std::str::from_utf8(v).ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        return Framing::Length(len);
    }
    if is_response { Framing::UntilClose } else { Framing::None }
}

/// Response framing per RFC 7230: HEAD, 1xx, 204, 304 carry no body regardless
/// of headers.
pub fn response_framing(head: &[u8], request_method: Option<&str>) -> Framing {
    let status = response_status(head);
    if request_method == Some("HEAD")
        || matches!(status, Some(204 | 304))
        || status.is_some_and(|s| (100..200).contains(&s))
    {
        return Framing::None;
    }
    body_framing(head, true)
}

pub fn response_status(head: &[u8]) -> Option<u16> {
    let line = head.split(|&b| b == b'\n').next()?;
    let mut parts = line.split(|&b| b == b' ');
    parts.next()?; // HTTP/1.1
    std::str::from_utf8(parts.next()?).ok()?.trim().parse().ok()
}

/// A 1xx that precedes the real answer; `101` is itself the answer.
fn is_interim(head: &[u8]) -> bool {
    response_status(head).is_some_and(|s| s != 101 && (100..200).contains(&s))
}

pub fn wants_close(head: &[u8]) -> bool {
    if let Some(conn) = header_value(head, "connection") {
        if contains_token(conn, b"close") {
            return true;
        }
        if contains_token(conn, b"keep-alive") {
            return false;
        }
    }
    // No Connection header: HTTP/1.0 defaults to close, HTTP/1.1 to keep-alive.
    head.split(|&b| b == b'\n').next().is_some_and(|line| contains_token(line, b"HTTP/1.0"))
}

/// A `TcpStream` with a leading byte prefix replayed before the socket's own
/// reads — feeds the already-peeked `ClientHello` into the TLS handshake.
pub struct PrefixedStream {
    inner: TcpStream,
    prefix: Vec<u8>,
    pos: usize,
}

impl PrefixedStream {
    pub const fn new(inner: TcpStream, prefix: Vec<u8>) -> Self {
        Self { inner, prefix, pos: 0 }
    }
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.pos < self.prefix.len() {
            let remaining = &self.prefix[self.pos..];
            let n = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..n]);
            self.pos += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::large_futures)]
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn head(body: &str) -> Vec<u8> {
        body.replace('\n', "\r\n").into_bytes()
    }

    fn as_text(v: &[u8]) -> String {
        String::from_utf8(v.to_vec()).unwrap()
    }

    fn test_ref(var: &str) -> SecretRef {
        SecretRef::Env { var: var.to_owned() }
    }

    #[test]
    fn policy_matches_case_insensitively() {
        let json = r#"[
            {"host": "api.github.com", "service": "github", "secret": "env:GH"},
            {"host": "github.com", "service": "github", "shape": "git", "secret": "env:GH"}
        ]"#;
        let policy = InjectionPolicy::new(load_inject_config(json, "acme").unwrap());
        assert_eq!(policy.rules_for("API.GitHub.com")[0].service, "github");
        assert!(matches!(policy.rules_for("github.com")[0].shape, AuthShape::Basic { .. }));
        assert!(policy.rules_for("example.com").is_empty());
    }

    #[test]
    fn inject_config_parses_shapes_refs_and_templating() {
        let json = r#"[
            {"host": "api.github.com", "service": "github",
             "secret": "vault:kvmount/data/cctui/workers#GITHUB_TOKEN_${IDENTITY}"},
            {"host": "GitHub.com", "service": "github", "shape": "git",
             "secret": "vault:kvmount/data/cctui/workers#GITHUB_TOKEN_${IDENTITY}"},
            {"host": "chat.example.com", "shape": "bearer+cookie", "cookie_name": "sess",
             "secret": "env:CHAT_TOKEN", "cookie_secret": "k8s:chat-creds#cookie"},
            {"host": "internal.example.com", "shape": "basic", "username": "svc",
             "secret": "aws-sm:prod/internal#password"}
        ]"#;
        let rules = load_inject_config(json, "acme").unwrap();
        assert_eq!(rules.len(), 4);

        assert_eq!(rules[0].host, "api.github.com");
        assert!(matches!(rules[0].shape, AuthShape::Bearer));
        assert_eq!(
            rules[0].secret,
            Some(SecretRef::parse("vault:kvmount/data/cctui/workers#GITHUB_TOKEN_ACME").unwrap())
        );

        assert_eq!(rules[1].host, "github.com");
        assert!(
            matches!(&rules[1].shape, AuthShape::Basic { username } if username == "x-access-token")
        );

        assert!(
            matches!(&rules[2].shape, AuthShape::BearerCookie { cookie_name } if cookie_name == "sess")
        );
        assert_eq!(rules[2].service, "chat.example.com");
        assert_eq!(
            rules[2].cookie_secret,
            Some(SecretRef::parse("k8s:chat-creds#cookie").unwrap())
        );

        assert!(matches!(&rules[3].shape, AuthShape::Basic { username } if username == "svc"));
    }

    #[test]
    fn inject_config_parses_headers_shape() {
        let json = r#"[
            {"host": "api.datadoghq.com", "service": "datadog", "shape": "headers",
             "headers": {"DD-API-KEY": "env:DD_API_KEY_${IDENTITY}",
                         "DD-APPLICATION-KEY": "env:DD_APP_KEY"}}
        ]"#;
        let rules = load_inject_config(json, "acme").unwrap();
        assert_eq!(rules.len(), 1);
        let AuthShape::Headers { headers } = &rules[0].shape else {
            panic!("expected headers shape, got {:?}", rules[0].shape)
        };
        assert_eq!(
            headers,
            &vec![
                ("DD-API-KEY".to_owned(), SecretRef::parse("env:DD_API_KEY_ACME").unwrap()),
                ("DD-APPLICATION-KEY".to_owned(), SecretRef::parse("env:DD_APP_KEY").unwrap()),
            ]
        );
        assert_eq!(rules[0].secret.as_ref(), Some(&headers[0].1));
    }

    #[test]
    fn inject_config_rejects_malformed_headers_shape() {
        for json in [
            r#"[{"host": "h", "shape": "headers", "headers": {}}]"#,
            r#"[{"host": "h", "shape": "headers"}]"#,
            r#"[{"host": "h", "shape": "headers", "headers": {"Authorization": "env:X"}}]"#,
            r#"[{"host": "h", "shape": "headers", "headers": {"Bad Name": "env:X"}}]"#,
            r#"[{"host": "h", "shape": "headers", "secret": "env:Y", "headers": {"X-K": "env:X"}}]"#,
            r#"[{"host": "h", "shape": "bearer"}]"#,
        ] {
            assert!(load_inject_config(json, "acme").is_err(), "should reject: {json}");
        }
    }

    #[test]
    fn inject_config_parses_path_prefix_and_selects_by_longest_match() {
        let json = r#"[
            {"host": "github.com", "shape": "git", "path_prefix": "/Acme/context-packs",
             "secret": "env:PACK_TOKEN"},
            {"host": "github.com", "shape": "git",
             "secret": "env:GITHUB_TOKEN_${IDENTITY}"}
        ]"#;
        let rules = load_inject_config(json, "zephyr").unwrap();
        assert_eq!(rules[0].path_prefix.as_deref(), Some("/Acme/context-packs"));
        assert_eq!(rules[1].path_prefix, None);

        let pack = select_rule(&rules, "/Acme/context-packs/info/refs").unwrap();
        assert_eq!(pack.secret, Some(SecretRef::parse("env:PACK_TOKEN").unwrap()));
        let other = select_rule(&rules, "/Acme/work-repo/info/refs").unwrap();
        assert_eq!(other.secret, Some(SecretRef::parse("env:GITHUB_TOKEN_ZEPHYR").unwrap()));
        assert!(select_rule(&rules[..1], "/Other/repo").is_none());
    }

    #[test]
    fn path_prefix_scopes_on_a_segment_boundary() {
        let json = r#"[
            {"host": "github.com", "shape": "git", "path_prefix": "/org/pack",
             "secret": "env:PACK_TOKEN"},
            {"host": "github.com", "shape": "git", "path_prefix": "/org/slash/",
             "secret": "env:SLASH_TOKEN"}
        ]"#;
        let rules = load_inject_config(json, "zephyr").unwrap();
        let pack = Some(SecretRef::parse("env:PACK_TOKEN").unwrap());
        let slash = Some(SecretRef::parse("env:SLASH_TOKEN").unwrap());
        for path in ["/org/pack", "/org/pack/", "/org/pack/info/refs", "/org/pack/a%20b"] {
            assert_eq!(
                select_rule(&rules, path).map(|r| r.secret.clone()),
                Some(pack.clone()),
                "{path}"
            );
        }
        for path in ["/org/slash", "/org/slash/x"] {
            assert_eq!(
                select_rule(&rules, path).map(|r| r.secret.clone()),
                Some(slash.clone()),
                "{path}"
            );
        }
        for path in [
            "/org/pack-other/info/refs",
            "/org/packx",
            "/org/pack/../x/info/refs",
            "/org/pack/..;/x",
            "/org/pack/./info/refs",
            "/org/pack/%2e%2e/x",
            "/org/pack%2F..%2Fx",
            "/org/pack//x",
            "/org/pack/..\\x",
            "/org/pack/%252e%252e/x",
            "/org/slashy",
        ] {
            assert!(select_rule(&rules, path).is_none(), "{path} must not get a scoped token");
        }
    }

    #[test]
    fn ambiguous_path_falls_back_to_the_unscoped_rule() {
        let json = r#"[
            {"host": "github.com", "shape": "git", "path_prefix": "/org/pack",
             "secret": "env:PACK_TOKEN"},
            {"host": "github.com", "shape": "git", "secret": "env:GITHUB_TOKEN"}
        ]"#;
        let rules = load_inject_config(json, "zephyr").unwrap();
        let generic = Some(SecretRef::parse("env:GITHUB_TOKEN").unwrap());
        for path in ["/org/pack/../other", "/org/pack-other"] {
            assert_eq!(
                select_rule(&rules, path).map(|r| r.secret.clone()),
                Some(generic.clone()),
                "{path}"
            );
        }
    }

    #[test]
    fn inject_config_parses_sigv4_with_derived_and_explicit_region() {
        let json = r#"[
            {"host": "secretsmanager.ap-northeast-1.amazonaws.com", "shape": "sigv4",
             "secret": "env:AWS_SECRET_ACCESS_KEY", "key_id_secret": "env:AWS_ACCESS_KEY_ID"},
            {"host": "aws.example.internal", "shape": "sigv4", "region": "us-east-1",
             "aws_service": "sts", "secret": "env:SK", "key_id_secret": "env:AK"}
        ]"#;
        let rules = load_inject_config(json, "acme").unwrap();
        assert!(matches!(
            &rules[0].shape,
            AuthShape::SigV4 { region, service }
                if region == "ap-northeast-1" && service == "secretsmanager"
        ));
        assert_eq!(
            rules[0].key_id_secret,
            Some(SecretRef::parse("env:AWS_ACCESS_KEY_ID").unwrap())
        );
        assert!(matches!(
            &rules[1].shape,
            AuthShape::SigV4 { region, service } if region == "us-east-1" && service == "sts"
        ));
        assert!(!rules[0].signs_with_ambient_aws());
    }

    #[test]
    fn inject_config_parses_sigv4_ambient_without_the_static_pair() {
        let json = r#"[
            {"host": "secretsmanager.ap-northeast-1.amazonaws.com", "shape": "sigv4"}
        ]"#;
        let rules = load_inject_config(json, "acme").unwrap();
        assert!(matches!(
            &rules[0].shape,
            AuthShape::SigV4 { region, service }
                if region == "ap-northeast-1" && service == "secretsmanager"
        ));
        assert_eq!(rules[0].secret, None);
        assert_eq!(rules[0].key_id_secret, None);
        assert!(rules[0].signs_with_ambient_aws());
    }

    #[test]
    fn sigv4_signs_the_session_token_of_temporary_credentials() {
        let h = head(
            "POST / HTTP/1.1\nHost: secretsmanager.ap-northeast-1.amazonaws.com\nContent-Type: application/x-amz-json-1.1\nX-Amz-Target: secretsmanager.GetSecretValue\nX-Amz-Security-Token: agentsessiontoken\nContent-Length: 2\n\n",
        );
        let creds = AwsCredentials {
            key_id: "ASIAEXAMPLE".to_owned(),
            secret_key: "verysecret".to_owned(),
            session_token: Some("SESSIONTOKEN".to_owned()),
            expiry: None,
        };
        let out = sigv4_head(
            &h,
            "secretsmanager.ap-northeast-1.amazonaws.com",
            "ap-northeast-1",
            "secretsmanager",
            &creds,
            b"{}",
        )
        .unwrap();
        let out = as_text(&out);
        assert!(out.contains("authorization: AWS4-HMAC-SHA256 Credential=ASIAEXAMPLE/"), "{out}");
        assert!(out.contains("x-amz-security-token: SESSIONTOKEN\r\n"), "{out}");
        let signed_headers = out.split("SignedHeaders=").nth(1).unwrap().split(',').next().unwrap();
        assert!(signed_headers.contains("x-amz-security-token"), "{signed_headers}");
        assert!(!out.contains("agentsessiontoken"), "agent session token must be gone: {out}");
        assert_eq!(out.to_ascii_lowercase().matches("x-amz-security-token:").count(), 1);
    }

    #[test]
    fn derive_aws_host_forms() {
        assert_eq!(
            derive_aws_host("secretsmanager.ap-northeast-1.amazonaws.com"),
            Some(("secretsmanager".to_owned(), "ap-northeast-1".to_owned()))
        );
        assert_eq!(derive_aws_host("s3.amazonaws.com"), None);
        assert_eq!(derive_aws_host("example.com"), None);
    }

    #[test]
    fn sigv4_signs_body_and_strips_agent_artifacts() {
        let h = head(
            "POST / HTTP/1.1\nHost: secretsmanager.ap-northeast-1.amazonaws.com\nContent-Type: application/x-amz-json-1.1\nContent-Length: 27\nX-Amz-Target: secretsmanager.GetSecretValue\nAuthorization: AWS4-HMAC-SHA256 Credential=DUMMY/garbage\nX-Amz-Date: 19700101T000000Z\nX-Amz-Content-Sha256: garbage\nX-Amz-Security-Token: agentsessiontoken\nabcdeéf: multibyte-name\n\n",
        );
        let out = sigv4_head(
            &h,
            "secretsmanager.ap-northeast-1.amazonaws.com",
            "ap-northeast-1",
            "secretsmanager",
            &AwsCredentials::new("AKIDEXAMPLE", "verysecret"),
            br#"{"SecretId":"dev/example"}X"#,
        )
        .unwrap();
        let out = as_text(&out);
        assert!(out.starts_with("POST / HTTP/1.1\r\n"));
        assert!(out.contains("authorization: AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"), "{out}");
        assert!(out.contains("/ap-northeast-1/secretsmanager/aws4_request"), "{out}");
        assert!(out.contains("SignedHeaders="), "{out}");
        let signed_headers = out.split("SignedHeaders=").nth(1).unwrap().split(',').next().unwrap();
        assert!(signed_headers.contains("host"), "{signed_headers}");
        assert!(signed_headers.contains("x-amz-target"), "{signed_headers}");
        assert!(signed_headers.contains("x-amz-date"), "{signed_headers}");
        assert!(!signed_headers.contains("content-length"), "{signed_headers}");
        assert!(out.contains("X-Amz-Target: secretsmanager.GetSecretValue\r\n"), "{out}");
        assert!(out.contains("Content-Length: 27\r\n"), "{out}");
        assert!(!out.contains("DUMMY"), "agent auth must be gone: {out}");
        assert!(!out.contains("19700101"), "agent x-amz-date must be gone: {out}");
        assert!(!out.contains("garbage"), "{out}");
        assert!(!out.contains("agentsessiontoken"), "agent session token must be gone: {out}");
        assert!(!out.to_ascii_lowercase().contains("x-amz-security-token"), "{out}");
        assert!(out.contains("abcdeéf: multibyte-name\r\n"), "{out}");
        assert!(out.ends_with("\r\n\r\n"));
    }

    #[test]
    fn sigv4_signs_empty_body_and_query_target() {
        let h = head(
            "GET /?Action=GetCallerIdentity&Version=2011-06-15 HTTP/1.1\nHost: sts.us-east-1.amazonaws.com\n\n",
        );
        let out = sigv4_head(
            &h,
            "sts.us-east-1.amazonaws.com",
            "us-east-1",
            "sts",
            &AwsCredentials::new("AKIDEXAMPLE", "verysecret"),
            b"",
        )
        .unwrap();
        let out = as_text(&out);
        assert!(out.contains("authorization: AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"), "{out}");
        assert!(out.contains("/us-east-1/sts/aws4_request"), "{out}");
        assert!(out.contains("x-amz-date: "), "{out}");
    }

    #[test]
    fn inject_config_rejects_relative_path_prefix() {
        let json = r#"[{"host": "a.com", "path_prefix": "no-slash", "secret": "env:X"}]"#;
        assert!(load_inject_config(json, "acme").is_err());
    }

    #[test]
    fn request_path_strips_query() {
        assert_eq!(
            request_path(b"GET /a/b/info/refs?service=git-upload-pack HTTP/1.1\r\n\r\n").as_deref(),
            Some("/a/b/info/refs")
        );
        assert_eq!(request_path(b"POST /x HTTP/1.1\r\n\r\n").as_deref(), Some("/x"));
    }

    #[test]
    fn inject_config_rejects_bad_entries() {
        for (json, why) in [
            (r#"[{"host": "a.com", "secret": "bogus-ref"}]"#, "unknown ref scheme"),
            (r#"[{"host": "a.com", "shape": "hmac", "secret": "env:X"}]"#, "unknown shape"),
            (
                r#"[{"host": "a.com", "shape": "sigv4", "secret": "env:X",
                     "key_id_secret": "env:K"}]"#,
                "sigv4 underivable region/service",
            ),
            (
                r#"[{"host": "secretsmanager.ap-northeast-1.amazonaws.com", "shape": "sigv4",
                     "secret": "env:X"}]"#,
                "sigv4 missing key_id_secret",
            ),
            (
                r#"[{"host": "secretsmanager.ap-northeast-1.amazonaws.com", "shape": "sigv4",
                     "key_id_secret": "env:K"}]"#,
                "sigv4 missing secret",
            ),
            (
                r#"[{"host": "a.com", "shape": "cookie", "secret": "env:X"}]"#,
                "missing cookie_secret",
            ),
            (r#"[{"host": "", "secret": "env:X"}]"#, "empty host"),
            (
                r#"[{"host": "a.com", "secret": "env:CRED_${IDENTITY}"}]"#,
                "placeholder w/o identity",
            ),
            (r#"[{"host": "a.com", "secret": "env:X", "typo_field": 1}]"#, "unknown field"),
        ] {
            let identity = if why.contains("identity") { "" } else { "acme" };
            assert!(load_inject_config(json, identity).is_err(), "must reject: {why}");
        }
    }

    #[test]
    fn bearer_strips_agent_auth_and_substitutes() {
        let h = head(
            "GET /user HTTP/1.1\nHost: api.github.com\nAuthorization: Bearer GARBAGE\nAccept: */*\n\n",
        );
        let out = as_text(&rewrite_head(&h, &AuthShape::Bearer, "real-token", None));
        assert!(out.starts_with("GET /user HTTP/1.1\r\n"));
        assert!(out.contains("Host: api.github.com\r\n"));
        assert!(out.contains("Accept: */*\r\n"));
        assert!(out.contains("Authorization: Bearer real-token\r\n"));
        assert!(!out.contains("GARBAGE"), "agent auth must be gone: {out}");
        assert!(out.ends_with("\r\n\r\n"));
    }

    #[test]
    fn basic_rewrites_git_credentials() {
        let agent = base64::engine::general_purpose::STANDARD.encode("user:agentpat");
        let h = head(&format!(
            "POST /acme/repo.git/git-receive-pack HTTP/1.1\nHost: github.com\nAuthorization: Basic {agent}\n\n"
        ));
        let out = as_text(&rewrite_head(
            &h,
            &AuthShape::Basic { username: "x-access-token".to_owned() },
            "ghp_real",
            None,
        ));
        let expected = base64::engine::general_purpose::STANDARD.encode("x-access-token:ghp_real");
        assert!(out.contains(&format!("Authorization: Basic {expected}\r\n")), "{out}");
        assert!(!out.contains(&agent), "agent basic creds must be gone");
    }

    #[test]
    fn named_headers_strip_agent_copies_and_authorization_then_inject() {
        let h = head(
            "POST /api/v2/logs/events/search HTTP/1.1\nHost: api.datadoghq.com\ndd-api-key: cctui-placeholder\nDD-APPLICATION-KEY: cctui-placeholder\nAuthorization: Bearer junk\nContent-Type: application/json\nContent-Length: 2\n\n",
        );
        let out = as_text(&rewrite_head_named(
            &h,
            &[("DD-API-KEY", "real-api"), ("DD-APPLICATION-KEY", "real-app")],
        ));
        assert!(out.starts_with("POST /api/v2/logs/events/search HTTP/1.1\r\n"));
        assert!(out.contains("Content-Type: application/json\r\n"));
        assert!(out.contains("Content-Length: 2\r\n"));
        assert!(out.contains("DD-API-KEY: real-api\r\n"), "{out}");
        assert!(out.contains("DD-APPLICATION-KEY: real-app\r\n"), "{out}");
        assert!(!out.contains("cctui-placeholder"), "agent placeholders must be gone: {out}");
        assert!(!out.to_ascii_lowercase().contains("authorization"), "{out}");
        assert_eq!(out.matches("DD-API-KEY").count(), 1);
        assert!(out.ends_with("\r\n\r\n"));
    }

    #[test]
    fn bearer_cookie_injects_bearer_and_cookie_stripping_agent_cookie() {
        let h = head(
            "POST /api/conversations.list HTTP/1.1\nHost: slack.com\nCookie: b=1; d=agentcookie; lc=2\nAuthorization: Bearer xoxc-agent\n\n",
        );
        let shape = AuthShape::BearerCookie { cookie_name: "d".to_owned() };
        let out = as_text(&rewrite_head(&h, &shape, "xoxc-real", Some("xoxd-real")));
        assert!(out.contains("Authorization: Bearer xoxc-real\r\n"), "{out}");
        assert!(out.contains("Cookie: b=1; lc=2\r\n"), "non-d cookies kept: {out}");
        assert!(out.contains("Cookie: d=xoxd-real\r\n"), "real d cookie injected: {out}");
        assert!(!out.contains("agentcookie"));
        assert!(!out.contains("xoxc-agent"));
    }

    #[tokio::test]
    async fn relay_counted_never_consumes_past_the_body() {
        let (mut w, mut src) = tokio::io::duplex(4);
        tokio::spawn(async move {
            w.write_all(b"HELLOWORLD").await.unwrap();
        });
        let mut buf = HttpBuf::default();
        let mut dst = Vec::new();
        buf.relay_counted(&mut src, &mut dst, 5).await.unwrap();
        assert_eq!(dst, b"HELLO");

        let mut rest = vec![0u8; 5];
        src.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"WORLD", "bytes after the body must stay unconsumed");
    }

    fn gated_injector(gate: crate::gate::HumanGate) -> Injector {
        let backend = Box::new(MockBackend(Err(())));
        let secrets = Arc::new(SecretSource::new(backend, Duration::ZERO));
        let ca = Arc::new(PerPodCa::generate().unwrap());
        let gate = GatePolicy::new(crate::gate::Gate::Declared(gate), &[]);
        Injector::new(ca, secrets, InjectionPolicy::new(Vec::new()), None)
            .unwrap()
            .with_gate(Arc::new(gate))
    }

    fn receive_pack(branch: &str) -> (Vec<u8>, Vec<u8>) {
        let oid = "1".repeat(40);
        let command = format!("{} {oid} refs/heads/{branch}\0report-status\n", "0".repeat(40));
        let mut body = format!("{:04x}{command}0000", command.len() + 4).into_bytes();
        body.extend_from_slice(&[0x50; 4096]);
        let head = format!(
            "POST /o/r.git/git-receive-pack HTTP/1.1\r\nHost: github.com\r\n\
             Content-Length: {}\r\n\r\n",
            body.len()
        );
        (head.into_bytes(), body)
    }

    #[tokio::test]
    async fn gate_reviews_a_push_without_consuming_its_body() {
        let inj = gated_injector(crate::gate::HumanGate::DraftPrOnly);
        let (head, body) = receive_pack("feature/x");
        let (mut w, mut client) = tokio::io::duplex(64);
        let sent = body.clone();
        tokio::spawn(async move { w.write_all(&sent).await.unwrap() });
        let mut cbuf = HttpBuf::default();
        let refusal = review_request(&inj.gate, &mut client, "github.com", &head, &mut cbuf).await;
        assert_eq!(refusal.unwrap(), None);
        assert!(cbuf.buffered().len() < body.len(), "only the command list is buffered");
        let mut relayed = Vec::new();
        cbuf.relay_body(&mut client, &mut relayed, body_framing(&head, false)).await.unwrap();
        assert_eq!(relayed, body, "an allowed push is relayed byte for byte");
    }

    #[tokio::test]
    async fn gate_refuses_a_default_branch_push_before_dialing() {
        let inj = gated_injector(crate::gate::HumanGate::DraftPrOnly);
        let (head, body) = receive_pack("main");
        let (mut w, mut client) = tokio::io::duplex(64);
        tokio::spawn(async move {
            let _ = w.write_all(&body).await;
        });
        let mut cbuf = HttpBuf::default();
        let refusal = review_request(&inj.gate, &mut client, "github.com", &head, &mut cbuf).await;
        assert!(refusal.unwrap().is_some_and(|r| r.contains("`main`")));

        let no_push = gated_injector(crate::gate::HumanGate::NoPush);
        let mut empty = HttpBuf::default();
        let (_w, mut idle) = tokio::io::duplex(64);
        let refusal =
            review_request(&no_push.gate, &mut idle, "github.com", &head, &mut empty).await;
        assert!(refusal.unwrap().is_some(), "noPush refuses from the head alone");
    }

    #[tokio::test]
    async fn gate_refuses_a_push_addressed_to_another_host() {
        for gate in [crate::gate::HumanGate::NoPush, crate::gate::HumanGate::DraftPrOnly] {
            let inj = gated_injector(gate);
            let (head, body) = receive_pack("feature/x");
            let (mut w, mut client) = tokio::io::duplex(64);
            tokio::spawn(async move {
                let _ = w.write_all(&body).await;
            });
            let mut cbuf = HttpBuf::default();
            let refusal =
                review_request(&inj.gate, &mut client, "api.github.com", &head, &mut cbuf).await;
            assert!(refusal.unwrap().is_some_and(|r| r.contains("Host header")), "{gate:?}");
        }
    }

    #[tokio::test]
    async fn gate_refuses_a_body_too_large_to_review() {
        let inj = gated_injector(crate::gate::HumanGate::DraftPrOnly);
        let len = crate::gate::MAX_REVIEW_BYTES * 2;
        let head = format!(
            "POST /repos/o/r/pulls HTTP/1.1\r\nHost: api.github.com\r\n\
             Content-Length: {len}\r\n\r\n"
        );
        let (mut w, mut client) = tokio::io::duplex(8192);
        tokio::spawn(async move {
            let _ = w.write_all(&vec![b' '; len]).await;
        });
        let mut cbuf = HttpBuf::default();
        let refusal =
            review_request(&inj.gate, &mut client, "api.github.com", head.as_bytes(), &mut cbuf)
                .await;
        assert_eq!(refusal.unwrap().as_deref(), Some(UNREVIEWABLE_BODY));
    }

    #[tokio::test]
    async fn refused_request_gets_a_403_with_the_reason() {
        let mut out = Vec::new();
        refuse_request(&mut out, "human gate noPush refuses a git push").await.unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{text}");
        assert!(text.contains("Connection: close"), "{text}");
        let body = r#"{"message":"human gate noPush refuses a git push"}"#;
        assert!(text.ends_with(body), "{text}");
    }

    #[tokio::test]
    async fn relay_chunked_survives_coalesced_segments() {
        let (mut w, mut src) = tokio::io::duplex(7);
        tokio::spawn(async move {
            w.write_all(b"5\r\nHELLO\r\nA\r\nWORLDWORLD\r\n0\r\n\r\n").await.unwrap();
        });
        let mut buf = HttpBuf::default();
        let mut dst = Vec::new();
        buf.relay_chunked(&mut src, &mut dst).await.unwrap();
        assert_eq!(dst, b"5\r\nHELLO\r\nA\r\nWORLDWORLD\r\n0\r\n\r\n");
    }

    #[test]
    fn framing_detection() {
        assert_eq!(
            body_framing(b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\n", false),
            Framing::Length(5)
        );
        assert_eq!(
            body_framing(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n", false),
            Framing::Chunked
        );
        assert_eq!(body_framing(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n", false), Framing::None);
        assert_eq!(body_framing(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n", true), Framing::UntilClose);
        assert_eq!(
            response_framing(b"HTTP/1.1 204 No Content\r\n\r\n", Some("GET")),
            Framing::None
        );
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n";
        assert_eq!(response_framing(ok, Some("HEAD")), Framing::None);
        assert_eq!(response_framing(ok, Some("GET")), Framing::Length(10));
    }

    #[test]
    fn wants_close_detection() {
        assert!(wants_close(b"GET / HTTP/1.1\r\nConnection: close\r\n\r\n"));
        assert!(!wants_close(b"GET / HTTP/1.1\r\nConnection: keep-alive\r\n\r\n"));
        assert!(!wants_close(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"));
        assert!(wants_close(b"GET / HTTP/1.0\r\nHost: x\r\n\r\n"));
    }

    #[test]
    fn ca_generates_public_pem_and_key_never_leaks() {
        let ca = PerPodCa::generate().unwrap();
        assert!(ca.ca_pem().contains("BEGIN CERTIFICATE"));
        assert!(!ca.ca_pem().contains("PRIVATE KEY"), "CA PEM must not carry the key");
        assert!(!ca.ca_der().is_empty());
    }

    #[test]
    fn leaf_cert_generation_is_cached_and_distinct_per_host() {
        let ca = PerPodCa::generate().unwrap();
        let a = ca.leaf_for("api.github.com").unwrap();
        let b = ca.leaf_for("api.github.com").unwrap();
        assert!(Arc::ptr_eq(&a, &b), "same host must hit the cache");
        let c = ca.leaf_for("github.com").unwrap();
        assert!(!Arc::ptr_eq(&a, &c), "different host mints a distinct leaf");
    }

    // ---- End-to-end injection over real TLS ---------------------------------
    //
    // A successful handshake proves the minted leaf chains to the per-pod CA:
    // each rustls client trusts ONLY that CA, so a bad signature would fail the
    // handshake before any HTTP flows.

    struct Upstream {
        addr: std::net::SocketAddr,
        ca: Arc<PerPodCa>,
        requests: Arc<AtomicUsize>,
    }

    /// Minimal HTTPS upstream: rustls-terminated with a per-pod-CA leaf, echoes
    /// the received `Authorization` header value as the response body
    /// (`<auth>|<body>` when `echo_body`).
    async fn spawn_upstream() -> Upstream {
        spawn_upstream_with(false).await
    }

    async fn spawn_upstream_with(echo_body: bool) -> Upstream {
        spawn_upstream_answering(move |head, req_body| {
            let mut body = header_value(head, "authorization").unwrap_or_default().to_vec();
            if echo_body {
                body.push(b'|');
                body.extend_from_slice(req_body);
            }
            (200, body)
        })
        .await
    }

    async fn spawn_upstream_answering(
        answer: impl Fn(&[u8], &[u8]) -> (u16, Vec<u8>) + Send + Sync + 'static,
    ) -> Upstream {
        install_crypto();
        let ca = Arc::new(PerPodCa::generate().unwrap());
        let cfg = server_config(Arc::new(SniResolver(ca.clone()))).unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let rc = requests.clone();
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { return };
                let (acceptor, rc, answer) = (acceptor.clone(), rc.clone(), answer.clone());
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(sock).await else { return };
                    let mut buf = HttpBuf::default();
                    if let Ok(Some(reqhead)) = buf.read_head(&mut tls).await {
                        rc.fetch_add(1, Ordering::SeqCst);
                        let mut req_body = Vec::new();
                        let _ = buf
                            .relay_body(&mut tls, &mut req_body, body_framing(&reqhead, false))
                            .await;
                        let (status, body) = answer(&reqhead, &req_body);
                        let resp = format!(
                            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = tls.write_all(resp.as_bytes()).await;
                        let _ = tls.write_all(&body).await;
                        let _ = tls.flush().await;
                    }
                });
            }
        });
        Upstream { addr, ca, requests }
    }

    struct MockBackend(Result<&'static str, ()>);

    #[async_trait::async_trait]
    impl crate::secrets::RefResolver for MockBackend {
        async fn resolve(&self, r: &SecretRef) -> Result<crate::secrets::Credential, SecretError> {
            match self.0 {
                Ok(v) => Ok(crate::secrets::Credential::new(v.to_owned())),
                Err(()) => Err(SecretError::NotFound { what: r.to_string() }),
            }
        }
    }

    struct EchoRefBackend;

    #[async_trait::async_trait]
    impl crate::secrets::RefResolver for EchoRefBackend {
        async fn resolve(&self, r: &SecretRef) -> Result<crate::secrets::Credential, SecretError> {
            Ok(crate::secrets::Credential::new(r.to_string()))
        }
    }

    fn injector_for(
        up: &Upstream,
        backend: MockBackend,
        shape: AuthShape,
    ) -> (Injector, Arc<PerPodCa>) {
        let client_ca = Arc::new(PerPodCa::generate().unwrap());
        let secrets = Arc::new(SecretSource::new(Box::new(backend), Duration::from_mins(2)));
        let policy = InjectionPolicy::new(vec![InjectionRule {
            host: "localhost".to_owned(),
            path_prefix: None,
            service: "svc".to_owned(),
            key_id_secret: matches!(shape, AuthShape::SigV4 { .. })
                .then(|| test_ref("TEST_KEY_ID")),
            shape,
            secret: Some(test_ref("TEST_SECRET")),
            cookie_secret: None,
        }]);
        let mut inj = Injector::new(client_ca.clone(), secrets, policy, None).unwrap();
        // Trust the upstream's self-signed CA so the injector validates it.
        inj.connector = Injector::build_connector(vec![up.ca.ca_der().clone()]).unwrap();
        (inj, client_ca)
    }

    /// Drives one request through the injector and returns the response body
    /// (which the upstream sets to the Authorization header it received).
    async fn roundtrip(
        inj: Arc<Injector>,
        client_ca: &Arc<PerPodCa>,
        upstream_port: u16,
        agent_auth: &str,
    ) -> String {
        roundtrip_path(inj, client_ca, upstream_port, "/user", agent_auth).await
    }

    async fn roundtrip_path(
        inj: Arc<Injector>,
        client_ca: &Arc<PerPodCa>,
        upstream_port: u16,
        path: &str,
        agent_auth: &str,
    ) -> String {
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: {agent_auth}\r\nConnection: close\r\n\r\n"
        );
        roundtrip_raw(inj, client_ca, upstream_port, &req).await
    }

    async fn roundtrip_raw(
        inj: Arc<Injector>,
        client_ca: &Arc<PerPodCa>,
        upstream_port: u16,
        request: &str,
    ) -> String {
        let mut tls = connect_client(inj, client_ca, upstream_port).await;
        exchange(&mut tls, &mut HttpBuf::default(), request).await.1
    }

    /// A client TLS connection through a spawned injector to `upstream_port`.
    async fn connect_client(
        inj: Arc<Injector>,
        client_ca: &Arc<PerPodCa>,
        upstream_port: u16,
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        install_crypto();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let upstream = [SocketAddr::from(([127, 0, 0, 1], upstream_port))];
            inj.handle(sock, Vec::new(), "localhost", &upstream).await.unwrap();
        });

        let mut roots = RootCertStore::empty();
        roots.add(client_ca.ca_der().clone()).unwrap();
        let cfg = client_config(roots).unwrap();
        let connector = TlsConnector::from(Arc::new(cfg));
        let sock = TcpStream::connect(addr).await.unwrap();
        let name = ServerName::try_from("localhost").unwrap();
        connector.connect(name, sock).await.unwrap()
    }

    /// Sends `request` and reads one full response: `(head, body)`.
    async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
        tls: &mut S,
        buf: &mut HttpBuf,
        request: &str,
    ) -> (Vec<u8>, String) {
        tls.write_all(request.as_bytes()).await.unwrap();
        tls.flush().await.unwrap();
        let method = request.split(' ').next().unwrap_or("GET").to_owned();
        let resp = buf.read_head(tls).await.unwrap().expect("a response, never a bare EOF");
        let mut body = Vec::new();
        buf.relay_body(tls, &mut body, response_framing(&resp, Some(&method))).await.unwrap();
        (resp, String::from_utf8(body).unwrap())
    }

    /// An injector for a git host whose repositories answer `refs` to a ref
    /// listing asked with the injected credential, and `pushed` to a push.
    async fn forge(refs: (u16, &'static str)) -> (Upstream, Arc<Injector>, Arc<PerPodCa>) {
        let up = spawn_upstream_answering(move |head, _| {
            let auth = header_value(head, "authorization").unwrap_or_default();
            match request_path(head).as_deref() {
                Some("/o/r.git/info/refs") if auth.starts_with(b"Basic ") => {
                    (refs.0, refs.1.as_bytes().to_vec())
                }
                Some("/o/r.git/git-receive-pack") => (200, b"pushed".to_vec()),
                _ => (404, Vec::new()),
            }
        })
        .await;
        let shape = AuthShape::Basic { username: "x".to_owned() };
        let (inj, ca) = injector_for(&up, MockBackend(Ok("real")), shape);
        let rules = r#"{"gates":{"g":{"protectedBranches":["main"],"hosts":{
            "localhost":{"kind":"git","push":"unprotectedBranches"}}}}}"#;
        let book = crate::gate_rules::RuleBook::with_file(rules).unwrap();
        let gate = GatePolicy::from_rules(Some("g"), Some(&book), &[]);
        (up, Arc::new(inj.with_gate(Arc::new(gate))), ca)
    }

    async fn push(
        (up, inj, ca): &(Upstream, Arc<Injector>, Arc<PerPodCa>),
        branch: &str,
        old: char,
    ) -> String {
        let old = old.to_string().repeat(40);
        let command = format!("{old} {} refs/heads/{branch}\0report-status\n", "2".repeat(40));
        let body = format!("{:04x}{command}0000", command.len() + 4);
        let request = format!(
            "POST /o/r.git/git-receive-pack HTTP/1.1\r\nHost: localhost\r\n\
             Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        roundtrip_raw(inj.clone(), ca, up.addr.port(), &request).await
    }

    #[tokio::test]
    async fn a_push_to_the_real_default_branch_is_refused_and_asked_for_once() {
        let listing = "001e# service=git-upload-pack\n00000050x HEAD\0symref=HEAD:refs/heads/develop agent=git\n";
        let forge = forge((200, listing)).await;
        assert!(push(&forge, "main", '1').await.contains("protected branch `main`"));
        assert_eq!(forge.0.requests.load(Ordering::SeqCst), 0, "the list needs no lookup");
        assert!(push(&forge, "develop", '1').await.contains("default branch"));
        assert_eq!(push(&forge, "feature", '1').await, "pushed");
        assert_eq!(push(&forge, "feature", '1').await, "pushed");
        assert_eq!(forge.0.requests.load(Ordering::SeqCst), 3, "one lookup, two pushes");
    }

    #[tokio::test]
    async fn without_an_answer_only_a_new_branch_is_pushed() {
        let forge = forge((500, "")).await;
        assert!(push(&forge, "develop", '1').await.contains("could not be found out"));
        assert_eq!(push(&forge, "feature", '0').await, "pushed");
    }

    #[test]
    fn host_is_only_the_intercepted_host() {
        assert!(host_is_only(b"GET / HTTP/1.1\r\nHost: api.github.com\r\n\r\n", "api.github.com"));
        assert!(host_is_only(
            b"GET / HTTP/1.1\r\nhost: API.github.com:443\r\n\r\n",
            "api.github.com"
        ));
        assert!(host_is_only(b"GET / HTTP/1.1\r\nAccept: */*\r\n\r\n", "api.github.com"));
        assert!(!host_is_only(b"GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n", "api.github.com"));
        assert!(!host_is_only(
            b"GET / HTTP/1.1\r\nHost: api.github.com\r\nHost: evil.example\r\n\r\n",
            "api.github.com"
        ));
        assert!(!host_is_only(
            b"GET / HTTP/1.1\r\nHost: github.com.evil.example\r\n\r\n",
            "github.com"
        ));
    }

    #[tokio::test]
    async fn inner_host_must_be_the_intercepted_host() {
        let up = spawn_upstream().await;
        let (inj, ca) = injector_for(&up, MockBackend(Ok("REAL-TOKEN")), AuthShape::Bearer);
        let inj = Arc::new(inj);
        let mut tls = connect_client(inj.clone(), &ca, up.addr.port()).await;
        let fronted = "GET / HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer X\r\n\r\n";
        let (resp, _) = exchange(&mut tls, &mut HttpBuf::default(), fronted).await;
        assert!(resp.starts_with(b"HTTP/1.1 403"), "{}", String::from_utf8_lossy(&resp));
        assert_eq!(up.requests.load(Ordering::SeqCst), 0, "fronted request never sent");

        let ok = "GET / HTTP/1.1\r\nHost: LocalHost:443\r\nAuthorization: Bearer X\r\n\r\n";
        let mut tls = connect_client(inj, &ca, up.addr.port()).await;
        let (resp, _) = exchange(&mut tls, &mut HttpBuf::default(), ok).await;
        assert!(resp.starts_with(b"HTTP/1.1 200"), "{}", String::from_utf8_lossy(&resp));
    }

    #[tokio::test]
    async fn bearer_injection_strips_and_substitutes() {
        let up = spawn_upstream().await;
        let (inj, ca) = injector_for(&up, MockBackend(Ok("REAL-TOKEN")), AuthShape::Bearer);
        let got = roundtrip(Arc::new(inj), &ca, up.addr.port(), "Bearer AGENT-GARBAGE").await;
        assert_eq!(got, "Bearer REAL-TOKEN", "upstream must see the injected token");
    }

    #[tokio::test]
    async fn garbage_agent_auth_is_ignored_and_call_succeeds() {
        let up = spawn_upstream().await;
        let (inj, ca) = injector_for(&up, MockBackend(Ok("REAL-TOKEN")), AuthShape::Bearer);
        let got = roundtrip(Arc::new(inj), &ca, up.addr.port(), "!!not a real header!!").await;
        assert_eq!(got, "Bearer REAL-TOKEN");
        assert_eq!(up.requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn git_basic_injection_rewrites_to_x_access_token() {
        let up = spawn_upstream().await;
        let shape = AuthShape::Basic { username: "x-access-token".to_owned() };
        let (inj, ca) = injector_for(&up, MockBackend(Ok("ghs_token")), shape);
        let got = roundtrip(Arc::new(inj), &ca, up.addr.port(), "Basic AGENTCREDS").await;
        let expected = base64::engine::general_purpose::STANDARD.encode("x-access-token:ghs_token");
        assert_eq!(got, format!("Basic {expected}"));
    }

    #[tokio::test]
    async fn sigv4_e2e_signs_and_preserves_body() {
        let up = spawn_upstream_with(true).await;
        let shape = AuthShape::SigV4 {
            region: "ap-northeast-1".to_owned(),
            service: "secretsmanager".to_owned(),
        };
        let (inj, ca) = injector_for(&up, MockBackend(Ok("AKID")), shape);
        assert!(inj.ambient.is_none(), "static-key rules never build the ambient chain");
        let payload = r#"{"SecretId":"dev/example"}"#;
        let req = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-amz-json-1.1\r\nContent-Length: {}\r\nX-Amz-Target: secretsmanager.GetSecretValue\r\nAuthorization: AWS4-HMAC-SHA256 Credential=DUMMY/garbage\r\nX-Amz-Date: 19700101T000000Z\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let got = roundtrip_raw(Arc::new(inj), &ca, up.addr.port(), &req).await;
        let (auth, body) = got.split_once('|').expect("upstream echoes auth|body");
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKID/"), "{auth}");
        assert!(auth.contains("/ap-northeast-1/secretsmanager/aws4_request"), "{auth}");
        assert!(!auth.contains("DUMMY"), "agent auth must be gone: {auth}");
        assert_eq!(body, payload, "body must arrive byte-identical");
    }

    #[tokio::test]
    async fn sigv4_ambient_e2e_signs_with_the_session_token() {
        let up = spawn_upstream_with(true).await;
        let client_ca = Arc::new(PerPodCa::generate().unwrap());
        let secrets =
            Arc::new(SecretSource::new(Box::new(MockBackend(Err(()))), Duration::from_mins(2)));
        let policy = InjectionPolicy::new(vec![InjectionRule {
            host: "localhost".to_owned(),
            path_prefix: None,
            service: "svc".to_owned(),
            shape: AuthShape::SigV4 {
                region: "ap-northeast-1".to_owned(),
                service: "secretsmanager".to_owned(),
            },
            secret: None,
            cookie_secret: None,
            key_id_secret: None,
        }]);
        let mut inj = Injector::new(client_ca.clone(), secrets, policy, None).unwrap();
        assert!(inj.ambient.is_some());
        inj.connector = Injector::build_connector(vec![up.ca.ca_der().clone()]).unwrap();
        let creds = AwsCredentials {
            key_id: "ASIAAMBIENT".to_owned(),
            secret_key: "pod-secret".to_owned(),
            session_token: Some("pod-session-token".to_owned()),
            expiry: None,
        };
        inj.ambient = Some(Arc::new(AmbientAws::new(
            Box::new(crate::aws_creds::FixedSource(creds)),
            Arc::new(std::time::SystemTime::now),
        )));
        let payload = r#"{"SecretId":"dev/example"}"#;
        let req = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-amz-json-1.1\r\nContent-Length: {}\r\nX-Amz-Target: secretsmanager.GetSecretValue\r\nAuthorization: AWS4-HMAC-SHA256 Credential=DUMMY/garbage\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let got = roundtrip_raw(Arc::new(inj), &client_ca, up.addr.port(), &req).await;
        let (auth, body) = got.split_once('|').expect("upstream echoes auth|body");
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=ASIAAMBIENT/"), "{auth}");
        assert!(auth.contains("x-amz-security-token"), "token must be signed: {auth}");
        assert_eq!(body, payload);
    }

    #[tokio::test]
    async fn sigv4_oversized_body_forwards_agent_request_unchanged() {
        let up = spawn_upstream_with(true).await;
        let shape = AuthShape::SigV4 {
            region: "ap-northeast-1".to_owned(),
            service: "secretsmanager".to_owned(),
        };
        let (inj, ca) = injector_for(&up, MockBackend(Ok("AKID")), shape);
        let payload = "a".repeat(MAX_SIGV4_BODY + 1);
        let req = format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nAuthorization: Bearer AGENT-ORIGINAL\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let got = roundtrip_raw(Arc::new(inj), &ca, up.addr.port(), &req).await;
        let (auth, body) = got.split_once('|').expect("upstream echoes auth|body");
        assert_eq!(auth, "Bearer AGENT-ORIGINAL");
        assert_eq!(body.len(), payload.len());
    }

    #[tokio::test]
    async fn sigv4_chunked_body_forwards_agent_request_unchanged() {
        let up = spawn_upstream_with(true).await;
        let shape = AuthShape::SigV4 {
            region: "ap-northeast-1".to_owned(),
            service: "secretsmanager".to_owned(),
        };
        let (inj, ca) = injector_for(&up, MockBackend(Ok("AKID")), shape);
        let req = "POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nAuthorization: Bearer AGENT-ORIGINAL\r\nConnection: close\r\n\r\n5\r\nHELLO\r\n0\r\n\r\n";
        let got = roundtrip_raw(Arc::new(inj), &ca, up.addr.port(), req).await;
        let (auth, body) = got.split_once('|').expect("upstream echoes auth|body");
        assert_eq!(auth, "Bearer AGENT-ORIGINAL");
        assert!(body.contains("HELLO"), "{body}");
    }

    #[tokio::test]
    async fn not_found_forwards_agent_header_unchanged() {
        let up = spawn_upstream().await;
        let (inj, ca) = injector_for(&up, MockBackend(Err(())), AuthShape::Bearer);
        let got = roundtrip(Arc::new(inj), &ca, up.addr.port(), "Bearer AGENT-ORIGINAL").await;
        assert_eq!(got, "Bearer AGENT-ORIGINAL", "NotFound must forward the original header");
    }

    #[tokio::test]
    async fn path_scoped_rule_injects_its_own_secret_over_tls() {
        let up = spawn_upstream().await;
        let client_ca = Arc::new(PerPodCa::generate().unwrap());
        let secrets = Arc::new(SecretSource::new(Box::new(EchoRefBackend), Duration::from_mins(2)));
        let mk = |path_prefix: Option<&str>, var: &str| InjectionRule {
            host: "localhost".to_owned(),
            path_prefix: path_prefix.map(str::to_owned),
            service: "svc".to_owned(),
            shape: AuthShape::Bearer,
            secret: Some(test_ref(var)),
            cookie_secret: None,
            key_id_secret: None,
        };
        let policy =
            InjectionPolicy::new(vec![mk(Some("/pack"), "PACK_TOKEN"), mk(None, "GENERIC_TOKEN")]);
        let mut inj = Injector::new(client_ca.clone(), secrets, policy, None).unwrap();
        inj.connector = Injector::build_connector(vec![up.ca.ca_der().clone()]).unwrap();
        let inj = Arc::new(inj);

        let got =
            roundtrip_path(inj.clone(), &client_ca, up.addr.port(), "/pack/info/refs", "Bearer X")
                .await;
        assert_eq!(got, "Bearer env:PACK_TOKEN");
        let got = roundtrip_path(inj, &client_ca, up.addr.port(), "/other/repo", "Bearer X").await;
        assert_eq!(got, "Bearer env:GENERIC_TOKEN");
    }

    #[tokio::test]
    async fn should_inject_only_for_configured_hosts() {
        let up = spawn_upstream().await;
        let (inj, _ca) = injector_for(&up, MockBackend(Ok("t")), AuthShape::Bearer);
        assert!(inj.should_inject("localhost"));
        assert!(inj.should_inject("LOCALHOST"));
        // A non-injection host is never terminated — transparent.rs splices it
        // through byte-for-byte (covered by the transparent splice tests).
        assert!(!inj.should_inject("example.com"));
    }

    // ---- Upstream keep-alive loss --------------------------------------------

    struct ScriptedUpstream {
        up: Upstream,
        conns: Arc<AtomicUsize>,
        closed: Arc<tokio::sync::Notify>,
    }

    /// HTTPS upstream whose connection `i` answers `plan(i).0` keep-alive
    /// requests with `conn<i>|<body>`, then, if `plan(i).1`, reads one more
    /// request in full and closes without answering it.
    async fn spawn_scripted_upstream(plan: fn(usize) -> (usize, bool)) -> ScriptedUpstream {
        install_crypto();
        let ca = Arc::new(PerPodCa::generate().unwrap());
        let cfg = server_config(Arc::new(SniResolver(ca.clone()))).unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(cfg));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let conns = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(tokio::sync::Notify::new());
        let (rc, cc, closed_tx) = (requests.clone(), conns.clone(), closed.clone());
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { return };
                let idx = cc.fetch_add(1, Ordering::SeqCst);
                let (acceptor, rc, closed_tx) = (acceptor.clone(), rc.clone(), closed_tx.clone());
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(sock).await else { return };
                    scripted_conn(&mut tls, idx, plan(idx), &rc).await;
                    let _ = tls.shutdown().await;
                    drop(tls);
                    closed_tx.notify_one();
                });
            }
        });
        ScriptedUpstream { up: Upstream { addr, ca, requests }, conns, closed }
    }

    async fn scripted_conn<S: AsyncRead + AsyncWrite + Unpin>(
        tls: &mut S,
        idx: usize,
        (answers, swallow_next): (usize, bool),
        requests: &AtomicUsize,
    ) {
        let mut buf = HttpBuf::default();
        for _ in 0..answers {
            let Ok(Some(req)) = buf.read_head(tls).await else { return };
            requests.fetch_add(1, Ordering::SeqCst);
            let mut body = format!("conn{idx}|").into_bytes();
            if buf.relay_body(tls, &mut body, body_framing(&req, false)).await.is_err() {
                return;
            }
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            if tls.write_all(resp.as_bytes()).await.is_err()
                || tls.write_all(&body).await.is_err()
                || tls.flush().await.is_err()
            {
                return;
            }
        }
        if swallow_next && let Ok(Some(req)) = buf.read_head(tls).await {
            requests.fetch_add(1, Ordering::SeqCst);
            let _ = buf.relay_body(tls, &mut Vec::new(), body_framing(&req, false)).await;
        }
    }

    const SERVE_ALL: (usize, bool) = (usize::MAX, false);

    fn post(body: &str) -> String {
        format!(
            "POST /repos/acme/repo/issues/1/comments HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer X\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn inject_post_after_upstream_closed_idle_keepalive_succeeds_on_same_client_conn() {
        let up = spawn_scripted_upstream(|i| if i == 0 { (1, false) } else { SERVE_ALL }).await;
        let (inj, ca) = injector_for(&up.up, MockBackend(Ok("T")), AuthShape::Bearer);
        let mut tls = connect_client(Arc::new(inj), &ca, up.up.addr.port()).await;
        let mut buf = HttpBuf::default();

        let (head, body) = exchange(&mut tls, &mut buf, &post("one")).await;
        assert_eq!(response_status(&head), Some(200));
        assert_eq!(body, "conn0|one");

        up.closed.notified().await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        let (head, body) = exchange(&mut tls, &mut buf, &post("two")).await;
        assert_eq!(response_status(&head), Some(200), "{}", as_text(&head));
        assert_eq!(body, "conn1|two");
        assert_eq!(up.conns.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn inject_reused_upstream_dropping_post_before_response_is_replayed_once() {
        let up = spawn_scripted_upstream(|i| if i == 0 { (1, true) } else { SERVE_ALL }).await;
        let (inj, ca) = injector_for(&up.up, MockBackend(Ok("T")), AuthShape::Bearer);
        let mut tls = connect_client(Arc::new(inj), &ca, up.up.addr.port()).await;
        let mut buf = HttpBuf::default();

        let (_, body) = exchange(&mut tls, &mut buf, &post("one")).await;
        assert_eq!(body, "conn0|one");
        let (head, body) = exchange(&mut tls, &mut buf, &post(r#"{"body":"card"}"#)).await;
        assert_eq!(response_status(&head), Some(200), "{}", as_text(&head));
        assert_eq!(body, r#"conn1|{"body":"card"}"#, "the replay must carry the same body");
        assert_eq!(up.conns.load(Ordering::SeqCst), 2);
        assert_eq!(up.up.requests.load(Ordering::SeqCst), 3, "one swallowed, one replayed");

        let (_, body) = exchange(&mut tls, &mut buf, &post("three")).await;
        assert_eq!(body, "conn1|three", "the replayed connection is kept alive");
    }

    #[tokio::test]
    async fn inject_post_too_large_to_replay_gets_502_with_connection_close() {
        let up = spawn_scripted_upstream(|_| (1, true)).await;
        let (inj, ca) = injector_for(&up.up, MockBackend(Ok("T")), AuthShape::Bearer);
        let mut tls = connect_client(Arc::new(inj), &ca, up.up.addr.port()).await;
        let mut buf = HttpBuf::default();

        let (_, body) = exchange(&mut tls, &mut buf, &post("one")).await;
        assert_eq!(body, "conn0|one");
        let big = post(&"a".repeat(MAX_REPLAY_BYTES + 1));
        let (head, _) = exchange(&mut tls, &mut buf, &big).await;
        assert_eq!(response_status(&head), Some(502), "{}", as_text(&head));
        assert!(wants_close(&head), "{}", as_text(&head));
        assert_eq!(up.conns.load(Ordering::SeqCst), 1, "unreplayable requests are not redialled");
    }

    #[tokio::test]
    async fn inject_fresh_upstream_closing_before_response_answers_502() {
        let up = spawn_scripted_upstream(|_| (0, true)).await;
        let (inj, ca) = injector_for(&up.up, MockBackend(Ok("T")), AuthShape::Bearer);
        let mut tls = connect_client(Arc::new(inj), &ca, up.up.addr.port()).await;
        let (head, _) = exchange(&mut tls, &mut HttpBuf::default(), &post("one")).await;
        assert_eq!(response_status(&head), Some(502), "{}", as_text(&head));
        assert!(wants_close(&head));
        assert_eq!(up.conns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_interim_response_is_not_the_answer() {
        let created = "HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\n";
        for (before, answer) in [
            ("", created),
            ("HTTP/1.1 100 Continue\r\n\r\n", created),
            ("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\n\r\n", created),
            ("", "HTTP/1.1 101 Switching Protocols\r\n\r\n"),
        ] {
            let (stream, mut upstream) = tokio::io::duplex(1024);
            upstream.write_all(format!("{before}{answer}ok").as_bytes()).await.unwrap();
            let mut conn = UpstreamConn::fresh(stream);
            let ResponseHead::Head(head) = conn.read_response_head("up").await else {
                panic!("no answer after {before:?}");
            };
            assert_eq!(as_text(&head), answer);
            assert_eq!(conn.ubuf.buffered(), b"ok", "the body stays for the relay");
        }

        let (stream, mut upstream) = tokio::io::duplex(1024);
        upstream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.unwrap();
        drop(upstream);
        let mut conn = UpstreamConn::fresh(stream);
        assert!(matches!(conn.read_response_head("up").await, ResponseHead::Broken));
    }

    #[tokio::test]
    async fn inject_unreachable_upstream_answers_502() {
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let up = spawn_upstream().await;
        let (inj, ca) = injector_for(&up, MockBackend(Ok("T")), AuthShape::Bearer);
        let mut tls = connect_client(Arc::new(inj), &ca, port).await;
        let (head, _) = exchange(&mut tls, &mut HttpBuf::default(), &post("one")).await;
        assert_eq!(response_status(&head), Some(502), "{}", as_text(&head));
    }

    #[tokio::test]
    async fn replay_tee_records_after_upstream_failure_and_caps_the_copy() {
        struct Broken;
        impl AsyncWrite for Broken {
            fn poll_write(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &[u8],
            ) -> Poll<std::io::Result<usize>> {
                Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
                Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
            }
            fn poll_shutdown(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<std::io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        let mut broken = Broken;
        let mut tee = ReplayTee::new(&mut broken);
        tee.write_all(b"POST / HTTP/1.1\r\n\r\n").await.unwrap();
        tee.flush().await.unwrap();
        let sent = tee.into_sent();
        assert!(sent.upstream_failed);
        assert_eq!(sent.replay.as_deref(), Some(&b"POST / HTTP/1.1\r\n\r\n"[..]));

        let mut sink = Vec::new();
        let mut tee = ReplayTee::new(&mut sink);
        tee.write_all(&vec![b'a'; MAX_REPLAY_BYTES + 1]).await.unwrap();
        let sent = tee.into_sent();
        assert!(!sent.upstream_failed);
        assert!(sent.replay.is_none());
        assert_eq!(sink.len(), MAX_REPLAY_BYTES + 1, "the upstream still gets every byte");
    }
}
