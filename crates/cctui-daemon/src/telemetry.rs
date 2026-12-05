//! Trace export: OTLP when the `OTEL_*` env configures it, off otherwise.

/// `codex_app_server_stderr` is its own target, outside the `cctui_daemon`
/// tree, so journald keeps codex's stderr.
const LOG_FILTER: &str = "cctui_daemon=info,codex_app_server_stderr=info";

/// Installs the tracing subscriber and, when configured, the OTLP exporter.
pub fn init() -> cctui_telemetry::TelemetryGuard {
    cctui_telemetry::init(
        service_name(|key| std::env::var(key).ok()),
        env!("CARGO_PKG_VERSION"),
        LOG_FILTER,
    )
}

/// `cctui-worker` on a dispatched worker, else `cctui-daemon`.
/// `OTEL_SERVICE_NAME` overrides both.
#[must_use]
pub fn service_name(var: impl Fn(&str) -> Option<String>) -> &'static str {
    if var("TASK_PAYLOAD_JSON").is_some_and(|payload| !payload.is_empty()) {
        "cctui-worker"
    } else {
        "cctui-daemon"
    }
}

#[cfg(test)]
mod tests {
    use super::service_name;

    #[test]
    fn a_dispatched_worker_reports_as_cctui_worker() {
        assert_eq!(service_name(|_| None), "cctui-daemon");
        assert_eq!(service_name(|_| Some(String::new())), "cctui-daemon");
        let worker = |key: &str| (key == "TASK_PAYLOAD_JSON").then(|| "{}".to_owned());
        assert_eq!(service_name(worker), "cctui-worker");
    }
}
