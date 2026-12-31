/**
 * Every order in which one message can be sent, answered, lost and retried, searched until no new
 * state appears. Real tracker, model of the socket and the server.
 *
 * No result within 20 seconds means handed over, not delivered: the message stays until its result,
 * the transcript, or a day has passed.
 *
 * Assumes: an ack comes back on the socket its frame left on, so it dies with that socket; a
 * command's result reaches the client over any socket; Retry is offered on a failed message only.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { backoffDelay, DeliveryTracker } from './delivery';
import type { CommandOutcome } from './frames';

const SID = 'session';
const TS = 1;
const MAX_FRAMES = 5;

const realSet = globalThis.setTimeout;
const realClear = globalThis.clearTimeout;
let timers = new Map<number, { fn: () => void; ms: number }>();
let nextTimer = 0;
beforeAll(() => {
	globalThis.setTimeout = ((fn: () => void, ms: number) => {
		timers.set(++nextTimer, { fn, ms });
		return nextTimer;
	}) as unknown as typeof setTimeout;
	globalThis.clearTimeout = ((id: number) => void timers.delete(id)) as typeof clearTimeout;
});
afterAll(() => {
	globalThis.setTimeout = realSet;
	globalThis.clearTimeout = realClear;
});

class World {
	open = true;
	/** Correlation ids of every frame that left. */
	frames: string[] = [];
	/** The frame the server may still ack on the current socket. */
	unanswered: string | null = null;
	command: ((res: CommandOutcome) => void) | null = null;
	/** Frames since the user last asked for the message to be sent. */
	budget = 0;
	end: 'delivered' | 'cancelled' | null = null;
	turnIds = new Set<string | undefined>();
	/** The wait for a result that took longer than 20 seconds. */
	handed = false;
	unheard = false;
	tracker = new DeliveryTracker({
		sendMessage: (_id, _text, cid = '', _picks, turnId) => {
			if (!this.open) return false;
			this.frames.push(cid);
			this.unanswered = cid;
			this.budget += 1;
			this.turnIds.add(turnId);
			return true;
		},
		connect: () => {},
		forceReconnect: () => this.drop(),
		awaitCommand: (_id, ms) => {
			expect([20_000, 24 * 3600_000]).toContain(ms);
			this.handed = ms !== 20_000;
			const then = (settle: (res: CommandOutcome) => void) => {
				this.command = settle;
			};
			// biome-ignore lint/suspicious/noThenProperty: a promise would settle on a microtask, out of step with the search
			return { then } as never;
		}
	});

	drop() {
		this.open = false;
		this.unanswered = null;
	}

	get shown() {
		const { pending, retrying, failed } = this.tracker.deliverySnapshot(SID);
		if (failed.has(TS)) return 'failed';
		if (retrying.has(TS)) return 'retrying';
		return pending.has(TS) ? 'pending' : 'gone';
	}

	private ack(extra: { ok: boolean; command_id?: string }) {
		const client_msg_id = this.unanswered as string;
		this.unanswered = null;
		this.tracker.resolveAck({ client_msg_id, ...extra } as never);
	}

	private settle(res: CommandOutcome) {
		const cb = this.command;
		this.command = null;
		cb?.(res);
	}

	steps(): Record<string, () => void> {
		const out: Record<string, () => void> = {};
		if (this.open) out.drop = () => this.drop();
		else
			out.reconnect = () => {
				this.open = true;
				this.tracker.redispatchParked();
			};
		if (this.unanswered) {
			out.accepted = () => {
				if (!this.end) this.end = 'delivered';
				this.ack({ ok: true });
			};
			out.queued = () => this.ack({ ok: true, command_id: 'c' });
			out.refused = () => this.ack({ ok: false });
		}
		if (this.command) {
			out.done = () => {
				if (!this.end) this.end = 'delivered';
				this.settle({ ok: true });
			};
			out.unconfirmed = () => {
				if (this.handed) this.unheard = true;
				this.settle({ ok: false, timedOut: true });
			};
			out.seen = () => {
				if (!this.end) this.end = 'delivered';
				this.tracker.arrived(SID, [null, 'turn']);
			};
			out.rejected = () => this.settle({ ok: false, error: 'no' });
		}
		for (const [id, { fn }] of timers)
			out.timer = () => {
				timers.delete(id);
				fn();
			};
		if (this.shown === 'failed')
			out.retry = () => {
				this.budget = 0;
				this.unheard = false;
				this.tracker.retryNow(SID, TS);
			};
		if (!this.end)
			out.cancel = () => {
				this.end = 'cancelled';
				this.tracker.cancelSend(SID, TS);
			};
		return out;
	}

	/** Two worlds with the same key behave the same from here on. */
	get key() {
		return JSON.stringify([
			this.open,
			this.shown,
			this.budget,
			this.unanswered !== null,
			this.command !== null,
			this.command !== null && this.handed,
			this.unheard,
			timers.size,
			this.end
		]);
	}
}

