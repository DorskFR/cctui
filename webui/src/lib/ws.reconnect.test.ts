// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { QueryClient } from '@tanstack/svelte-query';
import type { AgentEvent } from '@bindings/AgentEvent';
import { WsClient, type PermReq } from './ws.svelte';
import { auth } from './auth.svelte';
import { qk } from './queries/keys';
import { endpoints } from './queries/endpoints';
import { REPLAY_TIMEOUT_MS } from './ws/prompts';
import { CATCH_UP_TIMEOUT_MS } from './ws/catchup';

class FakeSocket {
	static OPEN = 1;
	readyState = 0;
	sent: Record<string, unknown>[] = [];
	onopen: (() => void) | null = null;
	onmessage: ((ev: { data: string }) => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	constructor() {
		sockets.push(this);
	}
	send(raw: string) {
		this.sent.push(JSON.parse(raw));
	}
	close() {
		this.readyState = 3;
		this.onclose?.();
	}
	deliver(obj: unknown) {
		this.onmessage?.({ data: JSON.stringify(obj) });
	}
	open() {
		this.readyState = 1;
		this.onopen?.();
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

const SID = 's1';
const ev = (seq: number): AgentEvent => ({ type: 'text', content: `e${seq}`, meta: false, ts: seq, seq }) as AgentEvent;
const OTHER = 's2';
const synced = { type: 'prompts_synced' };
const replayedFor = (session_id: string) => ({ type: 'prompts_replayed', session_id });
const perm = (request_id: string, session_id = SID) => ({
	type: 'permission_request',
	session_id,
	request_id,
	tool_name: 'Bash',
	description: 'run',
	input_preview: 'ls',
	options: []
});

const lastSocket = () => {
	const sock = sockets.at(-1);
	if (!sock) throw new Error('no socket dialled');
	return sock;
};

function setup(cached: AgentEvent[] | null = [ev(100)]) {
	const qc = new QueryClient();
	if (cached) qc.setQueryData(qk.conversation(SID), cached);
	const c = new WsClient();
	c.bindQueryClient(qc);
	c.connect();
	lastSocket().open();
	lastSocket().deliver(synced);
	c.subscribe(SID);
	const reconnect = () => {
		c.forceReconnect();
		const sock = lastSocket();
		sock.open();
		return sock;
	};
	return { c, qc, sock: lastSocket(), reconnect };
}

const flush = async () => {
	for (let i = 0; i < 4; i++) await Promise.resolve();
};

describe('reconnect catch-up', () => {
	it('fetches the events missed while the socket was down and delivers them before live ones', async () => {
		let land!: (evs: AgentEvent[]) => void;
		const fetch = vi
			.spyOn(endpoints, 'conversation')
			.mockImplementation(() => new Promise((res) => (land = res)));
		const { c, reconnect } = setup();
		const seen: (number | null | undefined)[] = [];
		c.onStream(SID, (e) => seen.push(e.seq));
		const sock = reconnect();
		sock.deliver(replayedFor(SID));
		expect(fetch).toHaveBeenCalledWith(SID, { after: 100 });
		sock.deliver({ type: 'stream', session_id: SID, data: ev(121) });
		expect(seen).toEqual([]);
		land([ev(101), ev(120)]);
		await flush();
		expect(seen).toEqual([101, 120, 121]);
	});

	it('does not fetch on the first open', () => {
		const fetch = vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		setup();
		expect(fetch).not.toHaveBeenCalled();
	});

	it('leaves a session with no cached conversation to its query', () => {
		const fetch = vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { reconnect } = setup(null);
		const sock = reconnect();
		expect(fetch).not.toHaveBeenCalled();
		expect(sock.sent).toContainEqual({ type: 'subscribe', session_id: SID });
	});

	it('rewinds the cache to the cursor when the catch-up fetch fails', async () => {
		vi.spyOn(endpoints, 'conversation').mockRejectedValue(new Error('offline'));
		const { qc, reconnect } = setup();
		const sock = reconnect();
		sock.deliver(replayedFor(SID));
		sock.deliver({ type: 'stream', session_id: SID, data: ev(121) });
		await flush();
		expect(qc.getQueryState(qk.conversation(SID))?.isInvalidated).toBe(true);
	});
});

describe('reconnect subscribe-attach race', () => {
	it('fetches only once the server has attached the subscription', () => {
		const fetch = vi.spyOn(endpoints, 'conversation').mockReturnValue(new Promise(() => {}));
		const { reconnect } = setup();
		const sock = reconnect();
		expect(sock.sent).toContainEqual({ type: 'subscribe', session_id: SID });
		expect(fetch).not.toHaveBeenCalled();
		sock.deliver(replayedFor(SID));
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(fetch).toHaveBeenCalledWith(SID, { after: 100 });
	});

	it('an event relayed right after the attach is held and delivered once, after the gap', async () => {
		let land!: (evs: AgentEvent[]) => void;
		vi.spyOn(endpoints, 'conversation').mockImplementation(() => new Promise((res) => (land = res)));
		const { c, reconnect } = setup();
		const seen: (number | null | undefined)[] = [];
		c.onStream(SID, (e) => seen.push(e.seq));
		const sock = reconnect();
		sock.deliver(replayedFor(SID));
		sock.deliver({ type: 'stream', session_id: SID, data: ev(102) });
		land([ev(101), ev(102)]);
		await flush();
		expect(seen).toEqual([101, 102]);
	});

	it('a resync while waiting for the attach still waits for it', () => {
		const fetch = vi.spyOn(endpoints, 'conversation').mockReturnValue(new Promise(() => {}));
		const { reconnect } = setup();
		const sock = reconnect();
		sock.deliver({ type: 'resync', session_id: SID });
		expect(fetch).not.toHaveBeenCalled();
		sock.deliver(replayedFor(SID));
		expect(fetch).toHaveBeenCalledTimes(1);
	});

	it('rewinds to the cursor when the subscription never attaches', () => {
		const fetch = vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { qc, reconnect } = setup();
		reconnect();
		vi.advanceTimersByTime(CATCH_UP_TIMEOUT_MS);
		expect(fetch).not.toHaveBeenCalled();
		expect(qc.getQueryState(qk.conversation(SID))?.isInvalidated).toBe(true);
	});
});

describe('reconnect sync of sessions the tab is not subscribed to', () => {
	const held = (c: WsClient, sid: string) => {
		let ids: string[] = [];
		c.onPerms(sid, (l) => (ids = l.map((p: PermReq) => p.request_id)))();
		return ids;
	};

	it('clears the prompts settled while the socket was down', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver(perm('gone', OTHER));
		sock.deliver({ type: 'ask_question', session_id: OTHER, question: 'Q?' });
		sock.deliver({ type: 'plan_request', session_id: OTHER, plan: 'P' });
		let ask: unknown = 'unset';
		let plan: unknown = 'unset';
		c.onAsk(OTHER, (a) => (ask = a));
		c.onPlan(OTHER, (p) => (plan = p));
		expect(c.pendingCount(OTHER)).toBe(1);
		reconnect().deliver(synced);
		expect(c.pendingCount(OTHER)).toBe(0);
		expect(ask).toBeNull();
		expect(plan).toBeNull();
	});

	it('shows the prompts raised while the socket was down', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, reconnect } = setup();
		const next = reconnect();
		next.deliver(perm('new', OTHER));
		next.deliver({ type: 'ask_question', session_id: OTHER, question: 'Q?' });
		next.deliver(synced);
		expect(held(c, OTHER)).toEqual(['new']);
		let ask: unknown = null;
		c.onAsk(OTHER, (a) => (ask = a));
		expect(ask).toEqual({ question: 'Q?', questions: null, preamble: null, replayed: true });
	});

	it('keeps a still-pending prompt without it blinking out', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver(perm('kept', OTHER));
		const emitted: string[][] = [];
		c.onPerms(OTHER, (l) => emitted.push(l.map((p: PermReq) => p.request_id)));
		const next = reconnect();
		next.deliver(perm('kept', OTHER));
		next.deliver(synced);
		expect(emitted).toEqual([['kept']]);
	});

