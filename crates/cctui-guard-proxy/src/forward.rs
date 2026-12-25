//! Forward-proxy mode (new capability): a standard HTTP proxy for environments
//! where transparent capture isn't possible (rootless Docker, Apple container,
//! gVisor). The worker exports `HTTP_PROXY`/`HTTPS_PROXY` pointing here instead
//! of installing iptables rules.
//!
//! - `CONNECT host:port` → policy check → `200`, then a tunnel whose first
//!   client flight must name the same host: TLS SNI, or the `Host` of a single
//!   plain HTTP request.
//! - absolute-URI request (`GET http://host/…`) → policy check → relay of that
//!   one request.
//!
//! Same policy evaluation as transparent mode, on the requested host:port.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::auth::{GuardAuth, strip_proxy_authorization};
use crate::denylist::host_is_denied;
use crate::gate::GatePolicy;
use crate::inject::Injector;
use crate::peek::read_sni;
use crate::policy::PolicyManager;
use crate::private_allow::PrivateAllow;

pub mod http1;

/// What every connection of the listener needs.
#[derive(Clone)]
struct Shared {
    policy: Arc<PolicyManager>,
    injection: Option<Arc<Injector>>,
    private: Arc<PrivateAllow>,
    gate: Arc<GatePolicy>,
    auth: Arc<GuardAuth>,
}

pub struct ForwardListener {
    listener: TcpListener,
    shared: Shared,
}

impl ForwardListener {
    pub async fn bind(
        addr: &str,
        policy: Arc<PolicyManager>,
        injection: Option<Arc<Injector>>,
        private: Arc<PrivateAllow>,
    ) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        let shared = Shared {
            policy,
            injection,
            private,
            gate: Arc::new(GatePolicy::default()),
            auth: Arc::new(GuardAuth::default()),
        };
        Ok(Self { listener, shared })
    }

    #[must_use]
    pub fn with_auth(mut self, auth: Arc<GuardAuth>) -> Self {
        self.shared.auth = auth;
        self
    }

    #[must_use]
    pub fn with_gate(mut self, gate: Arc<GatePolicy>) -> Self {
        self.shared.gate = gate;
        self
    }

    #[cfg(test)]
    pub async fn serve(self) -> anyhow::Result<()> {
        self.serve_until(std::future::pending(), Duration::ZERO).await
    }

    pub async fn serve_until(
        self,
        shutdown: impl std::future::Future<Output = ()>,
        drain: Duration,
    ) -> anyhow::Result<()> {
        let Self { listener, shared } = self;
        crate::shutdown::serve_until(listener, shutdown, drain, move |stream| {
            let shared = shared.clone();
            async move {
                if let Err(e) = handle_connection(stream, shared).await {
                    tracing::debug!("forward connection ended: {e}");
                }
            }
        })
        .await?;
        Ok(())
    }
}

/// A parsed proxy request: just enough of the request line + headers to make a
/// policy decision and relay.
struct Request {
    method: String,
    target: String,
    /// The full received bytes (request line + headers + any pipelined body
    /// that arrived in the same read), so plain-HTTP relay can replay them.
    raw: Vec<u8>,
}

/// Reads bytes until the end of the HTTP header block (`\r\n\r\n`), then parses
/// the request line. Caps the header size to avoid unbounded buffering.
async fn read_request(conn: &mut TcpStream) -> anyhow::Result<Option<Request>> {
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        let n = conn.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None); // client closed before sending a full request
        }
        raw.extend_from_slice(&chunk[..n]);
        if find_header_end(&raw).is_some() {
            break;
        }
        if raw.len() > 64 * 1024 {
            anyhow::bail!("request header too large");
        }
    }

    let text = String::from_utf8_lossy(&raw);
    let request_line = text.lines().next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    if method.is_empty() || target.is_empty() {
        anyhow::bail!("malformed request line");
    }

    Ok(Some(Request { method, target, raw }))
}

