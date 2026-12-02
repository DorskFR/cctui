// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { QueryClient } from '@tanstack/svelte-query';
import { WsClient } from './ws.svelte';
import { auth } from './auth.svelte';
import type { AgentEvent } from '@bindings/AgentEvent';
import { qk } from './queries/keys';
import { endpoints } from './queries/endpoints';

class FakeSocket {
	static OPEN = 1;
	readyState = 0;
	onopen: (() => void) | null = null;
	onmessage: ((ev: { data: string }) => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	constructor() {
		sockets.push(this);
	}
	send() {}
	close() {
		this.readyState = 3;
		this.onclose?.();
	}
	deliver(obj: unknown) {
		this.onmessage?.({ data: JSON.stringify(obj) });
	}
}

let sockets: FakeSocket[] = [];
let realWs: unknown;

beforeEach(() => {
	sockets = [];
	realWs = (globalThis as Record<string, unknown>).WebSocket;
	(globalThis as Record<string, unknown>).WebSocket = FakeSocket;
	auth.isAuthed = true;
	vi.useFakeTimers();
});

afterEach(() => {
	vi.useRealTimers();
	vi.restoreAllMocks();
	(globalThis as Record<string, unknown>).WebSocket = realWs;
});

const ev = (seq: number): AgentEvent => ({ type: 'text', content: `e${seq}`, meta: false, ts: seq, seq }) as AgentEvent;

const flush = async () => {
	for (let i = 0; i < 4; i++) await Promise.resolve();
};

function setup() {
	const qc = new QueryClient();
	qc.setQueryData(qk.conversation('s1'), [ev(100)]);
	qc.setQueryData(qk.conversation('s2'), [ev(50)]);
	qc.setQueryData(qk.sessions(false), { sessions: [] });
	const c = new WsClient();
	c.bindQueryClient(qc);
	c.connect();
	const sock = sockets.at(-1)!;
	sock.readyState = 1;
	sock.onopen?.();
	const stale = (key: readonly unknown[]) => qc.getQueryState(key)?.isInvalidated;
	return { c, sock, stale };
}

describe('resync frame', () => {
	it('catches a subscribed session up from its cursor instead of refetching it', async () => {
		let land!: (evs: AgentEvent[]) => void;
		const fetch = vi
			.spyOn(endpoints, 'conversation')
			.mockImplementation(() => new Promise((res) => (land = res)));
		const { c, sock, stale } = setup();
		c.subscribe('s1');
		const seen: (number | null | undefined)[] = [];
		c.onStream('s1', (e) => seen.push(e.seq));
		sock.deliver({ type: 'resync', session_id: 's1' });
		expect(fetch).toHaveBeenCalledWith('s1', { after: 100 });
		sock.deliver({ type: 'stream', session_id: 's1', data: ev(121) });
		expect(seen).toEqual([]);
		land([ev(101), ev(121)]);
		await flush();
		expect(seen).toEqual([101, 121]);
		expect(stale(qk.conversation('s1'))).toBe(false);
	});

	it('invalidates a named conversation nobody is subscribed to', () => {
		const fetch = vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { sock, stale } = setup();
		sock.deliver({ type: 'resync', session_id: 's1' });
		expect(fetch).not.toHaveBeenCalled();
		expect(stale(qk.conversation('s1'))).toBe(true);
		expect(stale(qk.conversation('s2'))).toBe(false);
		expect(stale(qk.sessions(false))).toBe(false);
	});

	it('without a session catches up the subscribed ones and invalidates the rest and the list', () => {
		const fetch = vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, stale } = setup();
		c.subscribe('s1');
		const tick = c.changeTick;
		sock.deliver({ type: 'resync' });
		expect(fetch).toHaveBeenCalledWith('s1', { after: 100 });
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(stale(qk.conversation('s1'))).toBe(false);
		expect(stale(qk.conversation('s2'))).toBe(true);
		expect(stale(qk.sessions(false))).toBe(true);
		vi.advanceTimersByTime(2000);
		expect(c.changeTick).toBe(tick + 1);
	});
});
