//! Prepared launches use the real delivery bus without workspace services.
use std::sync::Arc;
use std::time::Duration;

use cctui_proto::adapter::AdapterCommand;
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_dispatch::launch::{LaunchError, MachineSpawn, launch_machine};
use cctui_server_kernel::bus::{Bus, BusError, NoopTransport};
use cctui_server_kernel::commands::{
    CommandVerdict, CommandWaiters, FailedSpawnRow, PendingCommand, resolve_verdict,
};
use dashmap::DashMap;
use tokio::sync::mpsc;
use uuid::Uuid;

struct Host {
    bus: Bus,
    pending: DashMap<Uuid, PendingCommand>,
    waiters: CommandWaiters,
}

impl Host {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            bus: Bus::new(Box::new(NoopTransport)),
            pending: DashMap::new(),
            waiters: Arc::new(DashMap::new()),
        })
    }

    fn spawn(machine_id: Uuid) -> MachineSpawn {
        let token_key = Uuid::new_v4();
        MachineSpawn {
            machine_id,
            command_id: Uuid::new_v4(),
            token_key,
            spec: serde_json::from_value(serde_json::json!({
                "adapter_id": "codex", "working_dir": "/tmp", "prompt": "review changes",
                "env": {"TEST_SECRET": "fixture-secret"}
            }))
            .unwrap(),
            failed: FailedSpawnRow {
                session_id: token_key.to_string(),
                machine_id,
                user_id: Uuid::new_v4(),
                adapter_id: "codex".into(),
                working_dir: "/tmp".into(),
                name: None,
                model: None,
                effort: None,
            },
            route_session: None,
            answer_within: cctui_server_kernel::bus::ANSWER_TIMEOUT,
        }
    }

    fn start(
        self: &Arc<Self>,
        spawn: MachineSpawn,
    ) -> tokio::task::JoinHandle<Result<(), LaunchError>> {
        let host = self.clone();
        tokio::spawn(
            async move { launch_machine(&host.bus, &host.pending, &host.waiters, spawn).await },
        )
    }
}

#[tokio::test]
async fn an_offline_target_leaves_no_command_or_waiter() {
    let host = Host::new();
    let result = host.start(Host::spawn(Uuid::new_v4())).await.unwrap();
    assert!(matches!(result, Err(LaunchError::Delivery(BusError::NoDaemon(_)))));
    assert!(host.pending.is_empty());
    assert!(host.waiters.is_empty());
}

#[tokio::test]
async fn immediate_refusal_keeps_failure_metadata_and_returns_the_reason() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel(1);
    host.bus.register_daemon(machine, Uuid::new_v4(), tx);
    let spawn = Host::spawn(machine);
    let (command_id, token_key) = (spawn.command_id, spawn.token_key);
    let request = host.start(spawn);
    let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
    let DaemonFrameDown::Command { adapter_id, command, .. } = frame else {
        panic!("expected command")
    };
    let AdapterCommand::Spawn { command_id: sent, session_id, spec } = *command else {
        panic!("expected spawn")
    };
    assert_eq!(adapter_id, "codex");
    assert_eq!(sent, Some(command_id));
    assert_eq!(session_id, Some(token_key));
    assert_eq!(spec.env["TEST_SECRET"], "fixture-secret");
    assert!(host.pending.contains_key(&command_id));
    resolve_verdict(
        &host.waiters,
        command_id,
        CommandVerdict { ok: false, error: Some("queue full".into()) },
    );
    let result = tokio::time::timeout(Duration::from_secs(2), request).await.unwrap().unwrap();
    assert!(matches!(result, Err(LaunchError::Refused(reason)) if reason == "queue full"));
    assert!(host.waiters.is_empty());
    assert_eq!(
        host.pending.get(&command_id).unwrap().spawn.as_ref().unwrap().session_id,
        token_key.to_string()
    );
}

#[tokio::test(start_paused = true)]
async fn a_slow_verdict_preserves_the_existing_acceptance_deadline() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel(1);
    host.bus.register_daemon(machine, Uuid::new_v4(), tx);
    let spawn = Host::spawn(machine);
    let command_id = spawn.command_id;
    let started = tokio::time::Instant::now();
    let request = host.start(spawn);
    rx.recv().await.unwrap();
    request.await.unwrap().unwrap();
    assert_eq!(started.elapsed(), cctui_server_kernel::commands::EARLY_VERDICT_WAIT);
    assert!(host.waiters.is_empty());
    assert!(host.pending.contains_key(&command_id), "later daemon results still need metadata");
}

#[tokio::test]
async fn canceling_while_the_daemon_send_is_blocked_unregisters_the_waiter() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let (tx, _rx) = mpsc::channel(1);
    host.bus.register_daemon(machine, Uuid::new_v4(), tx);
    host.bus
        .command_daemon(
            machine,
            DaemonFrameDown::Reconcile {
                adapters: vec![],
                secret_scrub: cctui_proto::ws::SecretScrubConfig::default(),
            },
        )
        .await
        .unwrap();
    let spawn = Host::spawn(machine);
    let command_id = spawn.command_id;
    let request = host.start(spawn);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !host.waiters.contains_key(&command_id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("launch must reach the blocked send");
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert!(host.waiters.is_empty());
}

