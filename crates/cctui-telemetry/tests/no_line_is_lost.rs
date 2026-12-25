//! A process of its own: the loss needs one subscriber only, and other tests
//! of a binary install theirs beside it.

use std::process::Command;

use tracing::callsite::Callsite;

const LINES: usize = 10;
const CHILD: &str = "CCTUI_LOG_CHILD";

/// Asks the filters before each line, as the `log` bridge does, and sends no event for it.
fn write_lines_after_questions() {
    let question = tracing::callsite! {
        name: "question",
        kind: tracing::metadata::Kind::EVENT,
        target: "library",
        level: tracing::Level::DEBUG,
        fields: message
    };
    for _ in 0..LINES {
        let _answer = tracing::dispatcher::get_default(|d| d.enabled(question.metadata()));
        tracing::info!(target: "app", "a line");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn with_export_and_a_debug_directive_every_line_is_written() {
    if std::env::var_os(CHILD).is_some() {
        cctui_tls::install_crypto_provider();
        let _guard = cctui_telemetry::init("test", "0.0.0", "info");
        write_lines_after_questions();
        return;
    }
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "with_export_and_a_debug_directive_every_line_is_written", "--nocapture"])
        .env(CHILD, "1")
        .env("RUST_LOG", "app=info,voice=debug")
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:9")
        .env_remove("OTEL_SDK_DISABLED")
        .output()
        .unwrap();
    let written = String::from_utf8_lossy(&child.stdout);
    let errors = String::from_utf8_lossy(&child.stderr);
    assert_eq!(written.matches("a line").count(), LINES, "{written}{errors}");
}
