//! Its own binary: it edits the environment and installs the global subscriber.
#![allow(unsafe_code)]

use cctui_daemon::adapter_runtime::command_span;
use cctui_proto::adapter::AdapterCommand;

fn kill() -> AdapterCommand {
    serde_json::from_str(r#"{"kind":"kill","local_id":"s1"}"#).expect("command parses")
}

#[tokio::test(flavor = "multi_thread")]
async fn export_starts_only_when_the_otel_env_configures_it() {
    cctui_daemon::install_crypto_provider();
    let otel: Vec<String> =
        std::env::vars().map(|(key, _)| key).filter(|key| key.starts_with("OTEL_")).collect();
    // SAFETY: the only test of this binary; nothing else reads the environment.
    unsafe {
        for key in otel {
            std::env::remove_var(key);
        }
        std::env::remove_var("TASK_PAYLOAD_JSON");
        std::env::remove_var("RUST_LOG");
    }
    let off = cctui_daemon::telemetry::init();
    assert!(!off.exporting(), "no endpoint, no exporter");
    assert!(!cctui_telemetry::enabled());
    assert!(command_span("codex", &kill(), None).is_none(), "commands open no span");
    drop(off);

    // SAFETY: as above.
    unsafe {
        std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:9");
    }
    let on = cctui_daemon::telemetry::init();
    assert!(on.exporting(), "the endpoint starts the exporter");
    assert!(cctui_telemetry::enabled());
    assert!(!command_span("codex", &kill(), None).is_none(), "commands are spanned");
    drop(on);
    assert!(!cctui_telemetry::enabled());
}
