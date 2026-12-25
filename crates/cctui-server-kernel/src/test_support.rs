//! Database-backed fixtures and isolated schema test helpers.

use sqlx::PgPool;
use uuid::Uuid;

#[must_use]
pub fn db_url(test_name: &str) -> Option<String> {
    let url = ["DATABASE_URL", "TEST_DATABASE_URL"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty());

    if url.is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "{test_name}: DATABASE_URL/TEST_DATABASE_URL must point at a migrated database in CI"
        );
        eprintln!("skipping {test_name}: no DATABASE_URL/TEST_DATABASE_URL");
    }
    url
}

/// Labels test connections so a server started against the same database
/// does not wait for them as for an older server.
pub const TEST_APPLICATION: &str = "cctui-test";

/// Run a schema contract in an isolated database and clean it up after panics.
pub async fn with_isolated_database<F, Fut>(name: &str, test: F)
where
    F: FnOnce(sqlx::PgPool) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    use futures_util::FutureExt;
    use std::str::FromStr;

    let Some(url) = db_url(name) else { return };
    let options = sqlx::postgres::PgConnectOptions::from_str(&url)
        .unwrap()
        .application_name(TEST_APPLICATION);
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.clone())
        .await
        .unwrap();
    let database = format!("cctui_schema_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(6)
        .connect_with(options.database(&database))
        .await
        .unwrap();
    let result = std::panic::AssertUnwindSafe(test(pool.clone())).catch_unwind().await;
    pool.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE {database} WITH (FORCE)")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

/// Kernel state for domain tests, built like the host's `AppState::for_test`.
#[derive(Clone)]
pub struct TestHost {
    pub pool: sqlx::PgPool,
    pub bus: crate::bus::Bus,
    pub auth_config: crate::auth::AuthConfig,
    pub config: crate::config::Config,
    pub http_client: reqwest::Client,
    pub registry: crate::registry::SharedRegistry,
    pub pending_commands:
        std::sync::Arc<dashmap::DashMap<uuid::Uuid, crate::commands::PendingCommand>>,
    pub command_waiters: crate::commands::CommandWaiters,
    pub spawn_capabilities:
        std::sync::Arc<dashmap::DashMap<String, cctui_proto::api::SpawnCapability>>,
    pub session_usd_budgets: std::sync::Arc<dashmap::DashMap<String, f64>>,
}

impl TestHost {
    #[must_use]
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool: pool.clone(),
            bus: crate::bus::Bus::new(Box::new(crate::bus::NoopTransport)),
            auth_config: crate::auth::AuthConfig::new(vec![], pool),
            config: crate::config::Config::for_test(vec![]),
            http_client: crate::client::build_http_client(),
            registry: crate::registry::Registry::shared(),
            pending_commands: std::sync::Arc::new(dashmap::DashMap::new()),
            command_waiters: std::sync::Arc::new(dashmap::DashMap::new()),
            spawn_capabilities: std::sync::Arc::new(dashmap::DashMap::new()),
            session_usd_budgets: std::sync::Arc::new(dashmap::DashMap::new()),
        }
    }
}

impl crate::context::KernelContext for TestHost {
    fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }
    fn bus(&self) -> &crate::bus::Bus {
        &self.bus
    }
    fn auth_config(&self) -> &crate::auth::AuthConfig {
        &self.auth_config
    }
    fn config(&self) -> &crate::config::Config {
        &self.config
    }
    fn http_client(&self) -> &reqwest::Client {
        &self.http_client
    }
    fn registry(&self) -> &crate::registry::SharedRegistry {
        &self.registry
    }
    fn pending_commands(&self) -> &dashmap::DashMap<uuid::Uuid, crate::commands::PendingCommand> {
        &self.pending_commands
    }
    fn command_waiters(&self) -> &crate::commands::CommandWaiters {
        &self.command_waiters
    }
    fn spawn_capabilities(&self) -> &dashmap::DashMap<String, cctui_proto::api::SpawnCapability> {
        &self.spawn_capabilities
    }
    fn session_usd_budgets(&self) -> &dashmap::DashMap<String, f64> {
        &self.session_usd_budgets
    }
}

pub async fn seed_session(pool: &PgPool, name: &str) -> (Uuid, String) {
    let uid = Uuid::new_v4();
    let machine = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("{name}-{uid}"))
        .bind(format!("h-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
        .bind(machine)
        .bind(uid)
        .bind(format!("mk-{machine}"))
        .execute(pool)
        .await
        .unwrap();
    let sid = format!("{name}-{uid}");
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id) VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code')",
    )
    .bind(&sid)
    .bind(machine)
    .bind(uid)
    .execute(pool)
    .await
    .unwrap();
    (uid, sid)
}

