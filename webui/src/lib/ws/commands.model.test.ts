import { describe, expect, it } from 'vitest';
import { CommandWaiters, SPAWN_ACK_TIMEOUT_MS, SPAWN_PROBE_INTERVAL_MS } from './commands';
import type { CommandOutcome, SpawnProbeHit } from './frames';

type Mode = { session: boolean; probe: boolean };
type Probe = { found: (hit: SpawnProbeHit | null) => void; failed: () => void };
const OK: CommandOutcome = { ok: true };
const LATE = { ok: false, timedOut: true, error: 'no spawn confirmation from the daemon' };

/** One spawn that waits, and what may happen to it. */
class World {
	timers = new Map<number, { fire: () => void; ms: number }>();
	/** Asked and not answered yet. */
	probes: Probe[] = [];
	got: CommandOutcome[] = [];
	want: CommandOutcome | null = null;
	page = new CommandWaiters();
	constructor(readonly mode: Mode) {}

	start() {
		const probe = () => new Promise<SpawnProbeHit | null>((found, failed) => void this.probes.push({ found, failed }));
		void this.page
			.awaitSpawn('c', this.mode.session ? 's' : null, this.mode.probe ? { probe } : {})
			.then((r) => this.got.push(r));
	}
	/** The first thing that tells the outcome decides it. */
	private tell(outcome: CommandOutcome, heard = true) {
		if (heard) this.want ??= outcome;
	}
	private fire(ms: number) {
		for (const [id, t] of [...this.timers]) if (t.ms === ms && this.timers.delete(id)) t.fire();
	}
	private answer(give: (p: Probe) => void, outcome?: CommandOutcome) {
		const p = this.probes.shift();
		if (!p) return;
		give(p);
		if (outcome) this.tell(outcome);
	}

	readonly steps: Record<string, () => void> = {
		'ack ok': () => {
			this.page.resolveCommand('c', OK);
			this.tell(OK);
		},
		'ack failed': () => {
			this.page.resolveCommand('c', { ok: false, error: 'x' });
			this.tell({ ok: false, error: 'x' });
		},
		'frames of others': () => {
			this.page.resolveCommand('other', { ok: false });
			this.page.settleSpawn('other', { ok: false });
			this.page.settleSpawn(undefined, { ok: false });
		},
		'first event': () => {
			this.page.settleSpawn('s', OK);
			this.tell(OK, this.mode.session);
		},
		'ended at once': () => {
			this.page.settleSpawn('s', { ok: false });
			this.tell({ ok: false }, this.mode.session);
		},
		'time to probe': () => this.fire(SPAWN_PROBE_INTERVAL_MS),
		'probe finds nothing': () => this.answer((p) => p.found(null)),
		'probe fails': () => this.answer((p) => p.failed()),
		'probe finds it': () => this.answer((p) => p.found({}), OK),
		'probe finds a failed start': () =>
			this.answer((p) => p.found({ end_reason: 'spawn_failed', end_detail: 'why' }), { ok: false, error: 'why' }),
		timeout: () => {
			this.fire(SPAWN_ACK_TIMEOUT_MS);
			this.tell(LATE);
		}
	};

	/** Answered as told, and while it waits exactly one probe is asked or due, after that none is due. */
	wrong(): boolean {
		const due = [...this.timers.values()].filter((t) => t.ms === SPAWN_PROBE_INTERVAL_MS).length;
		const probing = this.want ? due === 0 : due + this.probes.length === (this.mode.probe ? 1 : 0);
		return !probing || JSON.stringify(this.got) !== JSON.stringify(this.want ? [this.want] : []);
	}
}

/**
 * Whatever the order of ack, first event, end, probe answers and timeout: the first that tells the
 * outcome decides it, once, and nothing after it counts; a probe that finds nothing or fails is asked
 * again. Bound: every history of four steps, with and without a known session id and a probe.
 * Assumes that two of these never fall into the same instant.
 */
describe('waiting for a spawn', () => {
	it('takes the first answer, after any history', async () => {
		const { setTimeout: realSet, clearTimeout: realClear } = globalThis;
		let world = new World({ session: true, probe: true });
		let ids = 0;
		globalThis.setTimeout = ((fire: () => void, ms: number) => {
			world.timers.set(++ids, { fire, ms });
			return ids;
		}) as unknown as typeof setTimeout;
		globalThis.clearTimeout = ((id: number) => void world.timers.delete(id)) as typeof clearTimeout;
		const names = Object.keys(world.steps);
		const wrong: string[] = [];
		const length = 4;
		let cases = 0;
		try {
			for (const mode of [true, false].flatMap((session) => [true, false].map((probe) => ({ session, probe }))))
				for (let n = 0; n < names.length ** length && wrong.length < 5; n++) {
					cases++;
					world = new World(mode);
					world.start();
					const history: string[] = [];
					for (let i = 0, rest = n; i < length; i++, rest = Math.floor(rest / names.length)) {
						const name = names[rest % names.length];
						history.push(name);
						world.steps[name]();
						for (let turn = 0; turn < 4; turn++) await null;
						if (!world.wrong()) continue;
						wrong.push(`${JSON.stringify(mode)} ${history.join(', ')}: ${JSON.stringify([world.got, world.want])}`);
						break;
					}
				}
		} finally {
			globalThis.setTimeout = realSet;
			globalThis.clearTimeout = realClear;
		}
		expect(wrong).toEqual([]);
		console.info(`akashi: {"cases": ${cases}, "complete": true}`);
	});
});
