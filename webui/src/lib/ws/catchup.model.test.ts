import { describe, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import { StreamCatchUp } from './catchup';

const FIRST = 100;
const ev = (seq: number) => ({ type: 'text', content: '', ts: seq, seq }) as unknown as AgentEvent;

type Fetch = { events: AgentEvent[]; land: (e: AgentEvent[]) => void; fail: () => void };

/** One session on a server that keeps every event, and a page that shows them. */
class World {
	/** The last event the server has. */
	last = FIRST;
	/** The subscription is live: a new event reaches the page. */
	relayed = true;
	shown: number[] = [];
	fetches: Fetch[] = [];
	timers = new Map<number, () => void>();
	broken = '';
	page = new StreamCatchUp({
		cursor: () => this.shown.at(-1) ?? FIRST,
		fetchAfter: (_, after) => {
			const events: AgentEvent[] = [];
			// In any order: the newest first here.
			for (let seq = this.last; seq > after; seq--) events.push(ev(seq));
			// Settles at once when told to, so that a history runs without a clock.
			return {
				// biome-ignore lint/suspicious/noThenProperty: it stands in for a promise
				then: (land: Fetch['land'], fail: Fetch['fail']) => void this.fetches.push({ events, land, fail })
			} as unknown as Promise<AgentEvent[]>;
		},
		deliver: (_, e) => void this.shown.push(Number(e.seq)),
		recover: (_, after) => {
			// Loads everything after `after` again: what came before must be there.
			const before = this.shown.filter((seq) => seq <= after);
			if (before.length !== after - FIRST) this.broken = `reloads after ${after} only`;
			this.shown = [];
			for (let seq = FIRST + 1; seq <= this.last; seq++) this.shown.push(seq);
		}
	});

	publish(reaches = this.relayed) {
		const e = ev(++this.last);
		if (reaches && !this.page.hold('s', e)) this.shown.push(this.last);
	}

	readonly steps: Record<string, () => void> = {
		event: () => this.publish(),
		reconnect: () => {
			this.relayed = false;
			this.page.begin('s', false);
		},
		attached: () => {
			this.relayed = true;
			this.page.attached('s');
		},
		// The server dropped an event on its way and says so.
		resync: () => {
			if (!this.relayed) return;
			this.publish(false);
			this.page.begin('s');
		},
		'oldest fetch lands': () => this.settle(this.fetches.shift()),
		'newest fetch lands': () => this.settle(this.fetches.pop()),
		'fetch fails': () => this.fetches.shift()?.fail(),
		timeout: () => {
			for (const [id, fire] of [...this.timers]) if (this.timers.delete(id)) fire();
		}
	};

	settle(fetch?: Fetch) {
		fetch?.land(fetch.events);
	}

	/** Shown so far: every event from the first on, once, in order. */
	wrong() {
		return this.broken || this.shown.some((seq, i) => seq !== FIRST + 1 + i);
	}
}

/**
 * Whatever the order of new events, reconnects, late subscriptions, lost events, slow or failed
 * fetches and timeouts: the page never shows an event out of order, twice or after a gap, and once
 * everything has settled it shows them all. Bound: every history of six steps. Assumes that the
 * server stores an event before it relays it.
 */
describe('catching up', () => {
	it('shows every event once and in order, after any history', () => {
		const { setTimeout: realSet, clearTimeout: realClear } = globalThis;
		let world = new World();
		let ids = 0;
		globalThis.setTimeout = ((fire: () => void) => {
			world.timers.set(++ids, fire);
			return ids;
		}) as unknown as typeof setTimeout;
		globalThis.clearTimeout = ((id: number) => void world.timers.delete(id)) as typeof clearTimeout;
		const names = Object.keys(world.steps);
		const wrong: string[] = [];
		const length = 6;
		const cases = names.length ** length;
		try {
			for (let n = 0; n < cases && wrong.length < 5; n++) {
				world = new World();
				const history: string[] = [];
				for (let i = 0, rest = n; i < length; i++, rest = Math.floor(rest / names.length))
					history.push(names[rest % names.length]);
				let bad = false;
				for (const name of history) {
					world.steps[name]();
					bad = Boolean(world.wrong());
					if (bad) break;
				}
				if (!bad) {
					if (!world.relayed) world.steps.attached();
					while (world.fetches.length) world.steps['oldest fetch lands']();
					world.publish();
					bad = Boolean(world.wrong()) || world.shown.length !== world.last - FIRST;
				}
				if (bad) wrong.push(`${history.join(', ')}: ${world.broken || world.shown} of ${world.last}`);
			}
		} finally {
			globalThis.setTimeout = realSet;
			globalThis.clearTimeout = realClear;
		}
		expect(wrong).toEqual([]);
		console.info(`akashi: {"cases": ${cases}, "complete": true}`);
	});

	it('has nothing to fetch for a page without a cached or numbered event', () => {
		for (const [cursor, reloads] of [[null, []], [0, [0]], [-1, [0]], [1, []]] as const) {
			const seen: number[] = [];
			const got: number[] = [];
			const page = new StreamCatchUp({
				cursor: () => cursor,
				fetchAfter: () => new Promise(() => {}),
				deliver: (_, e) => void got.push(Number(e.seq)),
				recover: (_, after) => void seen.push(after)
			});
			page.cancel('s');
			page.begin('s');
			expect(seen).toEqual(reloads);
			expect(page.hold('s', ev(5))).toBe(cursor === 1);
			page.cancel('s');
			expect([page.hold('s', ev(6)), got]).toEqual([false, []]);
		}
	});
});
