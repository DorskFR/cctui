// @vitest-environment happy-dom
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import type { ReadableSpan } from '@opentelemetry/sdk-trace-web';

const h = vi.hoisted(() => ({
	exporterLoaded: false,
	spans: [] as ReadableSpan[],
	headers: [] as Headers[]
}));

vi.mock('./otelExporter', () => {
	h.exporterLoaded = true;
	return {
		OtlpJsonExporter: class {
			export(spans: ReadableSpan[], done: (r: { code: number }) => void) {
				h.spans.push(...spans);
				done({ code: 0 });
			}
			shutdown() {
				return Promise.resolve();
			}
			forceFlush() {
				return Promise.resolve();
			}
		}
	};
});

vi.mock('./backendHealth.svelte', async (importOriginal) => ({
	...(await importOriginal<object>()),
	backendHealth: { reportFailure: () => {}, reportOk: () => {} }
}));

class FakeWebSocket {
	static readonly CONNECTING = 0;
	static readonly OPEN = 1;
	static readonly CLOSING = 2;
	static readonly CLOSED = 3;
	static all: FakeWebSocket[] = [];
	readyState = FakeWebSocket.CONNECTING;
	onopen: (() => void) | null = null;
	onclose: (() => void) | null = null;
	onmessage: ((ev: { data: unknown }) => void) | null = null;
	onerror: (() => void) | null = null;
	constructor(readonly url: string) {
		FakeWebSocket.all.push(this);
	}
	send() {}
	close() {
		this.readyState = FakeWebSocket.CLOSED;
	}
	open() {
		this.readyState = FakeWebSocket.OPEN;
		this.onopen?.();
	}
	drop() {
		this.readyState = FakeWebSocket.CLOSED;
		this.onclose?.();
	}
}

vi.stubGlobal('WebSocket', FakeWebSocket);
vi.stubGlobal('__CLIENT_VERSION__', '0.0.0-test');
vi.stubGlobal(
	'fetch',
	vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
		h.headers.push(new Headers(init?.headers));
		return Response.json({ state: 'accepted' });
	})
);

const setConfig = (cfg: Record<string, unknown>) => Object.assign(window, { CCTUI_CONFIG: cfg });
const TRACEPARENT = /^00-([0-9a-f]{32})-[0-9a-f]{16}-01$/;

async function liveSocket() {
	const { auth } = await import('./auth.svelte');
	const { LiveSocket } = await import('./ws/socket.svelte');
	auth.isAuthed = true;
	FakeWebSocket.all = [];
	return new LiveSocket({ onOpen: () => {}, onFrame: () => {} });
}

async function flushedSpans(name: string): Promise<ReadableSpan[]> {
	const { trace } = await import('@opentelemetry/api');
	const proxy = trace.getTracerProvider() as unknown as { getDelegate(): { forceFlush(): Promise<void> } };
	await proxy.getDelegate().forceFlush();
	return h.spans.filter((s) => s.name === name);
}

afterEach(() => {
	h.headers = [];
	h.spans = [];
});

// Order matters: once enabled, the fetch patch and global provider stay for the file.
describe('telemetry off', () => {
	beforeAll(async () => {
		setConfig({ apiBase: 'https://api.test' });
		const { initTelemetry } = await import('./telemetry');
		await initTelemetry();
	});

	it('sends /api fetches without traceparent', async () => {
		const { request } = await import('./api');
		const { apiBase } = await import('./config');
		await request(apiBase(), '/sessions');
		expect(h.headers).toHaveLength(1);
		expect(h.headers[0].has('traceparent')).toBe(false);
	});

	it('makes span helpers no-ops and loads no exporter', async () => {
		const { startSpan, traceSend, withUserSpan } = await import('./telemetry');
		expect(startSpan('ws.connect')).toBeNull();
		expect(traceSend('ui.message.send', {}, () => true)).toBe(true);
		expect(traceSend('ui.message.send', {}, () => false)).toBe(false);
		expect(withUserSpan('ui.x', {}, () => 7)).toBe(7);
		const s = await liveSocket();
		s.connect();
		FakeWebSocket.all[0].open();
		FakeWebSocket.all[0].drop();
		s.disconnect();
		expect(h.exporterLoaded).toBe(false);
	});
});

describe('telemetry on', () => {
	beforeAll(async () => {
		setConfig({ apiBase: 'https://api.test', otel: { endpoint: 'https://otel.test' } });
		const { initTelemetry } = await import('./telemetry');
		await initTelemetry();
	});

	it('adds a sampled traceparent to /api fetches', async () => {
		const { request } = await import('./api');
		const { apiBase } = await import('./config');
		await request(apiBase(), '/sessions');
		expect(h.headers).toHaveLength(1);
		expect(h.headers[0].get('traceparent')).toMatch(TRACEPARENT);
	});

	it('parents a follow-up POST under its ui.followup.launch span', async () => {
		const { request } = await import('./api');
		const { apiBase } = await import('./config');
		const { launchFollowup } = await import('./followup');
		const out = await launchFollowup('s-1', 'continue', 'cold', (id, body) =>
			request(apiBase(), `/sessions/${id}/followup`, { method: 'POST', body })
		);
		expect(out.status).toBe('accepted');
		const traceId = TRACEPARENT.exec(h.headers[0].get('traceparent') ?? '')?.[1];
		const [launch] = await flushedSpans('ui.followup.launch');
		expect(launch.spanContext().traceId).toBe(traceId);
		expect(launch.attributes).toMatchObject({ 'cctui.session_id': 's-1', 'cctui.followup.reason': 'cold' });
	});

	it('records whether a WebSocket send left the socket', async () => {
		const { traceSend } = await import('./telemetry');
		expect(traceSend('ui.message.send', { 'cctui.session_id': 's-1' }, () => false)).toBe(false);
		const [send] = await flushedSpans('ui.message.send');
		expect(send.attributes).toMatchObject({ 'cctui.session_id': 's-1', 'cctui.ws.sent': false });
	});

	it('spans each WebSocket dial with its reason, attempt and outcome', async () => {
		const { SpanStatusCode } = await import('@opentelemetry/api');
		const s = await liveSocket();
		s.connect();
		FakeWebSocket.all[0].open();
		FakeWebSocket.all[0].drop();
		s.resumeCheck();
		FakeWebSocket.all[1].drop();
		s.resumeCheck();
		FakeWebSocket.all[2].open();
		s.forceReconnect();
		s.disconnect();
		const dials = (await flushedSpans('ws.connect')).map((d) => ({
			reason: d.attributes['cctui.ws.reason'],
			attempt: d.attributes['cctui.ws.attempt'],
			outcome: d.attributes['cctui.ws.outcome'],
			failed: d.status.code === SpanStatusCode.ERROR
		}));
		expect(dials).toEqual([
			{ reason: 'initial', attempt: 1, outcome: 'open', failed: false },
			{ reason: 'resume', attempt: 1, outcome: 'closed', failed: true },
			{ reason: 'resume', attempt: 2, outcome: 'open', failed: false },
			{ reason: 'forced', attempt: 1, outcome: 'cancelled', failed: false }
		]);
	});
});
