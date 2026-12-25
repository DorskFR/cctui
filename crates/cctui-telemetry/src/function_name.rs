use std::time::Duration;

use opentelemetry::{Key, KeyValue, Value};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SpanData, SpanExporter};

const FUNCTION: Key = Key::from_static_str("code.function.name");
const TARGET: Key = Key::from_static_str("target");

/// Exports the name of an `#[instrument(target = "otel")]` span as its
/// `code.function.name`. A span named otherwise than its function sets the
/// field itself, and that value wins.
#[derive(Debug)]
pub struct NameFunctions<E>(pub E);

fn name_function(span: &mut SpanData) {
    let is = |key: &Key| span.attributes.iter().find(|kv| kv.key == *key).map(|kv| &kv.value);
    if is(&FUNCTION).is_none() && is(&TARGET).is_some_and(|target| target.as_str() == "otel") {
        let name = Value::from(span.name.clone());
        span.attributes.push(KeyValue::new(FUNCTION, name));
    }
}

impl<E: SpanExporter> SpanExporter for NameFunctions<E> {
    fn export(&self, mut batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        batch.iter_mut().for_each(name_function);
        self.0.export(batch)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.0.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.0.set_resource(resource);
    }
}
