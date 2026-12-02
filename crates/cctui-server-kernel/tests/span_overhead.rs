//! Cost of one `#[tracing::instrument(target = "otel", skip_all, ...)]` span,
//! the shape every server handler uses, with the exporter off and on.
//!
//! `cargo test --release -p cctui-server-kernel --test span_overhead -- --ignored --nocapture`

use std::hint::black_box;
use std::time::{Duration, Instant};

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SdkTracerProvider, SpanData, SpanExporter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};
use uuid::Uuid;

const ITERS: u32 = 200_000;

#[derive(Debug)]
struct Discard;

impl SpanExporter for Discard {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        drop(batch);
        std::future::ready(Ok(()))
    }
}

async fn plain(id: Uuid) -> u128 {
    black_box(id.as_u128())
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "handler", session_id = %id))]
async fn handler(id: Uuid) -> u128 {
    black_box(id.as_u128())
}

fn run<F: Future<Output = u128>>(call: impl Fn(Uuid) -> F) -> Duration {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let id = Uuid::new_v4();
    rt.block_on(async {
        for _ in 0..ITERS / 10 {
            black_box(call(id).await);
        }
        let start = Instant::now();
        for _ in 0..ITERS {
            black_box(call(id).await);
        }
        start.elapsed() / ITERS
    })
}

const SERVER_FILTER: &str = "cctui_server=info,sqlx::query=warn";

fn exporter_off(filter: &str) -> impl tracing::Subscriber + for<'a> LookupSpan<'a> + Send + Sync {
    tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::sink)
            .with_filter(EnvFilter::new(filter)),
    )
}

fn exporter_on(provider: &SdkTracerProvider) -> impl tracing::Subscriber + Send + Sync {
    exporter_off(SERVER_FILTER).with(
        tracing_opentelemetry::layer()
            .with_tracer(provider.tracer("span-overhead"))
            .with_filter(EnvFilter::new(format!("{SERVER_FILTER},otel=info"))),
    )
}

#[test]
#[ignore = "timing benchmark: run with --release --ignored --nocapture"]
fn span_overhead() {
    let baseline = run(plain);
    let no_subscriber = run(handler);
    let off = tracing::subscriber::with_default(exporter_off(SERVER_FILTER), || run(handler));
    let off_verbose = tracing::subscriber::with_default(exporter_off("info"), || run(handler));
    let provider = SdkTracerProvider::builder().with_simple_exporter(Discard).build();
    let on = tracing::subscriber::with_default(exporter_on(&provider), || run(handler));
    provider.shutdown().unwrap();

    println!("per call over {ITERS} calls:");
    println!("  plain async fn, no span               {:>6} ns", baseline.as_nanos());
    println!("  instrumented, no subscriber           {:>6} ns", no_subscriber.as_nanos());
    println!("  instrumented, exporter off            {:>6} ns", off.as_nanos());
    println!("  instrumented, exporter off, RUST_LOG=info {:>2} ns", off_verbose.as_nanos());
    println!("  instrumented, exporter on, 100% sampled {:>4} ns", on.as_nanos());
    assert!(on >= off);
}