fn find_header_end(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn handle_connection(mut conn: TcpStream, shared: Shared) -> anyhow::Result<()> {
    let Shared { policy, injection, private, gate, auth } = shared;
    let Some(mut req) = read_request(&mut conn).await? else {
        return Ok(());
    };
    if !auth.proxy_ok(&req.raw) {
        tracing::warn!("DENY {} {}: no valid proxy token", req.method, req.target);
        conn.write_all(
            b"HTTP/1.1 407 Proxy Authentication Required\r\n\
              Proxy-Authenticate: Basic realm=\"cctui-guard\"\r\n\
              Content-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await?;
        return Ok(());
    }
    req.raw = strip_proxy_authorization(&req.raw);

    if req.method.eq_ignore_ascii_case("CONNECT") {
        handle_connect(conn, &req.target, &policy, injection.as_deref(), &private, &gate).await
    } else {
        handle_http(conn, &req, &policy, &private, &gate).await
    }
}

/// Answer with a bare status and tell the client the connection closes.
async fn respond(conn: &mut TcpStream, status: &str) -> anyhow::Result<()> {
    let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    conn.write_all(answer.as_bytes()).await?;
    Ok(())
}

/// `CONNECT host:port` — the target is already a host:port authority.
// Linear deny/allow + dial + splice flow; the complexity is the per-step HTTP
// error responses, not nesting. Splitting would scatter
// the security-critical allow/deny control flow across helpers.
#[allow(clippy::cognitive_complexity)]
async fn handle_connect(
    mut conn: TcpStream,
    target: &str,
    policy: &PolicyManager,
    injection: Option<&Injector>,
    private: &PrivateAllow,
    gate: &GatePolicy,
) -> anyhow::Result<()> {
    let host_port = normalize_authority(target, 443);
    let (host, port) = split_host_port(&host_port, 443);

    let intercepted = injection.is_some_and(|i| i.should_inject(&host));
    if let Some(reason) = gate.refuse_connection(&host, intercepted) {
        tracing::warn!("DENY (human gate) CONNECT {host_port}: {reason}");
        policy.record(&host_port, false, &reason);
        return respond(&mut conn, "403 Forbidden").await;
    }

    if host_is_denied(&host, private.exempts(&host, port)) {
        tracing::warn!("DENY (builtin) CONNECT {host_port}");
        policy.record(&host_port, false, "builtin denylist");
        return respond(&mut conn, "403 Forbidden").await;
    }

    if !policy.is_allowed(&host_port) {
        tracing::info!("DENY CONNECT {host_port}");
        policy.record(&host_port, false, "not in allow-list");
        return respond(&mut conn, "403 Forbidden").await;
    }
    tracing::info!("ALLOW CONNECT {host_port}");
    policy.record(&host_port, true, "");

    let Ok(addrs) = private.resolve(&host, port, None).await else {
        tracing::warn!("CONNECT resolve {host_port} denied/failed");
        policy.record(&host_port, false, "resolve/denylist");
        return respond(&mut conn, "502 Bad Gateway").await;
    };

    if let Some(injector) = injection
        && injector.should_inject(&host)
    {
        tracing::info!("INJECT CONNECT {host}:{port}");
        conn.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        return Box::pin(injector.handle(conn, Vec::new(), &host, &addrs)).await;
    }

    let Ok(Ok(mut upstream)) =
        tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(addrs.as_slice())).await
    else {
        tracing::warn!("CONNECT dial {host_port} failed");
        return respond(&mut conn, "502 Bad Gateway").await;
    };

    conn.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    let first = match first_flight(&mut conn, &mut upstream, FLIGHT_WAIT).await? {
        FirstFlight::Bytes(first) => first,
        FirstFlight::Stalled => {
            refuse_tunnel(policy, &host_port, "first request line never completed");
            return Ok(());
        }
        FirstFlight::ServerClosed => return Ok(()),
    };
    match check_flight(&first, &host) {
        Flight::Splice => {
            upstream.write_all(&first).await?;
            tokio::io::copy_bidirectional(&mut conn, &mut upstream).await?;
        }
        Flight::Http => {
            let raw = http1::read_head(&mut conn, first).await?;
            match http1::prepare(&raw, &host, Some(port)) {
                Ok(req) => http1::relay_one(&mut conn, &mut upstream, &req, &raw).await?,
                Err(reason) => refuse_tunnel(policy, &host_port, &reason.to_string()),
            }
        }
        Flight::Refuse(reason) => refuse_tunnel(policy, &host_port, &reason),
    }
    Ok(())
}

fn refuse_tunnel(policy: &PolicyManager, host_port: &str, reason: &str) {
    tracing::warn!("DENY CONNECT {host_port} tunnel: {reason}");
    policy.record(host_port, false, reason);
}

#[derive(Debug, PartialEq, Eq)]
enum Flight {
    Splice,
    Http,
    Refuse(String),
}

const MAX_FLIGHT: usize = 5 + 16 * 1024 + 256;

enum FirstFlight {
    Bytes(Vec<u8>),
    Stalled,
    ServerClosed,
}

const FLIGHT_WAIT: Duration = Duration::from_secs(10);

/// Reads the client's first bytes through the tunnel while relaying anything
/// the server sends first. A silent client is waited on indefinitely, but once
/// it has started, a flight left incomplete for `wait` is `Stalled`: splicing
/// it would let the rest of the request through unchecked.
async fn first_flight(
    conn: &mut TcpStream,
    upstream: &mut TcpStream,
    wait: Duration,
) -> anyhow::Result<FirstFlight> {
    let (mut cr, mut cw) = conn.split();
    let (mut ur, _) = upstream.split();
    let peek = async {
        let mut buf = Vec::with_capacity(2048);
        let mut chunk = [0u8; 4096];
        let mut deadline = None;
        while !flight_complete(&buf) {
            let read = cr.read(&mut chunk);
            let n = match deadline {
                None => read.await?,
                Some(at) => match tokio::time::timeout_at(at, read).await {
                    Ok(r) => r?,
                    Err(_) => return Ok(FirstFlight::Stalled),
                },
            };
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if deadline.is_none() && !skip_blank_lines(&buf).is_empty() {
                deadline = Some(tokio::time::Instant::now() + wait);
            }
        }
        std::io::Result::Ok(FirstFlight::Bytes(buf))
    };
    tokio::pin!(peek);
    let mut server = [0u8; 4096];
    loop {
        tokio::select! {
            r = &mut peek => return Ok(r?),
            r = ur.read(&mut server) => {
                let n = r?;
                if n == 0 {
                    return Ok(FirstFlight::ServerClosed);
                }
                cw.write_all(&server[..n]).await?;
            }
        }
    }
}

fn skip_blank_lines(buf: &[u8]) -> &[u8] {
    let start = buf.iter().position(|b| !matches!(b, b'\r' | b'\n')).unwrap_or(buf.len());
    &buf[start..]
}

pub fn flight_complete(buf: &[u8]) -> bool {
    let s = skip_blank_lines(buf);
    if buf.len() >= MAX_FLIGHT {
        return true;
    }
    match s.first() {
        None => false,
        Some(0x16) => s.len() >= 5 && s.len() >= 5 + usize::from(u16::from_be_bytes([s[3], s[4]])),
        Some(&b) if http1::is_tchar(b) => s.iter().any(|&b| b == b'\n' || is_control(b)),
        Some(_) => true,
    }
}

/// A byte no HTTP request line can hold.
const fn is_control(b: u8) -> bool {
    (b < 0x20 && b != b'\t' && b != b'\r') || b == 0x7f
}

/// A TLS `ClientHello` must carry the CONNECT host as SNI (an IP-literal CONNECT
/// may omit it); a plain HTTP request is relayed alone and bound to the host.
fn check_flight(first: &[u8], host: &str) -> Flight {
    let s = skip_blank_lines(first);
    if s.first() == Some(&0x16) {
        return match read_sni(s) {
            Some(Some(sni)) if http1::same_host(&sni, host) => Flight::Splice,
            Some(Some(sni)) => Flight::Refuse(format!("TLS SNI {sni:?} is not the CONNECT host")),
            Some(None) if host.parse::<std::net::IpAddr>().is_ok() => Flight::Splice,
            _ => Flight::Refuse("TLS ClientHello without a matching SNI".to_owned()),
        };
    }
    let line_end = s.iter().position(|&b| b == b'\n').unwrap_or(s.len());
    let line = String::from_utf8_lossy(&s[..line_end]);
    let looks_http = line
        .split_whitespace()
        .last()
        .is_some_and(|v| v.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("http/")));
    if looks_http { Flight::Http } else { Flight::Splice }
}