#[tokio::test]
async fn unavailable_launch_storage_prevents_delivery_to_a_connected_daemon() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture:fixture@127.0.0.1/fixture")
        .unwrap();
    pool.close().await;
    cctui_server_kernel::client::install_crypto_provider();
    let state = cctui_server::core_state::CoreState::new(
        pool.clone(),
        cctui_server_kernel::auth::AuthConfig::new(vec![], pool),
        Bus::new(Box::new(NoopTransport)),
        cctui_server_kernel::client::build_http_client(),
        Arc::new(cctui_server_dispatch::dispatchers::Registry::new()),
    );
    let machine = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel(1);
    state.bus.register_daemon(machine, Uuid::new_v4(), tx);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        cctui_server_dispatch::launch::launch_durable(&state, Uuid::new_v4(), Host::spawn(machine)),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(LaunchError::Storage(sqlx::Error::PoolClosed))));
    assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    assert!(state.pending_commands.is_empty());
    assert!(state.command_waiters.is_empty());
}

async fn spawned_on(rx: &mut mpsc::Receiver<DaemonFrameDown>) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv()).await,
        Ok(Some(DaemonFrameDown::Command { .. }))
    )
}

#[tokio::test]
async fn a_session_routed_spawn_goes_to_the_parents_connection_not_the_newest() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let (old_conn, new_conn) = (Uuid::new_v4(), Uuid::new_v4());
    let (old_tx, mut old_rx) = mpsc::channel(4);
    let (new_tx, mut new_rx) = mpsc::channel(4);
    host.bus.register_daemon(machine, old_conn, old_tx);
    host.bus.register_daemon(machine, new_conn, new_tx);
    host.bus.bind_session_conn("parent", old_conn);
    let mut spawn = Host::spawn(machine);
    spawn.route_session = Some("parent".into());
    let request = host.start(spawn);
    assert!(spawned_on(&mut old_rx).await, "the parent's connection receives the spawn");
    assert!(!spawned_on(&mut new_rx).await, "the newest connection must not receive it");
    request.abort();
}

#[tokio::test]
async fn an_unbound_session_routed_spawn_falls_back_to_the_machine() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel(4);
    host.bus.register_daemon(machine, Uuid::new_v4(), tx);
    let mut spawn = Host::spawn(machine);
    spawn.route_session = Some("unannounced".into());
    let request = host.start(spawn);
    assert!(spawned_on(&mut rx).await);
    request.abort();
}

/// A connection whose daemon answers the first `answers` pings and is then silent.
fn answering(host: &Arc<Host>, machine: Uuid, answers: usize) -> mpsc::Receiver<DaemonFrameDown> {
    let (tx, rx) = mpsc::channel(4);
    let conn = Uuid::new_v4();
    let (pings_tx, mut pings) = mpsc::channel(4);
    host.bus.register_daemon_pings(conn, pings_tx);
    host.bus.register_exclusive_daemon(machine, conn, tx);
    let bus = host.bus.clone();
    tokio::spawn(async move {
        let mut answered = 0;
        while let Some(ping) = pings.recv().await {
            if answered < answers {
                assert!(bus.resolve_pong(ping));
                answered += 1;
            }
        }
    });
    rx
}

#[tokio::test(start_paused = true)]
async fn nothing_is_sent_into_a_connection_that_does_not_answer() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let mut rx = answering(&host, machine, 0);
    let result = host.start(Host::spawn(machine)).await.unwrap();
    assert!(matches!(result, Err(LaunchError::NoAnswer)), "{result:?}");
    assert!(rx.try_recv().is_err(), "nothing went out");
    assert!(host.pending.is_empty() && host.waiters.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_start_counts_as_launched_only_with_its_receipt() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let mut rx = answering(&host, machine, 2);
    host.start(Host::spawn(machine)).await.unwrap().expect("answered before and after");
    assert!(rx.try_recv().is_ok());

    let mut rx = answering(&host, machine, 1);
    let result = host.start(Host::spawn(machine)).await.unwrap();
    assert!(matches!(result, Err(LaunchError::Unconfirmed)), "{result:?}");
    assert!(rx.try_recv().is_ok(), "it may have arrived");
}

/// The start went into the old connection, which a newer one replaced while it was being sent.
#[tokio::test(start_paused = true)]
async fn the_answer_of_a_newer_connection_is_no_receipt() {
    let host = Host::new();
    let machine = Uuid::new_v4();
    let mut old = answering(&host, machine, 9);
    let filler = || DaemonFrameDown::Features { off: Vec::new() };
    for _ in 0..4 {
        host.bus.command_daemon(machine, filler()).await.unwrap();
    }
    let spawn = Host::spawn(machine);
    let command_id = spawn.command_id;
    let request = host.start(spawn);
    while !host.waiters.contains_key(&command_id) {
        tokio::task::yield_now().await;
    }
    for _ in 0..9 {
        tokio::task::yield_now().await;
    }
    let mut new = answering(&host, machine, 9);
    while !matches!(old.recv().await, Some(DaemonFrameDown::Command { .. })) {}
    let result = request.await.unwrap();
    assert!(matches!(result, Err(LaunchError::Unconfirmed)), "{result:?}");
    assert!(new.try_recv().is_err(), "the start went to the old one");
}
