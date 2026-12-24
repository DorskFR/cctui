import { describe, expect, it } from 'vitest';
import type { DictationPhase } from './dictationSession.svelte.ts';
import { PRESS_DEBOUNCE_MS, PushToTalk, REPLAY_MS, pressAction, silentWav, type PushTarget } from './pushToTalk';

/** An event target that can be asked who still listens. */
class Bus {
	on = new Map<string, Set<(e: object) => void>>();
	addEventListener(type: string, f: (e: object) => void) {
		this.on.set(type, (this.on.get(type) ?? new Set()).add(f));
	}
	removeEventListener(type: string, f: (e: object) => void) {
		this.on.get(type)?.delete(f);
	}
	fire(type: string, e: object = {}) {
		for (const f of [...(this.on.get(type) ?? [])]) f(e);
	}
	get size() {
		return [...this.on.values()].reduce((n, set) => n + set.size, 0);
	}
}

type Name = 'a' | 'b';

/** Two composers, a media button and a browser that plays only after a touch. */
class World {
	now = 0;
	touched = false;
	timers = new Map<number, () => void>();
	events = new Bus();
	page = Object.assign(new Bus(), { visibilityState: 'visible' });
	track = Object.assign(new Bus(), {
		paused: true,
		play: () => {
			if (this.touched) this.track.paused = false;
			return { catch: (f: () => void) => void (this.touched || f()) };
		}
	});
	tracks = 0;
	button = new Map<string, (() => void) | null>();
	did: string[] = [];
	/** Registered, the one that gets the press last. */
	order: Name[] = [];
	want: string[] = [];
	private last = -Infinity;
	private phase: Record<Name, DictationPhase> = { a: 'idle', b: 'idle' };
	private shown: Record<Name, DictationPhase> = { a: 'idle', b: 'idle' };
	private off: Partial<Record<Name, () => void>> = {};
	private targets: Record<Name, PushTarget> = { a: this.target('a'), b: this.target('b') };
	ptt = new PushToTalk({
		events: () => this.events as unknown as EventTarget,
		page: () => this.page as unknown as Document,
		mediaSession: () => ({ setActionHandler: (a, f) => void this.button.set(a, f as (() => void) | null) }),
		silence: () => {
			this.tracks++;
			return { el: this.track as unknown as HTMLMediaElement, dispose: () => this.endTrack() };
		},
		now: () => this.now
	});

	private target(name: Name): PushTarget {
		const { shown, did } = this;
		return {
			session: {
				get phase() {
					return shown[name];
				},
				toggle: () => {
					did.push(`${name} starts`);
					shown[name] = 'recording';
				},
				send: () => {
					did.push(`${name} sends`);
					shown[name] = 'transcribing';
				}
			},
			blocked: () => false
		};
	}
	private endTrack() {
		this.tracks--;
		this.track.paused = true;
	}
	private top(name: Name) {
		this.order = [...this.order.filter((n) => n !== name), name];
	}
	private open(name: Name) {
		this.off[name] ??= this.ptt.register(this.targets[name]);
		this.top(name);
		this.ptt.focus(this.targets[name]);
	}
	private close(name: Name) {
		this.off[name]?.();
		this.off[name] = undefined;
		this.order = this.order.filter((n) => n !== name);
	}
	/** A press starts, the next one sends, and one that comes too soon is the same press. */
	private press(push: () => void) {
		push();
		const name = this.order.at(-1);
		if (!name || this.now - this.last < PRESS_DEBOUNCE_MS) return;
		this.last = this.now;
		const next = ({ idle: ['starts', 'recording'], recording: ['sends', 'transcribing'], transcribing: null } as const)[this.phase[name]];
		if (!next) return;
		this.want.push(`${name} ${next[0]}`);
		this.phase[name] = next[1];
	}

