//! Background task supervision: a panic is logged and counted per task name
//! instead of silently ending the task.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub panics: u64,
    /// Unix seconds; `None` until a periodic pass completes.
    pub last_completed: Option<i64>,
}

static REGISTRY: LazyLock<Mutex<BTreeMap<&'static str, Stats>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn update(name: &'static str, f: impl FnOnce(&mut Stats)) {
    let mut registry = REGISTRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(registry.entry(name).or_default());
}

fn register(name: &'static str) {
    update(name, |_| {});
}

fn record_panic(name: &'static str, err: &tokio::task::JoinError) {
    tracing::error!(task = name, %err, "background task panicked");
    update(name, |s| s.panics += 1);
}

fn record_completion(name: &'static str) {
    let now = chrono::Utc::now().timestamp();
    update(name, |s| s.last_completed = Some(now));
}

pub fn snapshot() -> Vec<(&'static str, Stats)> {
    let registry = REGISTRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    registry.iter().map(|(name, stats)| (*name, *stats)).collect()
}

/// Runs `job` every `period` on its own task, so a slow pass delays only
/// itself; a panicking pass does not stop the next tick.
pub fn spawn_periodic<F, Fut>(
    name: &'static str,
    period: Duration,
    mut job: F,
) -> tokio::task::JoinHandle<()>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    register(name);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match tokio::spawn(job()).await {
                Ok(()) => record_completion(name),
                Err(err) if err.is_panic() => record_panic(name, &err),
                Err(_) => return,
            }
        }
    })
}

/// Runs a long-lived task, starting it again `restart_after` a panic. A task
/// that returns normally is done and is not restarted.
pub fn spawn_supervised<F, Fut>(
    name: &'static str,
    restart_after: Duration,
    mut start: F,
) -> tokio::task::JoinHandle<()>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    register(name);
    tokio::spawn(async move {
        loop {
            match tokio::spawn(start()).await {
                Err(err) if err.is_panic() => record_panic(name, &err),
                _ => return,
            }
            tokio::time::sleep(restart_after).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const PERIOD: Duration = Duration::from_secs(30);

    fn stats(name: &str) -> Stats {
        snapshot().into_iter().find(|(n, _)| *n == name).map(|(_, s)| s).unwrap_or_default()
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_sweep_keeps_running() {
        let runs = Arc::new(AtomicU32::new(0));
        let counter = runs.clone();
        let sweep = spawn_periodic("test_panicking_sweep_keeps_running", PERIOD, move || {
            let run = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(run != 0, "first pass panics");
            }
        });
        tokio::time::sleep(PERIOD * 2 + Duration::from_secs(1)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3, "the ticks after the panic still run");
        assert!(
            stats("test_panicking_sweep_keeps_running").last_completed.is_some(),
            "a later pass completed"
        );
        sweep.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn sweep_panics_are_counted() {
        let name = "test_sweep_panics_are_counted";
        let sweep = spawn_periodic(name, PERIOD, || async { panic!("always") });
        assert_eq!(stats(name), Stats::default(), "registered before its first pass");
        tokio::time::sleep(PERIOD * 3 + Duration::from_secs(1)).await;
        assert_eq!(stats(name).panics, 4);
        assert_eq!(stats(name).last_completed, None, "no pass ever completed");
        sweep.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_supervised_task_restarts_after_a_panic_and_stops_when_it_returns() {
        let name = "test_supervised_task_restarts";
        let starts = Arc::new(AtomicU32::new(0));
        let counter = starts.clone();
        let task = spawn_supervised(name, PERIOD, move || {
            let start = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(start >= 2, "the first two starts panic");
            }
        });
        tokio::time::timeout(PERIOD * 10, task).await.expect("ends once it returns").unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 3);
        assert_eq!(stats(name).panics, 2);
    }
}
