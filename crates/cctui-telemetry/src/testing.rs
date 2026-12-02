//! Span capture for tests of crates that do not depend on the otel SDK.
use std::sync::{Arc, Mutex, PoisonError};

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SdkTracerProvider, SpanData, SpanExporter};
use tracing_subscriber::layer::SubscriberExt;

/// A finished span, ids as lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedSpan {
    pub name: String,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: String,
    pub remote_parent: bool,
}

#[derive(Debug, Default, Clone)]
struct Sink(Arc<Mutex<Vec<SpanData>>>);

impl SpanExporter for Sink {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).extend(batch);
        std::future::ready(Ok(()))
    }
}

/// Runs `f` under a thread-local subscriber whose otel layer records every
/// span closed before `f` returns.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<CapturedSpan>) {
    let sink = Sink::default();
    let provider = SdkTracerProvider::builder().with_simple_exporter(sink.clone()).build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("capture")));
    let out = tracing::subscriber::with_default(subscriber, f);
    let spans = std::mem::take(&mut *sink.0.lock().unwrap_or_else(PoisonError::into_inner));
    let spans = spans
        .into_iter()
        .map(|s| CapturedSpan {
            name: s.name.into_owned(),
            trace_id: s.span_context.trace_id().to_string(),
            span_id: s.span_context.span_id().to_string(),
            parent_span_id: s.parent_span_id.to_string(),
            remote_parent: s.parent_span_is_remote,
        })
        .collect();
    (out, spans)
}