function replay(path: string[]): World {
	timers = new Map();
	const world = new World();
	for (const step of path) {
		if (step === 'send') world.tracker.trackedSend(SID, 'hi', TS, undefined, 'turn');
		else if (step === 'send offline') {
			world.open = false;
			world.tracker.trackedSend(SID, 'hi', TS, undefined, 'turn');
		} else world.steps()[step]();
	}
	return world;
}

function check(world: World, before: { frames: number; end: World['end'] }) {
	// Delivered or taken back: forgotten, and never sent again.
	if (world.end) {
		expect(world.shown).toBe('gone');
		expect(timers.size).toBe(0);
		if (before.end) expect(world.frames.length).toBe(before.frames);
		return;
	}
	expect(world.shown).not.toBe('gone');
	// Never stuck: something will still happen by itself, or the user is offered Retry.
	const waits = timers.size + (world.command ? 1 : 0);
	expect(waits).toBe(world.shown === 'failed' ? 0 : 1);
	// Only frames that left count, and only five of them between two requests of the user.
	expect(world.budget).toBeLessThanOrEqual(MAX_FRAMES);
	const [timer] = timers.values();
	if (timer && world.shown === 'pending') expect(timer.ms).toBe(8000);
	if (timer && world.shown === 'retrying') {
		expect(timer.ms).toBeGreaterThanOrEqual(750);
		expect(timer.ms).toBeLessThanOrEqual(10_000);
	}
	if (world.shown === 'failed' && !world.unheard) expect(world.budget).toBe(MAX_FRAMES);
	const { handed } = world.tracker.deliverySnapshot(SID);
	expect(handed?.has(TS) ?? false).toBe(world.command !== null && world.handed);
	// The server can tell a repeat from a new message, the client an old ack from a new one.
	expect(new Set(world.frames).size).toBe(world.frames.length);
	if (world.frames.length) expect([...world.turnIds]).toEqual(['turn']);
}

describe('a message on its way', () => {
	it('is delivered once, or offered for retry, in every order of events', () => {
		const seen = new Set<string>();
		const queue: string[][] = [['send'], ['send offline']];
		let cases = 0;
		const ends = new Set<string>();
		for (let path = queue.shift(); path; path = queue.shift()) {
			const at = replay(path);
			const before = { frames: at.frames.length, end: at.end };
			for (const step of Object.keys(at.steps())) {
				const next = [...path, step];
				const world = replay(next);
				cases += 1;
				try {
					check(world, before);
				} catch (e) {
					throw new Error(`after ${next.join(' → ')}: ${(e as Error).message}`);
				}
				ends.add(world.end ?? world.shown);
				if (seen.has(world.key)) continue;
				seen.add(world.key);
				queue.push(next);
			}
		}
		expect([...ends].sort()).toEqual(['cancelled', 'delivered', 'failed', 'pending', 'retrying']);
		console.log(`akashi: {"cases": ${cases}, "complete": true}`);
	});

	it('waits longer after each failed attempt, within a quarter either way, up to 30 s', () => {
		for (let attempt = 1; attempt <= 12; attempt++) {
			const base = Math.min(30_000, 1000 * 2 ** (attempt - 1));
			for (let i = 0; i < 50; i++) {
				const ms = backoffDelay(attempt);
				expect(ms).toBeGreaterThanOrEqual(base * 0.75);
				expect(ms).toBeLessThanOrEqual(base * 1.25);
			}
		}
	});

	it('tells every open view, and forgets a whole session at once', () => {
		timers = new Map();
		const world = new World();
		const seen: number[] = [];
		const off = world.tracker.onDelivery(SID, (s) => seen.push(s.pending.size));
		expect(world.tracker.trackedSend(SID, 'a', 1)).toBe(true);
		world.tracker.trackedSend(SID, 'b', 2);
		world.tracker.clearDelivery(SID);
		expect(seen).toEqual([0, 1, 2, 0]);
		expect(timers.size).toBe(0);
		off();
		world.open = false;
		expect(world.tracker.trackedSend(SID, 'c', 3)).toBe(false);
		const { retrying } = world.tracker.deliverySnapshot(SID);
		expect(retrying.get(3)).toEqual({ attempt: 1, max: MAX_FRAMES });
		expect(seen).toHaveLength(4);
	});
});
