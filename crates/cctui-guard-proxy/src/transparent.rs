//! Transparent proxy mode: the iptables REDIRECT target. Connections arrive as
//! raw bytes (a TLS `ClientHello` or a plaintext HTTP request), not as an HTTP
//! CONNECT. We recover the original destination via `SO_ORIGINAL_DST`, enforce
//! policy on the recovered SNI / Host name, then tunnel TLS or relay a single
//! plain HTTP request.

use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use nix::sys::socket::getsockopt;
use nix::sys::socket::sockopt::OriginalDst;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::denylist::{host_is_denied, ip_is_denied};
use crate::forward::flight_complete;
use crate::gate::GatePolicy;
use crate::inject::Injector;
use crate::peek::{extract_http_host, extract_sni, read_sni};
use crate::policy::PolicyManager;
use crate::private_allow::PrivateAllow;
use crate::server_inject::ServerInjector;

/// Recovers the pre-`DNAT` destination of a `REDIRECT`ed socket via the
/// `SO_ORIGINAL_DST` getsockopt. Uses the safe `nix` wrapper (no `unsafe`).
fn original_dst(stream: &TcpStream) -> anyhow::Result<SocketAddrV4> {
    let sa = getsockopt(stream, OriginalDst)?;
    // `sockaddr_in` fields are network byte order.
    let port = u16::from_be(sa.sin_port);
    let ip = Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
    Ok(SocketAddrV4::new(ip, port))
}

/// What every connection of the listener needs.
#[derive(Clone)]
struct Shared {
    policy: Arc<PolicyManager>,
    injection: Option<Arc<Injector>>,
    private: Arc<PrivateAllow>,
    server: Option<Arc<ServerInjector>>,
    gate: Arc<GatePolicy>,
}

/// Listens for `REDIRECT`ed connections and enforces policy on each.
pub struct TransparentListener {
    listener: TcpListener,
    shared: Shared,
}

impl TransparentListener {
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
            server: None,
            gate: Arc::new(GatePolicy::default()),
        };
        Ok(Self { listener, shared })
    }

    #[must_use]
    pub fn with_server(mut self, server: Option<Arc<ServerInjector>>) -> Self {
        self.shared.server = server;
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
                    tracing::debug!("transparent connection ended: {e}");
                }
            }
        })
        .await?;
        Ok(())
    }
}

/// The first bytes of a redirected connection and the name they carry.
struct Peeked {
    buf: Vec<u8>,
    sni: Option<String>,
    http_host: Option<String>,
}

/// Peeks the first bytes to recover the intended hostname: the policy is a
/// hostname allow-list, so matching on the `SO_ORIGINAL_DST` IP would never hit.
async fn peek_name(conn: &mut TcpStream) -> anyhow::Result<Peeked> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    while !flight_complete(&buf) {
        match tokio::time::timeout_at(deadline, conn.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => break, // no name recovered, fall through to deny
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(Err(e)) => return Err(e.into()),
        }
    }
    // Judged by its address alone, such a hello would reach a name no rule saw.
    if buf.first() == Some(&0x16) && read_sni(&buf).is_none() {
        tracing::warn!("DENY transparent: unreadable TLS ClientHello");
        anyhow::bail!("unreadable TLS ClientHello");
    }
    let sni = extract_sni(&buf);
    let http_host = if sni.is_none() { extract_http_host(&buf) } else { None };
    Ok(Peeked { buf, sni, http_host })
}

