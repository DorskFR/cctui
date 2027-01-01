//! Asks a repository's own host, with the credential its pushes get, which
//! branch is the default one.

use std::borrow::Cow;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use super::{
    AuthShape, Dialer, Framing, InjectionRule, Injector, Redial, ResponseHead, request_path,
    response_framing, response_status, select_rule,
};
use crate::gate::{self, DefaultBranch, DefaultBranchQuery};

const TIMEOUT: Duration = Duration::from_secs(20);
/// The branch stands in the first line of a ref listing that can be megabytes.
const MAX_ANSWER: usize = 256 * 1024;

impl Injector {
    /// Remembered once found; a failed lookup is tried again by the next write.
    pub(super) async fn default_branch(
        &self,
        dialer: &Dialer<'_>,
        rules: &[InjectionRule],
        query: &DefaultBranchQuery,
    ) -> DefaultBranch {
        let key = format!("{}{}", dialer.host, query.target().to_ascii_lowercase());
        let known = self.defaults.lock().expect("defaults lock").get(&key).cloned();
        if let Some(name) = known {
            return DefaultBranch::Named(name);
        }
        let asked = tokio::time::timeout(TIMEOUT, self.ask(dialer, rules, query)).await;
        let Some(name) = asked.ok().flatten() else {
            tracing::warn!("default branch of {}{} not found out", dialer.host, query.target());
            return DefaultBranch::Unknown;
        };
        tracing::info!("default branch of {}{}: {name}", dialer.host, query.target());
        self.defaults.lock().expect("defaults lock").insert(key, name.clone());
        DefaultBranch::Named(name)
    }

    async fn ask(
        &self,
        dialer: &Dialer<'_>,
        rules: &[InjectionRule],
        query: &DefaultBranchQuery,
    ) -> Option<String> {
        let host = dialer.host;
        let head = format!(
            "GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: cctui-guard-proxy\r\n\
             Accept: */*\r\nConnection: close\r\n\r\n",
            query.target()
        )
        .into_bytes();
        let head = match select_rule(rules, &request_path(&head).unwrap_or_default()) {
            Some(rule) if matches!(rule.shape, AuthShape::SigV4 { .. }) => return None,
            Some(rule) => self.inject_head(host, rule, &head).await,
            None => head,
        };
        let mut conn = dialer.dial().await?;
        conn.stream.write_all(&head).await.ok()?;
        conn.stream.flush().await.ok()?;
        let ResponseHead::Head(answer) = conn.read_response_head(host).await else { return None };
        if response_status(&answer) != Some(200) {
            return None;
        }
        let framing = response_framing(&answer, Some("GET"));
        let mut ended = false;
        loop {
            let (body, complete) = match framing {
                Framing::UntilClose => (Cow::Borrowed(conn.ubuf.buffered()), ended),
                _ => gate::body_prefix(conn.ubuf.buffered(), framing),
            };
            if let Some(name) = query.read(&body) {
                return Some(name);
            }
            if complete || ended || conn.ubuf.buffered().len() > MAX_ANSWER {
                return None;
            }
            ended = !conn.ubuf.fill(&mut conn.stream).await.ok()?;
        }
    }
}