	readonly steps: Record<string, () => void> = {
		'open a': () => this.open('a'),
		'open b': () => this.open('b'),
		'close a': () => this.close('a'),
		'close b': () => this.close('b'),
		'focus a': () => {
			this.ptt.focus(this.targets.a);
			if (this.order.includes('a')) this.top('a');
		},
		'button pressed': () => this.press(() => this.button.get('pause')?.()),
		'key pressed': () => this.press(() => this.key('MediaPlayPause')),
		'key held': () => this.key('MediaPlayPause', true),
		'almost long enough': () => {
			this.now += PRESS_DEBOUNCE_MS - 1;
		},
		'a moment': () => {
			this.now++;
		},
		'the microphone pauses the track': () => {
			this.track.paused = true;
			this.track.fire('pause');
		},
		'back after the system stopped it': () => {
			this.track.paused = true;
			this.page.fire('visibilitychange');
		},
		'a tap': () => {
			this.touched = true;
			this.events.fire('pointerdown');
		}
	};
	private key(key: string, repeat = false) {
		this.touched = true;
		this.events.fire('keydown', { key, repeat, preventDefault: () => {} });
	}

	/** Pressed as wanted; holds the button exactly while a composer is open; then the track plays once settled. */
	wrong(): string | false {
		const open = this.order.length > 0;
		if (this.did.join() !== this.want.join()) return `${this.did}, not ${this.want}`;
		if (this.ptt.listening !== open || this.tracks !== (open ? 1 : 0)) return 'listens wrongly';
		if ([...this.button.values()].some((f) => (f !== null) !== open)) return 'holds the button wrongly';
		if (!open) return this.events.size + this.page.size + this.track.size + this.timers.size > 0 && 'left something behind';
		for (const [id, fire] of [...this.timers]) if (this.timers.delete(id)) fire();
		return this.touched && this.track.paused && 'the track stays silent';
	}
}

/**
 * Whatever the order of composers opened, focused and closed, presses, pauses and touches: the press
 * goes to the composer opened or focused last, starts it and then sends it, one press seen twice
 * counts once; and the silent track that brings the presses plays while a composer is open, as soon
 * as the browser allows it. Bound: every history of four steps after a first composer is open.
 */
describe('push to talk', () => {
	it('holds after any history', () => {
		const { setTimeout: realSet, clearTimeout: realClear } = globalThis;
		let world = new World();
		let ids = 0;
		globalThis.setTimeout = ((fire: () => void, ms: number) => {
			if (ms !== REPLAY_MS) throw new Error(`unexpected timer of ${ms} ms`);
			world.timers.set(++ids, fire);
			return ids;
		}) as unknown as typeof setTimeout;
		globalThis.clearTimeout = ((id: number) => void world.timers.delete(id)) as typeof clearTimeout;
		const names = Object.keys(world.steps);
		const wrong: string[] = [];
		const length = 4;
		const cases = names.length ** length;
		try {
			for (let n = 0; n < cases && wrong.length < 5; n++) {
				world = new World();
				world.steps['open a']();
				const history: string[] = [];
				for (let i = 0, rest = n; i < length; i++, rest = Math.floor(rest / names.length)) {
					history.push(names[rest % names.length]);
					world.steps[names[rest % names.length]]();
				}
				const why = world.wrong();
				if (why) wrong.push(`${history.join(', ')}: ${why}`);
			}
		} finally {
			globalThis.setTimeout = realSet;
			globalThis.clearTimeout = realClear;
		}
		expect(wrong).toEqual([]);
		console.info(`akashi: {"cases": ${cases}, "complete": true}`);
	});

	it('leaves a blocked composer alone in every phase', () => {
		for (const [phase, action] of [['idle', 'start'], ['recording', 'send'], ['transcribing', 'ignore']] as const) {
			expect(pressAction(phase, false)).toBe(action);
			expect(pressAction(phase, true)).toBe('ignore');
		}
	});

	it('plays plain silence', async () => {
		const wav = new DataView(await silentWav(2, 100).arrayBuffer());
		const text = (at: number) => String.fromCharCode(...[0, 1, 2, 3].map((i) => wav.getUint8(at + i)));
		expect([text(0), text(8), text(12), text(36)]).toEqual(['RIFF', 'WAVE', 'fmt ', 'data']);
		expect([4, 16, 24, 28, 40].map((at) => wav.getUint32(at, true))).toEqual([236, 16, 100, 100, 200]);
		expect([20, 22, 32, 34].map((at) => wav.getUint16(at, true))).toEqual([1, 1, 1, 8]);
		expect(wav.byteLength).toBe(244);
		expect(new Set(new Uint8Array(wav.buffer, 44))).toEqual(new Set([128]));
	});
});