// Linear name-recovery → fail-closed policy check → dial → splice flow; the
// complexity is the per-step error branches, not nesting.
#[allow(clippy::cognitive_complexity)]
async fn handle_connection(mut conn: TcpStream, shared: Shared) -> anyhow::Result<()> {
    let Shared { policy, injection, private, server, gate } = shared;
    let dst = original_dst(&conn)?;
    let host_port = dst.to_string();
    let port = dst.port();
    let dst_ip = IpAddr::V4(*dst.ip());
    let Peeked { buf, sni, http_host } = peek_name(&mut conn).await?;

    // Without a recovered name the target is the original-destination IP:port,
    // which then fails a hostname allow-list: fail closed.
    let name = sni.as_deref().or(http_host.as_deref());
    let host = name.map_or_else(|| dst.ip().to_string(), str::to_owned);
    let policy_target = format!("{host}:{port}");

    // Before the private-IP denylist: an in-cluster server sits on a private
    // address, and the injector dials its own resolution of the trusted host.
    if let Some(server) = server.as_ref()
        && name.is_some()
        && server.matches(&host, port)
    {
        tracing::info!("INJECT cctui server {policy_target} (orig={host_port})");
        policy.record(&policy_target, true, "cctui server");
        return Box::pin(server.handle(conn, buf)).await;
    }

    let exempt = private.exempts(&host, port);
    if ip_is_denied(dst_ip, exempt) || name.is_some_and(|n| host_is_denied(n, exempt)) {
        tracing::warn!(
            "DENY (builtin) transparent {policy_target} (orig={host_port} sni={sni:?} host={http_host:?})"
        );
        policy.record(&policy_target, false, "builtin denylist");
        return Ok(());
    }

    let intercepted = matches!(
        (injection.as_ref(), sni.as_deref()),
        (Some(injector), Some(sni)) if injector.should_inject(sni)
    );
    if let Some(reason) = gate.refuse_connection(&host, intercepted) {
        tracing::warn!("DENY (human gate) transparent {policy_target}: {reason}");
        policy.record(&policy_target, false, &reason);
        return Ok(());
    }

    if !policy.is_allowed(&policy_target) {
        tracing::info!(
            "DENY transparent {policy_target} (orig={host_port} sni={sni:?} host={http_host:?})"
        );
        policy.record(&policy_target, false, "not in allow-list");
        return Ok(());
    }

    tracing::info!(
        "ALLOW transparent {policy_target} (orig={host_port} sni={sni:?} host={http_host:?})"
    );
    policy.record(&policy_target, true, "");

    // Dial the proxy's own resolution of the name, never the worker-supplied
    // SO_ORIGINAL_DST; a private original destination must be one of its addresses.
    let addrs = match private.resolve(&host, port, Some(dst_ip)).await {
        Ok(addrs) => addrs,
        Err(e) => {
            tracing::warn!("resolve {policy_target} failed (orig={host_port}): {e}");
            policy.record(&policy_target, false, "resolve/denylist");
            return Ok(());
        }
    };

    // Only a real TLS ClientHello (SNI recovered) is intercepted for injection.
    if let (Some(injector), Some(name)) = (injection.as_ref(), sni.as_deref())
        && injector.should_inject(name)
    {
        tracing::info!("INJECT transparent {name}:{port}");
        return Box::pin(injector.handle(conn, buf, name, &addrs)).await;
    }

    let mut upstream =
        match tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(addrs.as_slice()))
            .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                tracing::warn!("dial upstream {policy_target} failed: {e}");
                return Ok(());
            }
            Err(_) => {
                tracing::warn!("dial upstream {policy_target} timed out");
                return Ok(());
            }
        };

    if sni.is_none() && http_host.is_some() {
        let raw = crate::forward::http1::read_head(&mut conn, buf).await?;
        return match crate::forward::http1::prepare(&raw, &host, None) {
            Ok(req) => crate::forward::http1::relay_one(&mut conn, &mut upstream, &req, &raw).await,
            Err(reason) => {
                tracing::warn!("DENY transparent {policy_target}: {reason}");
                policy.record(&policy_target, false, &reason.to_string());
                Ok(())
            }
        };
    }

    if !buf.is_empty() {
        upstream.write_all(&buf).await?;
    }
    tokio::io::copy_bidirectional(&mut conn, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;
    use tokio::io::AsyncReadExt;

    fn write_policy(json: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
        (dir, path)
    }

    /// Without an iptables REDIRECT there is no conntrack entry; the kernel
    /// may either error or report the socket's own local address. Either way
    /// the safe `nix` getsockopt path must run without panicking — that's what
    /// we assert here (full splice needs real iptables and can't run in CI).
    #[tokio::test]
    async fn original_dst_path_is_wired() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            // Just exercise the getsockopt — result shape doesn't matter on loopback.
            let _ = original_dst(&stream);
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"x").await.unwrap();
        server.await.unwrap();
        drop(client);
    }

    /// A whole TLS record that holds one byte of a hello: no name, and no
    /// connection judged by its address either.
    #[tokio::test]
    async fn an_unreadable_hello_ends_the_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        client.write_all(&[0x16, 3, 1, 0, 1, 1]).await.unwrap();
        let (mut conn, _) = listener.accept().await.unwrap();
        assert!(peek_name(&mut conn).await.is_err());
    }

    /// An honest hello may arrive in two packets.
    #[tokio::test]
    async fn a_hello_in_two_packets_keeps_its_name() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (mut conn, _) = listener.accept().await.unwrap();
        let hello = crate::forward::tests::client_hello(Some("a.example"));
        let send = async {
            client.write_all(&hello[..20]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            client.write_all(&hello[20..]).await.unwrap();
        };
        let (peeked, ()) = tokio::join!(peek_name(&mut conn), send);
        assert_eq!(peeked.unwrap().sni.as_deref(), Some("a.example"));
    }

    /// End-to-end-ish: the deny path closes the connection without forwarding.
    /// On loopback there is no original destination to recover, so the handler
    /// closes the connection — confirming it never panics and always closes.
    #[tokio::test]
    async fn deny_closes_connection() {
        let (_dir, path) = write_policy(r#"{"allowed_hosts": [], "default": "deny"}"#);
        let policy = Arc::new(PolicyManager::new(&path));
        policy.load().unwrap();

        let private = Arc::new(PrivateAllow::for_tests(false, ""));
        let listener =
            TransparentListener::bind("127.0.0.1:0", policy, None, private).await.unwrap();
        let addr = listener.listener.local_addr().unwrap();
        tokio::spawn(async move { listener.serve().await });

        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"GET / HTTP/1.1\r\nHost: evil.example.com\r\n\r\n").await.unwrap();
        // The server closes the connection (original_dst fails on loopback, or
        // policy denies): the read returns 0 bytes / EOF.
        let mut buf = [0u8; 16];
        let n = client.read(&mut buf).await.unwrap_or(0);
        assert_eq!(n, 0, "denied connection should be closed by the proxy");
    }
}