/// Splits a `host:port` authority into host and port, defaulting the port and
/// handling bracketed IPv6 literals.
fn split_host_port(host_port: &str, default_port: u16) -> (String, u16) {
    if let Some(rest) = host_port.strip_prefix('[') {
        if let Some(idx) = rest.find("]:") {
            let port = rest[idx + 2..].parse().unwrap_or(default_port);
            return (rest[..idx].to_owned(), port);
        }
        return (rest.trim_end_matches(']').to_owned(), default_port);
    }
    host_port.rsplit_once(':').map_or_else(
        || (host_port.to_owned(), default_port),
        |(h, p)| (h.to_owned(), p.parse().unwrap_or(default_port)),
    )
}

/// Plain HTTP with an absolute-URI request target (`GET http://host/path …`).
// Linear parse/deny/allow + dial + splice flow; complexity is the per-step HTTP
// error responses, not nesting. Splitting would scatter the allow/deny control flow.
#[allow(clippy::cognitive_complexity)]
async fn handle_http(
    mut conn: TcpStream,
    req: &Request,
    policy: &PolicyManager,
    private: &PrivateAllow,
    gate: &GatePolicy,
) -> anyhow::Result<()> {
    let Some((host_port, _path)) = split_absolute_uri(&req.target) else {
        tracing::info!("DENY HTTP (non-absolute target {})", req.target);
        return respond(&mut conn, "400 Bad Request").await;
    };

    let (host, port) = split_host_port(&host_port, 80);
    if let Some(reason) = gate.refuse_connection(&host, false) {
        tracing::warn!("DENY (human gate) HTTP {} {}: {reason}", req.method, req.target);
        policy.record(&host_port, false, &reason);
        return respond(&mut conn, "403 Forbidden").await;
    }
    if host_is_denied(&host, private.exempts(&host, port)) {
        tracing::warn!("DENY (builtin) HTTP {} {}", req.method, req.target);
        policy.record(&host_port, false, "builtin denylist");
        return respond(&mut conn, "403 Forbidden").await;
    }

    let prepared = match http1::prepare(&req.raw, &host, Some(port)) {
        Ok(p) => p,
        Err(reason) => {
            tracing::warn!("DENY HTTP {} {}: {reason}", req.method, req.target);
            policy.record(&host_port, false, &reason.to_string());
            return respond(&mut conn, "400 Bad Request").await;
        }
    };
    let prepared = &prepared;

    if !policy.is_allowed(&host_port) {
        tracing::info!("DENY HTTP {} {}", req.method, req.target);
        policy.record(&host_port, false, "not in allow-list");
        return respond(&mut conn, "403 Forbidden").await;
    }
    tracing::info!("ALLOW HTTP {} {}", req.method, req.target);
    policy.record(&host_port, true, "");

    let Ok(addrs) = private.resolve(&host, port, None).await else {
        tracing::warn!("HTTP resolve {host_port} denied/failed");
        policy.record(&host_port, false, "resolve/denylist");
        return respond(&mut conn, "502 Bad Gateway").await;
    };
    let Ok(Ok(mut upstream)) =
        tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(addrs.as_slice())).await
    else {
        tracing::warn!("HTTP dial {host_port} failed");
        return respond(&mut conn, "502 Bad Gateway").await;
    };

    http1::relay_one(&mut conn, &mut upstream, prepared, &req.raw).await
}