#[must_use]
pub fn unreachable_pool() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://cctui@127.0.0.1:1/cctui")
        .expect("static URL parses")
}

pub mod spans {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fmt::Debug;
    use std::sync::{Arc, Mutex, OnceLock};

    use tracing::Event;
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::registry::LookupSpan;

    #[derive(Debug, Clone)]
    pub struct CapturedSpan {
        pub name: &'static str,
        pub target: String,
        pub fields: BTreeMap<String, String>,
    }

    impl CapturedSpan {
        #[must_use]
        pub fn field(&self, name: &str) -> Option<&str> {
            self.fields.get(name).map(String::as_str)
        }
    }

    #[derive(Clone, Default)]
    pub struct SpanCapture {
        spans: Arc<Mutex<Vec<CapturedSpan>>>,
        events: Arc<Mutex<Vec<CapturedSpan>>>,
    }

    struct Slot(usize);

    thread_local! {
        static CURRENT: RefCell<Option<SpanCapture>> = const { RefCell::new(None) };
    }

    /// Ends a capture; spans on this thread are no longer recorded.
    pub struct Installed {
        _scoped: Option<tracing::subscriber::DefaultGuard>,
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            CURRENT.with(|c| *c.borrow_mut() = None);
        }
    }

    /// The process-wide subscriber: every callsite stays enabled, and spans go
    /// to the capture installed on the current thread, if any.
    struct Router;

    impl<S> Layer<S> for Router
    where
        S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
            if let Some(capture) = CURRENT.with(|c| c.borrow().clone()) {
                capture.on_new_span(attrs, id, ctx);
            }
        }

        fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
            if let Some(capture) = CURRENT.with(|c| c.borrow().clone()) {
                capture.on_record(id, values, ctx);
            }
        }

        fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
            if let Some(capture) = CURRENT.with(|c| c.borrow().clone()) {
                capture.on_event(event, ctx);
            }
        }
    }

    struct Fields<'a>(&'a mut BTreeMap<String, String>);

    impl Visit for Fields<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    impl SpanCapture {
        #[must_use]
        pub fn install(&self) -> Installed {
            static ROUTER: OnceLock<bool> = OnceLock::new();
            let global = *ROUTER.get_or_init(|| {
                tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Router))
                    .is_ok()
            });
            CURRENT.with(|c| *c.borrow_mut() = Some(self.clone()));
            let scoped = (!global).then(|| {
                tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
            });
            Installed { _scoped: scoped }
        }

        /// # Panics
        /// If a recording thread panicked while holding the lock.
        #[must_use]
        pub fn spans(&self) -> Vec<CapturedSpan> {
            self.spans.lock().unwrap().clone()
        }

        /// The log lines, each with its text as the field `message`.
        ///
        /// # Panics
        /// If a recording thread panicked while holding the lock.
        #[must_use]
        pub fn events(&self) -> Vec<CapturedSpan> {
            self.events.lock().unwrap().clone()
        }

        #[must_use]
        pub fn find(&self, name: &str) -> Option<CapturedSpan> {
            self.spans().into_iter().find(|s| s.name == name)
        }
    }

    impl<S> Layer<S> for SpanCapture
    where
        S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
            let mut fields = BTreeMap::new();
            attrs.record(&mut Fields(&mut fields));
            let meta = attrs.metadata();
            let mut spans = self.spans.lock().unwrap();
            spans.push(CapturedSpan {
                name: meta.name(),
                target: meta.target().to_owned(),
                fields,
            });
            if let Some(span) = ctx.span(id) {
                span.extensions_mut().insert(Slot(spans.len() - 1));
            }
        }

        fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
            let Some(span) = ctx.span(id) else { return };
            let Some(&Slot(slot)) = span.extensions().get::<Slot>() else { return };
            let mut spans = self.spans.lock().unwrap();
            values.record(&mut Fields(&mut spans[slot].fields));
        }

        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            let mut fields = BTreeMap::new();
            event.record(&mut Fields(&mut fields));
            let meta = event.metadata();
            self.events.lock().unwrap().push(CapturedSpan {
                name: meta.name(),
                target: meta.target().to_owned(),
                fields,
            });
        }
    }
}
