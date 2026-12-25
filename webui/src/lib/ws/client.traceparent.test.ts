// @vitest-environment happy-dom
import { beforeAll, describe, expect, it, vi } from 'vitest';
import type { WsClient } from './client.svelte';

vi.mock('../otelExporter', () => ({
	OtlpJsonExporter: class {
		export(_spans: unknown[], done: (r: { code: number }) => void) {
			done({ code: 0 });
		}
		shutdown() {
			return Promise.resolve();
		}
		forceFlush() {
			return Promise.resolve();
		}
	}
}));

vi.stubGlobal('__CLIENT_VERSION__', '0.0.0-test');

const setConfig = (cfg: Record<string, unknown>) => Object.assign(window, { CCTUI_CONFIG: cfg });
const TRACEPARENT = /^00-([0-9a-f]{32})-([0-9a-f]{16})-01$/;

async function framesOf(run: (client: WsClient) => void): Promise<Record<string, unknown>[]> {
	const { LiveSocket } = await import('./socket.svelte');
	const { WsClient } = await import('./client.svelte');
	const frames: Record<string, unknown>[] = [];
	const send = vi.spyOn(LiveSocket.prototype, 'send').mockImplementation((frame) => {
		frames.push(frame);
		return true;
	});
	try {
		run(new WsClient());
	} finally {
		send.mockRestore();
	}
	return frames;
}

// Order matters: once enabled, the global provider stays for the file.
describe('telemetry off', () => {
	beforeAll(async () => {
		setConfig({ apiBase: 'https://api.test' });
		const { initTelemetry } = await import('../telemetry');
		await initTelemetry();
		// Loading the client takes seconds on a busy machine; not on a test's time.
		await import('./client.svelte');
	}, 60_000);

	it('sends message and permission frames without traceparent', async () => {
		const { traceSend, withUserSpan } = await import('../telemetry');
		const frames = await framesOf((client) => {
			traceSend('ui.message.send', {}, () => client.sendMessage('s-1', 'hi'));
			withUserSpan('ui.permission.respond', {}, () => client.respondPermission('s-1', 'r-1', true));
		});
		expect(frames.map((f) => f.type)).toEqual(['message', 'permission_response']);
		for (const frame of frames) expect(frame).not.toHaveProperty('traceparent');
	});
});

describe('telemetry on', () => {
	beforeAll(async () => {
		setConfig({ apiBase: 'https://api.test', otel: { endpoint: 'https://otel.test' } });
		const { initTelemetry } = await import('../telemetry');
		await initTelemetry();
	});

	it('stamps the sending span on message and permission frames', async () => {
		const { trace } = await import('@opentelemetry/api');
		const { traceSend, withUserSpan } = await import('../telemetry');
		const spans: { traceId: string; spanId: string }[] = [];
		const active = () => {
			const ctx = trace.getActiveSpan()?.spanContext();
			if (ctx) spans.push({ traceId: ctx.traceId, spanId: ctx.spanId });
		};
		const frames = await framesOf((client) => {
			traceSend('ui.message.send', {}, () => {
				active();
				return client.sendMessage('s-1', 'hi');
			});
			withUserSpan('ui.permission.respond', {}, () => {
				active();
				client.respondPermission('s-1', 'r-1', false);
			});
		});
		expect(frames.map((f) => f.type)).toEqual(['message', 'permission_response']);
		expect(spans).toHaveLength(2);
		frames.forEach((frame, i) => {
			const [, traceId, spanId] = TRACEPARENT.exec(String(frame.traceparent)) ?? [];
			expect({ traceId, spanId }).toEqual(spans[i]);
		});
	});

	it('leaves the traceparent off a frame sent outside any span', async () => {
		const [frame] = await framesOf((client) => client.sendMessage('s-1', 'retry'));
		expect(frame.type).toBe('message');
		expect(frame).not.toHaveProperty('traceparent');
	});
});