/// Ensures an authority carries a port, defaulting when absent. Leaves bracketed
/// IPv6 literals (`[::1]:443`) intact.
fn normalize_authority(authority: &str, default_port: u16) -> String {
    if authority.starts_with('[') {
        if authority.contains("]:") {
            return authority.to_string();
        }
        return format!("{authority}:{default_port}");
    }
    if authority.contains(':') {
        return authority.to_string();
    }
    format!("{authority}:{default_port}")
}

/// Splits an absolute-URI request target into (`host:port`, path). Only `http`
/// is handled in plain mode (TLS goes through CONNECT). Returns `None` if the
/// target isn't an `http://` absolute URI.
fn split_absolute_uri(target: &str) -> Option<(String, String)> {
    let rest = target.strip_prefix("http://")?;
    let (authority, path) =
        rest.split_once('/').map_or_else(|| (rest, "/".to_string()), |(a, p)| (a, format!("/{p}")));
    Some((normalize_authority(authority, 80), path))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn write_policy(json: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
        (dir, path)
    }

    async fn start_forward(policy_json: &str) -> std::net::SocketAddr {
        start_forward_inner(policy_json, PrivateAllow::for_tests(true, "")).await
    }

    async fn start_forward_inner(policy_json: &str, private: PrivateAllow) -> std::net::SocketAddr {
        start_forward_gated(policy_json, private, GatePolicy::default()).await
    }

    async fn start_forward_gated(
        policy_json: &str,
        private: PrivateAllow,
        gate: GatePolicy,
    ) -> std::net::SocketAddr {
        let (dir, path) = write_policy(policy_json);
        // Keep the tempdir alive for the process lifetime of the test.
        std::mem::forget(dir);
        let policy = Arc::new(PolicyManager::new(&path));
        policy.load().unwrap();
        let listener = ForwardListener::bind("127.0.0.1:0", policy, None, Arc::new(private))
            .await
            .unwrap()
            .with_gate(Arc::new(gate));
        let addr = listener.listener.local_addr().unwrap();
        tokio::spawn(async move { listener.serve().await });
        addr
    }

    /// Spins up a one-shot TCP echo server and returns its address.
    async fn start_echo() -> std::net::SocketAddr {
        let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = ln.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = ln.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    loop {
                        match s.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if s.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });
        addr
    }

    const PROXY_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    async fn start_forward_with_token(policy_json: &str) -> std::net::SocketAddr {
        let (dir, path) = write_policy(policy_json);
        std::mem::forget(dir);
        let policy = Arc::new(PolicyManager::new(&path));
        policy.load().unwrap();
        let private = Arc::new(PrivateAllow::for_tests(true, ""));
        let listener = ForwardListener::bind("127.0.0.1:0", policy, None, private)
            .await
            .unwrap()
            .with_auth(Arc::new(GuardAuth::with_tokens(Some(PROXY_TOKEN), None)));
        let addr = listener.listener.local_addr().unwrap();
        tokio::spawn(async move { listener.serve().await });
        addr
    }

    fn proxy_basic(token: &str) -> String {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("cctui:{token}"));
        format!("Proxy-Authorization: Basic {encoded}\r\n")
    }

    #[tokio::test]
    async fn a_guard_pod_requires_the_dispatch_proxy_token() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward_with_token(&policy_json).await;
        let wrong = "0123456789abcdef0123456789abcdee";
        for auth in [String::new(), proxy_basic(wrong)] {
            let request = format!("CONNECT {echo} HTTP/1.1\r\nHost: {echo}\r\n{auth}\r\n");
            let resp = first_response(proxy, &request).await;
            assert!(resp.starts_with("HTTP/1.1 407"), "got: {resp}");
        }
        let request =
            format!("CONNECT {echo} HTTP/1.1\r\nHost: {echo}\r\n{}\r\n", proxy_basic(PROXY_TOKEN));
        let resp = first_response(proxy, &request).await;
        assert!(resp.starts_with("HTTP/1.1 200"), "got: {resp}");
    }

    #[tokio::test]
    async fn the_proxy_token_is_not_relayed_upstream() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward_with_token(&policy_json).await;
        let mut conn = TcpStream::connect(proxy).await.unwrap();
        let request = format!(
            "GET http://{echo}/ HTTP/1.1\r\nHost: {echo}\r\n{}\r\n",
            proxy_basic(PROXY_TOKEN)
        );
        conn.write_all(request.as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        let n = conn.read(&mut buf).await.unwrap();
        let echoed = String::from_utf8_lossy(&buf[..n]);
        assert!(echoed.starts_with("GET http://"), "got: {echoed}");
        assert!(!echoed.to_ascii_lowercase().contains("proxy-authorization"), "got: {echoed}");
    }

    #[test]
    fn normalize_authority_adds_default_port() {
        assert_eq!(normalize_authority("example.com", 443), "example.com:443");
        assert_eq!(normalize_authority("example.com:8443", 443), "example.com:8443");
        assert_eq!(normalize_authority("[::1]", 443), "[::1]:443");
        assert_eq!(normalize_authority("[::1]:80", 443), "[::1]:80");
    }

    #[test]
    fn split_absolute_uri_cases() {
        assert_eq!(
            split_absolute_uri("http://example.com/path"),
            Some(("example.com:80".to_string(), "/path".to_string()))
        );
        assert_eq!(
            split_absolute_uri("http://example.com:8080/"),
            Some(("example.com:8080".to_string(), "/".to_string()))
        );
        assert_eq!(split_absolute_uri("/relative"), None);
        assert_eq!(split_absolute_uri("https://example.com/"), None);
    }

    #[tokio::test]
    async fn connect_allowed_tunnels() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward(&policy_json).await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(format!("CONNECT {echo} HTTP/1.1\r\nHost: {echo}\r\n\r\n").as_bytes())
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 200"), "got: {resp}");

        // Tunnel is live: echo round-trips.
        conn.write_all(b"ping\n").await.unwrap();
        let mut echo_buf = [0u8; 5];
        conn.read_exact(&mut echo_buf).await.unwrap();
        assert_eq!(&echo_buf, b"ping\n");
    }

    async fn first_response(proxy: std::net::SocketAddr, request: &str) -> String {
        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(request.as_bytes()).await.unwrap();
        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    #[tokio::test]
    async fn unparseable_gate_refuses_an_allowed_connect() {
        use crate::gate::Gate;

        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let gate = GatePolicy::new(Gate::parse(Some("no-push")), &[]);
        let proxy = start_forward_gated(&policy_json, PrivateAllow::for_tests(true, ""), gate);
        let resp = first_response(proxy.await, &format!("CONNECT {echo} HTTP/1.1\r\n\r\n")).await;
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    #[tokio::test]
    async fn enforced_gate_refuses_github_it_cannot_intercept() {
        use crate::gate::{Gate, HumanGate};

        let allow_all = r#"{"allowed_hosts": ["github.com:*", "api.github.com:*"]}"#;
        for gate in [HumanGate::NoPush, HumanGate::DraftPrOnly] {
            let policy = GatePolicy::new(Gate::Declared(gate), &[]);
            let private = PrivateAllow::for_tests(true, "");
            let proxy = start_forward_gated(allow_all, private, policy).await;
            let connect = "CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n";
            let resp = first_response(proxy, connect).await;
            assert!(resp.starts_with("HTTP/1.1 403"), "{gate:?} CONNECT got: {resp}");
            let plain = "GET http://api.github.com/ HTTP/1.1\r\nHost: api.github.com\r\n\r\n";
            let resp = first_response(proxy, plain).await;
            assert!(resp.starts_with("HTTP/1.1 403"), "{gate:?} HTTP got: {resp}");
        }
    }

    #[tokio::test]
    async fn connect_denied_returns_403() {
        let proxy = start_forward(r#"{"allowed_hosts": [], "default": "deny"}"#).await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(
            b"CONNECT evil.example.com:443 HTTP/1.1\r\nHost: evil.example.com:443\r\n\r\n",
        )
        .await
        .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    #[tokio::test]
    async fn builtin_deny_overrides_allowlist_connect() {
        // Even with default=allow AND the metadata IP explicitly allowlisted,
        // the built-in deny refuses the credential endpoint.
        let proxy =
            start_forward(r#"{"allowed_hosts": ["169.254.169.254:443"], "default": "allow"}"#)
                .await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(b"CONNECT 169.254.169.254:443 HTTP/1.1\r\nHost: 169.254.169.254\r\n\r\n")
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    #[tokio::test]
    async fn control_plane_private_host_tunnels_without_optout() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy =
            start_forward_inner(&policy_json, PrivateAllow::for_tests(false, &echo.to_string()))
                .await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(format!("CONNECT {echo} HTTP/1.1\r\nHost: {echo}\r\n\r\n").as_bytes())
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 200"), "got: {resp}");

        conn.write_all(b"ping\n").await.unwrap();
        let mut echo_buf = [0u8; 5];
        conn.read_exact(&mut echo_buf).await.unwrap();
        assert_eq!(&echo_buf, b"ping\n");
    }

    #[tokio::test]
    async fn policy_listing_alone_does_not_exempt_a_private_host() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward_inner(&policy_json, PrivateAllow::for_tests(false, "")).await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(format!("CONNECT {echo} HTTP/1.1\r\nHost: {echo}\r\n\r\n").as_bytes())
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    #[tokio::test]
    async fn control_plane_private_host_relays_plain_http() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy =
            start_forward_inner(&policy_json, PrivateAllow::for_tests(false, &echo.to_string()))
                .await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        let request = format!("GET http://{echo}/ HTTP/1.1\r\nHost: {echo}\r\n\r\n");
        conn.write_all(request.as_bytes()).await.unwrap();

        let mut buf = [0u8; 256];
        let n = conn.read(&mut buf).await.unwrap();
        let echoed = String::from_utf8_lossy(&buf[..n]);
        assert!(echoed.starts_with("GET http://"), "got: {echoed}");
    }

    #[tokio::test]
    async fn permissive_default_does_not_exempt_unlisted_private_host() {
        let echo = start_echo().await;
        let proxy = start_forward_inner(
            r#"{"allowed_hosts": ["ok.example.com:443"], "default": "allow"}"#,
            PrivateAllow::for_tests(false, "ok.example.com:443"),
        )
        .await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(format!("CONNECT {echo} HTTP/1.1\r\nHost: {echo}\r\n\r\n").as_bytes())
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    #[tokio::test]
    async fn private_allow_never_reaches_metadata() {
        let proxy = start_forward_inner(
            r#"{"allowed_hosts": ["169.254.169.254:443"], "default": "deny"}"#,
            PrivateAllow::for_tests(false, "169.254.169.254:443"),
        )
        .await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(b"CONNECT 169.254.169.254:443 HTTP/1.1\r\nHost: 169.254.169.254\r\n\r\n")
            .await
            .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    #[tokio::test]
    async fn absolute_uri_denied_returns_403() {
        let proxy = start_forward(r#"{"allowed_hosts": [], "default": "deny"}"#).await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(
            b"GET http://evil.example.com/secret HTTP/1.1\r\nHost: evil.example.com\r\n\r\n",
        )
        .await
        .unwrap();

        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    #[tokio::test]
    async fn absolute_uri_allowed_relays() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward(&policy_json).await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        // The echo server reflects whatever we send, so the "response" is the
        // raw request bytes coming back — confirming the relay reached upstream.
        let request = format!("GET http://{echo}/ HTTP/1.1\r\nHost: {echo}\r\n\r\n");
        conn.write_all(request.as_bytes()).await.unwrap();

        let mut buf = [0u8; 256];
        let n = conn.read(&mut buf).await.unwrap();
        let echoed = String::from_utf8_lossy(&buf[..n]);
        assert!(echoed.starts_with("GET http://"), "got: {echoed}");
    }

    pub fn client_hello(server_name: Option<&str>) -> Vec<u8> {
        let mut ext = Vec::new();
        if let Some(name) = server_name {
            let name = name.as_bytes();
            let name_len = u16::try_from(name.len()).unwrap();
            ext.extend_from_slice(&0u16.to_be_bytes());
            ext.extend_from_slice(&(name_len + 5).to_be_bytes());
            ext.extend_from_slice(&(name_len + 3).to_be_bytes());
            ext.push(0);
            ext.extend_from_slice(&name_len.to_be_bytes());
            ext.extend_from_slice(name);
        }
        let mut ch = vec![0x03, 0x03];
        ch.extend_from_slice(&[0u8; 32]);
        ch.extend_from_slice(&[0, 0, 2, 0x00, 0x2f, 1, 0]);
        ch.extend_from_slice(&u16::try_from(ext.len()).unwrap().to_be_bytes());
        ch.extend_from_slice(&ext);
        let mut hs = vec![0x01];
        hs.extend_from_slice(&u32::try_from(ch.len()).unwrap().to_be_bytes()[1..]);
        hs.extend_from_slice(&ch);
        let mut rec = vec![0x16, 0x03, 0x01];
        rec.extend_from_slice(&u16::try_from(hs.len()).unwrap().to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    async fn connect_tunnel(proxy: std::net::SocketAddr, target: &str) -> TcpStream {
        let mut conn = TcpStream::connect(proxy).await.unwrap();
        conn.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut buf = [0u8; 39];
        conn.read_exact(&mut buf).await.unwrap();
        assert!(buf.starts_with(b"HTTP/1.1 200"), "got: {}", String::from_utf8_lossy(&buf));
        conn
    }

    async fn read_to_close(conn: &mut TcpStream) -> Vec<u8> {
        let mut out = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(5), conn.read_to_end(&mut out)).await;
        assert!(read.is_ok(), "proxy left the connection open");
        out
    }

    #[tokio::test]
    async fn connect_tls_sni_must_be_the_connect_host() {
        let echo = start_echo().await;
        let target = format!("localhost:{}", echo.port());
        let policy_json = format!(r#"{{"allowed_hosts": ["{target}"], "default": "deny"}}"#);
        let proxy = start_forward(&policy_json).await;

        let mut conn = connect_tunnel(proxy, &target).await;
        let hello = client_hello(Some("LocalHost."));
        conn.write_all(&hello).await.unwrap();
        let mut back = vec![0u8; hello.len()];
        conn.read_exact(&mut back).await.unwrap();
        assert_eq!(back, hello, "matching SNI is tunnelled");

        for sni in [Some("evil.example"), None] {
            let mut conn = connect_tunnel(proxy, &target).await;
            conn.write_all(&client_hello(sni)).await.unwrap();
            assert!(read_to_close(&mut conn).await.is_empty(), "{sni:?} must not be tunnelled");
        }
    }

    #[tokio::test]
    async fn connect_to_an_ip_literal_may_omit_sni() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward(&policy_json).await;
        let mut conn = connect_tunnel(proxy, &echo.to_string()).await;
        let hello = client_hello(None);
        conn.write_all(&hello).await.unwrap();
        let mut back = vec![0u8; hello.len()];
        conn.read_exact(&mut back).await.unwrap();
        assert_eq!(back, hello);

        let mut conn = connect_tunnel(proxy, &echo.to_string()).await;
        conn.write_all(&client_hello(Some("evil.example"))).await.unwrap();
        assert!(read_to_close(&mut conn).await.is_empty());
    }

    #[tokio::test]
    async fn plain_http_inside_connect_is_bound_to_the_host() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward(&policy_json).await;

        let mut conn = connect_tunnel(proxy, &echo.to_string()).await;
        conn.write_all(b"\r\nGET / HTTP/1.1\r\nHost: evil.example\r\n\r\n").await.unwrap();
        assert!(read_to_close(&mut conn).await.is_empty(), "fronted Host refused");

        let mut conn = connect_tunnel(proxy, &echo.to_string()).await;
        conn.write_all(format!("GET / HTTP/1.1\r\nHost: {echo}\r\n\r\n").as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        let n = conn.read(&mut buf).await.unwrap();
        let echoed = String::from_utf8_lossy(&buf[..n]);
        assert!(echoed.contains("\r\nConnection: close\r\n"), "got: {echoed}");
        conn.write_all(b"GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n").await.unwrap();
        let rest = read_to_close(&mut conn).await;
        assert!(!String::from_utf8_lossy(&rest).contains("evil"), "second request relayed");
    }

    #[tokio::test]
    async fn plain_http_relays_one_request_per_connection() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward(&policy_json).await;

        let mut conn = TcpStream::connect(proxy).await.unwrap();
        let first = format!(
            "POST http://{echo}/ HTTP/1.1\r\nHost: {echo}\r\nConnection: keep-alive\r\n\
             Content-Length: 2\r\n\r\nhi"
        );
        conn.write_all(first.as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        let n = conn.read(&mut buf).await.unwrap();
        let echoed = String::from_utf8_lossy(&buf[..n]);
        assert!(echoed.contains("\r\nConnection: close\r\n"), "got: {echoed}");
        assert!(!echoed.contains("keep-alive"), "got: {echoed}");

        let second = "GET http://evil.example/ HTTP/1.1\r\nHost: evil.example\r\n\r\n";
        conn.write_all(second.as_bytes()).await.unwrap();
        let rest = read_to_close(&mut conn).await;
        assert!(!String::from_utf8_lossy(&rest).contains("evil"), "second request relayed");
    }

    #[tokio::test]
    async fn plain_http_host_header_must_match_the_uri() {
        let echo = start_echo().await;
        let policy_json = format!(r#"{{"allowed_hosts": ["{echo}"], "default": "deny"}}"#);
        let proxy = start_forward(&policy_json).await;
        let request = format!("GET http://{echo}/ HTTP/1.1\r\nHost: evil.example\r\n\r\n");
        let resp = first_response(proxy, &request).await;
        assert!(resp.starts_with("HTTP/1.1 400"), "got: {resp}");
    }

    #[test]
    fn first_flight_classification() {
        assert_eq!(check_flight(&client_hello(Some("a.example")), "a.example"), Flight::Splice);
        assert!(matches!(
            check_flight(&client_hello(Some("b.example")), "a.example"),
            Flight::Refuse(_)
        ));
        assert!(matches!(check_flight(&client_hello(None), "a.example"), Flight::Refuse(_)));
        assert_eq!(check_flight(&client_hello(None), "10.0.0.1"), Flight::Splice);
        assert_eq!(check_flight(b"get / http/1.1\r\n", "a.example"), Flight::Http);
        assert_eq!(check_flight(b"\r\n\r\nGET / HTTP/1.1\r\n", "a.example"), Flight::Http);
        assert_eq!(check_flight(b"SSH-2.0-OpenSSH_9.6\r\n", "a.example"), Flight::Splice);
        assert_eq!(check_flight("X / ht\u{e9}p\r\n".as_bytes(), "a.example"), Flight::Splice);
        assert!(!flight_complete(b"GE"));
        assert!(!flight_complete(b"ping"));
        assert!(flight_complete(b"ping\0"), "a control byte rules out HTTP");
        assert!(flight_complete(b"AMQP\x00\x00\x09\x01"));
        assert!(!flight_complete(b"\r\n"));
        assert!(flight_complete(b"GET / HTTP/1.1\r\n"));
        assert!(!flight_complete(&client_hello(Some("a"))[..20]));
        assert!(flight_complete(&client_hello(Some("a"))));
    }

    /// A hello whose name can't be read for certain is refused for an address
    /// too: cut into two records at every place, or with a second name.
    #[test]
    fn an_address_takes_no_hello_that_cannot_be_read() {
        let hello = client_hello(Some("evil.example"));
        let message = &hello[5..];
        let record = |part: &[u8]| {
            let len = u16::try_from(part.len()).unwrap().to_be_bytes();
            [&[0x16, 3, 1][..], &len[..], part].concat()
        };
        for cut in 1..message.len() {
            let (one, two) = message.split_at(cut);
            let flight = check_flight(&[record(one), record(two)].concat(), "10.0.0.1");
            assert!(matches!(flight, Flight::Refuse(_)), "cut at {cut}: {flight:?}");
        }
        // The same extension twice; the three lengths around it grow with it.
        let extension = &hello[52..];
        let mut twice = [&hello[..], extension].concat();
        let more = u8::try_from(extension.len()).unwrap();
        for low_byte in [4, 8, 51] {
            twice[low_byte] += more;
        }
        let flight = check_flight(&twice, "10.0.0.1");
        assert!(matches!(flight, Flight::Refuse(_)), "two names: {flight:?}");
    }

    async fn socket_pair() -> (TcpStream, TcpStream) {
        let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let near = TcpStream::connect(ln.local_addr().unwrap()).await.unwrap();
        let (far, _) = ln.accept().await.unwrap();
        (near, far)
    }

    #[tokio::test]
    async fn a_stalled_first_flight_is_refused_not_spliced() {
        let (mut client, mut conn) = socket_pair().await;
        let (mut upstream, _server) = socket_pair().await;
        client.write_all(b"GE").await.unwrap();
        let got = first_flight(&mut conn, &mut upstream, Duration::from_millis(50)).await.unwrap();
        assert!(matches!(got, FirstFlight::Stalled));
    }

    #[tokio::test]
    async fn a_silent_client_is_waited_on_while_the_server_speaks_first() {
        let (mut client, mut conn) = socket_pair().await;
        let (mut upstream, mut server) = socket_pair().await;
        server.write_all(b"220 ready\r\n").await.unwrap();
        let wait = Duration::from_millis(50);
        let peek = tokio::spawn(async move {
            let got = first_flight(&mut conn, &mut upstream, wait).await.unwrap();
            matches!(got, FirstFlight::Bytes(b) if b == b"EHLO x\r\n")
        });
        let mut greeting = [0u8; 11];
        client.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"220 ready\r\n");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!peek.is_finished(), "no deadline before the client's first byte");
        client.write_all(b"EHLO x\r\n").await.unwrap();
        assert!(peek.await.unwrap());
    }
}
