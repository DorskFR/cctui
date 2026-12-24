import { describe, expect, it } from 'vitest';
import type { ServerEvent } from '@bindings/ServerEvent';
import { LivePrompts, REPLAY_TIMEOUT_MS } from './prompts';

const SESSIONS = ['open', 'elsewhere'] as const;
type Sid = (typeof SESSIONS)[number];

/** What waits for the user: the id of a permission request and of a question. */
type Waiting = { perm: number; ask: number };
const none = (): Waiting => ({ perm: 0, ask: 0 });
/** The ids the page shows of each kind. */
type Shown = Record<Sid, Record<keyof Waiting, number[]>>;
const nothing = (): Shown => ({ open: { perm: [], ask: [] }, elsewhere: { perm: [], ask: [] } });

/** A server with one open session and one the page only lists, and the page. */
class World {
	truth: Record<Sid, Waiting> = { open: none(), elsewhere: none() };
	/** Sent and not yet read by the page, in order. */
	wire: ServerEvent[] = [];
	/** What the page's listeners were told last. */
	shown = nothing();
	timers = new Map<number, () => void>();
	timedOut = false;
	private ids = 0;
	page = new LivePrompts({ emitListPatch: () => {}, markListDirty: () => {} });

	constructor() {
		for (const sid of SESSIONS) {
			this.page.onPerms(sid, (list) => (this.shown[sid].perm = list.map((p) => Number(p.request_id))));
			this.page.onAsk(sid, (ask) => (this.shown[sid].ask = ask ? [Number(ask.question)] : []));
		}
	}

	private send(frame: object) {
		this.wire.push(frame as ServerEvent);
	}
	private request(sid: Sid, kind: keyof Waiting) {
		const id = String(this.truth[sid][kind]);
		if (kind === 'perm') this.send({ type: 'permission_request', session_id: sid, request_id: id });
		else this.send({ type: 'ask_question', session_id: sid, question: id });
	}
	/** Raises a prompt, or settles the one that waits. */
	toggle(sid: Sid, kind: keyof Waiting) {
		const waiting = this.truth[sid];
		if (!waiting[kind]) {
			waiting[kind] = ++this.ids;
			return this.request(sid, kind);
		}
		const id = String(waiting[kind]);
		waiting[kind] = 0;
		if (kind === 'perm') this.send({ type: 'permission_resolved', session_id: sid, request_id: id });
		else this.send({ type: 'ask_resolved', session_id: sid });
	}
	private replay(sid: Sid) {
		for (const kind of ['perm', 'ask'] as const) if (this.truth[sid][kind]) this.request(sid, kind);
	}

	readonly steps: Record<string, () => void> = {
		'permission here': () => this.toggle('open', 'perm'),
		'question here': () => this.toggle('open', 'ask'),
		'permission elsewhere': () => this.toggle('elsewhere', 'perm'),
		frame: () => {
			const frame = this.wire.shift();
			if (frame) this.page.handleFrame(frame);
		},
		reconnect: () => {
			this.wire = [];
			this.page.beginSync();
			this.page.beginReplay('open');
			for (const sid of SESSIONS) this.replay(sid);
			this.send({ type: 'prompts_synced' });
			this.replay('open');
			this.send({ type: 'prompts_replayed', session_id: 'open' });
		},
		timeout: () => {
			this.timedOut ||= this.timers.size > 0;
			for (const [id, fire] of [...this.timers]) if (this.timers.delete(id)) fire();
		}
	};
}

/**
 * Whatever the order of prompts raised and settled, frames read, reconnects and timeouts: once all
 * frames are read the page shows what waits on the server, and until then a prompt that is shown
 * and still waits never disappears. After a timeout only this holds: nothing that waits is missing.
 * Bound: every history of six steps. Assumes that frames arrive in the order the server sent them,
 * and that a replay is one snapshot.
 */
describe('open prompts', () => {
	it('match the server after any history and never blink', () => {
		const { setTimeout: realSet, clearTimeout: realClear } = globalThis;
		let world: World;
		let ids = 0;
		globalThis.setTimeout = ((fire: () => void, ms: number) => {
			if (ms !== REPLAY_TIMEOUT_MS) throw new Error(`unexpected timer of ${ms} ms`);
			world.timers.set(++ids, fire);
			return ids;
		}) as unknown as typeof setTimeout;
		globalThis.clearTimeout = ((id: number) => void world.timers.delete(id)) as typeof clearTimeout;
		const names = Object.keys(new World().steps);
		const wrong: string[] = [];
		const length = 6;
		const cases = names.length ** length;
		const every = (check: (shown: number[], waits: number, was: number[]) => boolean, was: Shown) =>
			SESSIONS.every((sid) =>
				(['perm', 'ask'] as const).every((kind) =>
					check(world.shown[sid][kind], world.truth[sid][kind], was[sid][kind])
				)
			);
		try {
			for (let n = 0; n < cases && wrong.length < 5; n++) {
				world = new World();
				const history: string[] = [];
				for (let i = 0, rest = n; i < length; i++, rest = Math.floor(rest / names.length))
					history.push(names[rest % names.length]);
				const run = (name: string) => {
					const was = { open: { ...world.shown.open }, elsewhere: { ...world.shown.elsewhere } };
					world.steps[name]();
					const kept = every((shown, waits, was) => !was.includes(waits) || shown.includes(waits), was);
					if (!kept && !world.timedOut) wrong.push(`${history.join(', ')}: gone after ${name}`);
					return kept || world.timedOut;
				};
				if (!history.every(run)) continue;
				while (world.wire.length && run('frame'));
				const settled = every(
					(shown, waits) =>
						(!waits || shown.includes(waits)) &&
						(world.timedOut || shown.length === (waits ? 1 : 0)),
					world.shown
				);
				if (!settled)
					wrong.push(`${history.join(', ')}: ${JSON.stringify([world.shown, world.truth])}`);
			}
		} finally {
			globalThis.setTimeout = realSet;
			globalThis.clearTimeout = realClear;
		}
		expect(wrong).toEqual([]);
		console.info(`akashi: {"cases": ${cases}, "complete": true}`);
	});
});