	it('a resolution relayed after the snapshot still clears its prompt', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, reconnect } = setup();
		const next = reconnect();
		next.deliver(perm('x', OTHER));
		next.deliver(synced);
		expect(c.pendingCount(OTHER)).toBe(1);
		next.deliver({ type: 'permission_resolved', session_id: OTHER, request_id: 'x' });
		expect(c.pendingCount(OTHER)).toBe(0);
	});

	it('only adds what came when prompts_synced never does', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver(perm('old', OTHER));
		reconnect().deliver(perm('new', OTHER));
		vi.advanceTimersByTime(REPLAY_TIMEOUT_MS);
		expect(held(c, OTHER)).toEqual(['old', 'new']);
	});

	it('leaves a subscribed session to its own replay', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver(perm('a'));
		const next = reconnect();
		next.deliver(synced);
		expect(c.pendingCount(SID)).toBe(1);
		next.deliver(perm('a'));
		next.deliver(perm('b'));
		next.deliver(replayedFor(SID));
		expect(held(c, SID)).toEqual(['a', 'b']);
	});

	it('refreshes the session list after a reconnect, not on the first open', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, reconnect } = setup();
		vi.advanceTimersByTime(2000);
		const tick = c.changeTick;
		reconnect().deliver(synced);
		vi.advanceTimersByTime(2000);
		expect(c.changeTick).toBe(tick + 1);
	});
});

