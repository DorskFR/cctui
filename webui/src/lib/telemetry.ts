import type { Attributes, Span, Tracer } from '@opentelemetry/api';
import { apiBase, apiOrigin, otelConfig, type OtelConfig } from './config';
import { hasFeature } from './features.svelte';
import { bootCapabilities, onCapabilities } from './workspaceSupport';

type Otel = typeof import('@opentelemetry/api');

let otel: { api: Otel; tracer: Tracer } | null = null;
let starting: Promise<void> | null = null;

export function tracesUrl(endpoint: string): string {
	const base = endpoint.replace(/\/+$/, '');
	return base.endsWith('/v1/traces') ? base : `${base}/v1/traces`;
}

const escapeRe = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

const URL_ATTRS = ['url.full', 'http.url'] as const;

/** Drops the query and fragment: search routes carry user text in `?q=`. */
export function redactUrl(raw: string): string {
	try {
		const u = new URL(raw, window.location.href);
		return `${u.origin}${u.pathname}`;
	} catch {
		return raw.split(/[?#]/, 1)[0];
	}
}

export function redactSpanUrls(span: Span): void {
	const attrs = (span as unknown as { attributes?: Attributes }).attributes;
	for (const key of URL_ATTRS) {
		const v = attrs?.[key];
		if (typeof v === 'string') span.setAttribute(key, redactUrl(v));
	}
}

/** Starts browser tracing when `CCTUI_CONFIG.otel` is set; otherwise loads nothing. */
export function initTelemetry(): Promise<void> {
	const cfg = otelConfig();
	if (!cfg) return Promise.resolve();
	starting ??= relayAllowed(cfg)
		.then((allowed) => (allowed ? start(cfg) : undefined))
		.catch((e) => console.warn('telemetry disabled:', e));
	return starting;
}

/** This server's own relay is unmounted with `observability` off; an external
 *  collector is not ours to gate. Signed out the feature list is unreadable, so
 *  the decision waits for the list sign-in reads. */
async function relayAllowed(cfg: OtelConfig): Promise<boolean> {
	const target = new URL(tracesUrl(cfg.endpoint), window.location.href);
	const relay = new URL(`${apiBase()}/otlp/v1/traces`, window.location.href);
	if (target.origin !== relay.origin || target.pathname !== relay.pathname) return true;
	let unsubscribe = () => {};
	const answered = new Promise<unknown>((resolve) => {
		unsubscribe = onCapabilities(resolve);
	});
	try {
		if (!(await bootCapabilities())) await answered;
	} finally {
		unsubscribe();
	}
	return hasFeature('observability');
}

async function start(cfg: OtelConfig) {
	const [api, sdk, core, resources, exporter, instrumentation, fetchInstr] = await Promise.all([
		import('@opentelemetry/api'),
		import('@opentelemetry/sdk-trace'),
		import('@opentelemetry/core'),
		import('@opentelemetry/resources'),
		import('./otelExporter'),
		import('@opentelemetry/instrumentation'),
		import('@opentelemetry/instrumentation-fetch')
	]);
	const url = new URL(tracesUrl(cfg.endpoint), window.location.href).toString();
	const provider = new sdk.TracerProvider({
		resource: resources.resourceFromAttributes({
			'service.name': cfg.serviceName ?? 'cctui-webui',
			'service.version': __CLIENT_VERSION__
		}),
		sampler: new sdk.ParentBasedSampler({ root: new sdk.TraceIdRatioBasedSampler(cfg.sampleRatio ?? 1) }),
		spanProcessors: [new sdk.BatchSpanProcessor({ exporter: new exporter.OtlpJsonExporter(url) })]
	});
	api.trace.setGlobalTracerProvider(provider);
	api.propagation.setGlobalPropagator(new core.W3CTraceContextPropagator());
	api.context.setGlobalContextManager(new sdk.StackContextManager().enable());
	instrumentation.registerInstrumentations({
		tracerProvider: provider,
		instrumentations: [
			new fetchInstr.FetchInstrumentation({
				propagateTraceHeaderCorsUrls: [new RegExp(`^${escapeRe(apiOrigin())}/`)],
				ignoreUrls: [url, /\/(stream|sse)(\?|$)/],
				clearTimingResources: true,
				applyCustomAttributesOnSpan: redactSpanUrls
			})
		]
	});
	otel = { api, tracer: api.trace.getTracer('cctui-webui') };
}

export interface SpanHandle {
	setAttributes(attrs: Attributes): void;
	end(error?: string): void;
}

export function startSpan(name: string, attrs: Attributes = {}): SpanHandle | null {
	if (!otel) return null;
	const { api, tracer } = otel;
	const span = tracer.startSpan(name, { attributes: attrs });
	return {
		setAttributes: (a) => void span.setAttributes(a),
		end(error) {
			if (error !== undefined) span.setStatus({ code: api.SpanStatusCode.ERROR, message: error });
			span.end();
		}
	};
}

/** Spans a WebSocket send, active while `send` runs so its frame can carry the
 *  span's `traceparent`; a frame parked for reconnect is not a failure. */
export function traceSend(name: string, attrs: Attributes, send: () => boolean): boolean {
	if (!otel) return send();
	return otel.tracer.startActiveSpan(name, { attributes: attrs }, (span) => {
		try {
			const sent = send();
			span.setAttribute('cctui.ws.sent', sent);
			return sent;
		} finally {
			span.end();
		}
	});
}

/** The W3C `traceparent` of the active span, for frames fetch instrumentation
 *  does not see; undefined with telemetry off or no active span. */
export function activeTraceparent(): string | undefined {
	if (!otel) return undefined;
	const carrier: Record<string, string> = {};
	otel.api.propagation.inject(otel.api.context.active(), carrier);
	return carrier.traceparent;
}

/** Runs `fn` inside an active span so the fetches it issues become children.
 *  The context only survives synchronous code: requests must be started before
 *  `fn`'s first `await`. Without telemetry this is just `fn()`. */
export function withUserSpan<T>(name: string, attrs: Attributes, fn: () => T): T {
	if (!otel) return fn();
	const { api, tracer } = otel;
	return tracer.startActiveSpan(name, { attributes: attrs }, (span) => {
		const fail = (e: unknown) => {
			span.setStatus({ code: api.SpanStatusCode.ERROR });
			span.end();
			throw e;
		};
		let out: T;
		try {
			out = fn();
		} catch (e) {
			return fail(e);
		}
		if (out instanceof Promise) {
			return out.then((v) => {
				span.end();
				return v;
			}, fail) as T;
		}
		span.end();
		return out;
	});
}
