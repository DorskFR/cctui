//! Repeating a `CctuiAgent` request whose answer was lost.
//!
//! Every call carries one id. The server answers a known id with the child it
//! already started, and this daemon, which also receives the prompts it sent,
//! drops one it has taken before.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use uuid::Uuid;

/// Longer than a pod takes to be replaced.
const REPEAT_FOR: Duration = Duration::from_mins(1);
const FIRST_PAUSE: Duration = Duration::from_millis(500);
const LONGEST_PAUSE: Duration = Duration::from_secs(8);
const REMEMBERED: usize = 512;

/// The request may have been carried out; nobody said so.
#[derive(Debug)]
pub struct AnswerLost(pub String);

impl std::fmt::Display for AnswerLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AnswerLost {}

/// The server's own refusals carry an `error` text and are final. A proxy's
/// error page is not the server's word, and 425 is its "ask again".
#[must_use]
pub fn is_lost(status: reqwest::StatusCode, body: &str) -> bool {
    let from_the_server = serde_json::from_str::<serde_json::Value>(body)
        .is_ok_and(|v| v.get("error").is_some_and(serde_json::Value::is_string));
    status == reqwest::StatusCode::TOO_EARLY
        || (!from_the_server && matches!(status.as_u16(), 502..=504))
}

fn worth_repeating(err: &anyhow::Error) -> bool {
    err.is::<AnswerLost>() || err.is::<reqwest::Error>()
}

/// Run `call` until the server answers it, for about a minute.
pub async fn until_answered<T, F, Fut>(call: F) -> anyhow::Result<T>
where
    F: Fn() -> Fut + Send,
    Fut: Future<Output = anyhow::Result<T>> + Send,
{
    let deadline = tokio::time::Instant::now() + REPEAT_FOR;
    let mut pause = FIRST_PAUSE;
    loop {
        let err = match call().await {
            Err(err) if worth_repeating(&err) => err,
            answered => return answered,
        };
        if tokio::time::Instant::now() + pause >= deadline {
            return Err(err);
        }
        tracing::warn!(%err, ?pause, "CctuiAgent request not answered; repeating it");
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

static TAKEN: Mutex<VecDeque<Uuid>> = Mutex::new(VecDeque::new());

/// Whether message `id` arrives for the first time.
pub fn first_sight(id: Uuid) -> bool {
    let mut taken = TAKEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if taken.contains(&id) {
        return false;
    }
    if taken.len() == REMEMBERED {
        taken.pop_front();
    }
    taken.push_back(id);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn only_an_answer_that_is_not_the_servers_own_is_lost() {
        let refusal = r#"{"error":"could not reach the daemon"}"#;
        assert!(is_lost(StatusCode::BAD_GATEWAY, "<html>502</html>"));
        assert!(is_lost(StatusCode::SERVICE_UNAVAILABLE, "no available server"));
        assert!(is_lost(StatusCode::TOO_EARLY, r#"{"error":"still starting"}"#));
        assert!(!is_lost(StatusCode::SERVICE_UNAVAILABLE, refusal));
        assert!(!is_lost(StatusCode::FORBIDDEN, "no"));
        assert!(!is_lost(StatusCode::INTERNAL_SERVER_ERROR, "db error"));
    }

    #[tokio::test(start_paused = true)]
    async fn it_repeats_for_a_minute_and_then_says_why() {
        let tries = AtomicU32::new(0);
        let started = tokio::time::Instant::now();
        let given_up = until_answered(|| async {
            tries.fetch_add(1, Ordering::Relaxed);
            anyhow::Result::<()>::Err(AnswerLost("no pod".into()).into())
        })
        .await
        .unwrap_err();
        assert!(given_up.to_string().contains("no pod"));
        assert!(tries.load(Ordering::Relaxed) > 5);
        assert!(started.elapsed() <= REPEAT_FOR);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_is_not_repeated() {
        let tries = AtomicU32::new(0);
        let refused = until_answered(|| async {
            tries.fetch_add(1, Ordering::Relaxed);
            anyhow::Result::<()>::Err(anyhow::anyhow!("CctuiAgent refused: too many children"))
        })
        .await;
        assert!(refused.is_err());
        assert_eq!(tries.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_message_is_taken_once() {
        let id = Uuid::new_v4();
        assert!(first_sight(id));
        assert!(!first_sight(id));
        assert!(first_sight(Uuid::new_v4()));
    }
}