describe('reconnect prompt reconciliation', () => {
	const replayed = { type: 'prompts_replayed', session_id: SID };

	it('swaps the held permissions for the replayed set without emptying them first', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver(perm('gone'));
		sock.deliver(perm('kept'));
		const emitted: string[][] = [];
		c.onPerms(SID, (l) => emitted.push(l.map((p: PermReq) => p.request_id)));
		const next = reconnect();
		next.deliver(perm('kept'));
		next.deliver(perm('new'));
		expect(emitted.at(-1)).toEqual(['gone', 'kept']);
		next.deliver(replayed);
		expect(emitted.slice(1)).toEqual([['kept', 'new']]);
		expect(c.pendingCount(SID)).toBe(2);
	});

	it('keeps a still-pending ask and plan through the reconnect', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver({ type: 'ask_question', session_id: SID, question: 'Q?' });
		sock.deliver({ type: 'plan_request', session_id: SID, plan: 'P' });
		const asks: unknown[] = [];
		const plans: unknown[] = [];
		c.onAsk(SID, (a) => asks.push(a));
		c.onPlan(SID, (p) => plans.push(p));
		const next = reconnect();
		next.deliver({ type: 'ask_question', session_id: SID, question: 'Q?' });
		next.deliver({ type: 'plan_request', session_id: SID, plan: 'P' });
		next.deliver(replayed);
		expect(asks).not.toContainEqual(null);
		expect(plans).not.toContainEqual(null);
		expect(asks.at(-1)).toEqual({ question: 'Q?', questions: null, preamble: null, replayed: true });
	});

	it('drops an ask and a plan the replay does not re-send', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver({ type: 'ask_question', session_id: SID, question: 'Q?' });
		sock.deliver({ type: 'plan_request', session_id: SID, plan: 'P' });
		const asks: unknown[] = [];
		const plans: unknown[] = [];
		c.onAsk(SID, (a) => asks.push(a));
		c.onPlan(SID, (p) => plans.push(p));
		reconnect().deliver(replayed);
		expect(asks.at(-1)).toBeNull();
		expect(plans.at(-1)).toBeNull();
	});

	it('applies what was replayed when prompts_replayed never comes', () => {
		vi.spyOn(endpoints, 'conversation').mockResolvedValue([]);
		const { c, sock, reconnect } = setup();
		sock.deliver(perm('gone'));
		reconnect().deliver(perm('kept'));
		expect(c.pendingCount(SID)).toBe(1);
		vi.advanceTimersByTime(REPLAY_TIMEOUT_MS);
		let perms: PermReq[] = [];
		c.onPerms(SID, (l) => (perms = l));
		expect(perms.map((p) => p.request_id)).toEqual(['kept']);
	});
});
