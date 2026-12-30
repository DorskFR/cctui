import { describe, expect, it } from 'vitest';
import { type AudioLike, SpeechPlayer } from './player';

/** One `<audio>` of a browser where a play may be refused. */
class Sound implements AudioLike {
	src = '';
	playbackRate = 0;
	onended: AudioLike['onended'] = null;
	onerror: AudioLike['onerror'] = null;
	/** Handlers a late event still finds, and the refusal of `play`. */
	late: (() => void)[] = [];
	paused = true;
	constructor(readonly world: World) {
		world.made.push(this);
	}
	play() {
		this.world.sounds.push(this);
		this.paused = false;
		this.world.heard.push(this.src);
		const { onended, onerror } = this;
		this.late = [() => onended?.({} as Event), () => onerror?.('')];
		return { catch: (refuse: () => void) => void this.late.push(refuse) } as unknown as Promise<void>;
	}
	pause() {
		this.paused = true;
	}
	removeAttribute() {
		this.src = '';
	}
}

/** A server that sends lines, a user who interrupts, and what should be heard. */
class World {
	/** Those that were started, and all, the one loaded ahead too. */
	sounds: Sound[] = [];
	made: Sound[] = [];
	heard: string[] = [];
	lines: string[] = [];
	idle: boolean[] = [];
	urls = new Set<string>();
	/** Should be heard, in order; the line that sounds; the lines that wait; the one being sent. */
	want: string[] = [];
	now: string | null = null;
	queue: string[] = [];
	open: { id: string; bytes: number } | null = null;
	held = false;
	speed = 1;
	private count = 0;
	private readonly ids = new WeakMap<Blob, string>();
	player = new SpeechPlayer({
		mime: () => 'audio/ogg',
		speed: () => this.speed,
		createAudio: () => new Sound(this),
		createUrl: (blob) => {
			const url = `line ${this.ids.get(blob)}`;
			this.urls.add(url);
			return url;
		},
		revokeUrl: (url) => void this.urls.delete(url),
		envelope: (blob) => {
			this.ids.set(blob, this.open?.id ?? '');
			// biome-ignore lint/suspicious/noThenProperty: a promise that never settles
			return { then: () => {} } as unknown as Promise<null>;
		}
	});

	constructor() {
		this.player.onLine((id) => void this.lines.push(id));
		this.player.onIdleChange((idle) => void this.idle.push(idle));
	}
	private next() {
		this.now = (!this.held && this.queue.shift()) || null;
		if (this.now) this.want.push(`line ${this.now}`);
	}
	private over(report: number, sound = this.sounds.at(-1)) {
		const mine = this.now !== null && sound === this.sounds.at(-1);
		sound?.late[report]?.();
		if (mine) this.next();
	}
	private end(id: string) {
		this.player.end(id);
		if (this.open?.id === id && this.open.bytes) this.queue.push(id);
		this.open = null;
		if (!this.now) this.next();
	}

	readonly steps: Record<string, () => void> = {
		'a new line begins': () => {
			this.open = { id: `${++this.count}`, bytes: 0 };
			this.player.begin(this.open.id);
		},
		'a piece comes': () => {
			this.player.chunk(new Uint8Array(1));
			if (this.open) this.open.bytes++;
		},
		'a whole line': () => {
			this.steps['a new line begins']();
			this.steps['a piece comes']();
			this.end(`${this.count}`);
		},
		'the line ends': () => this.end(`${this.count}`),
		'another line ends': () => this.end('odd'),
		'played to its end': () => this.over(0),
		'the sound breaks': () => this.over(1),
		'the browser refuses': () => this.over(2),
		'an old sound ends again': () => this.over(0, this.sounds.at(-2)),
		hold: () => {
			this.held = true;
			this.player.hold(true);
		},
		release: () => {
			this.held = false;
			this.player.hold(false);
			if (!this.now) this.next();
		},
		stop: () => {
			this.player.stop();
			this.open = null;
			this.queue = [];
			this.now = null;
		},
		'skip the newest line': () => {
			const id = `${this.count}`;
			this.player.skip(new Set([id]));
			if (this.open?.id === id) this.open = null;
			this.queue = this.queue.filter((q) => q !== id);
			if (this.now === id) this.next();
		},
		faster: () => {
			this.speed++;
			this.player.paceChanged();
		}
	};

	wrong(): string | false {
		const on = this.sounds.filter((s) => !s.paused);
		if (this.heard.join() !== this.want.join()) return `heard ${this.heard}, not ${this.want}`;
		if (this.lines.map((id) => `line ${id}`).join() !== this.want.join()) return `told ${this.lines}`;
		if (this.player.playing !== (this.now !== null) || on.length !== (this.now ? 1 : 0)) return 'two sounds or none';
		const next = this.queue.length ? `line ${this.queue[0]}` : null;
		const kept = [...this.urls].filter((url) => url !== next);
		if (kept.join() !== (this.now ? `line ${this.now}` : '')) return `kept ${kept}`;
		if (this.now && next && !this.urls.has(next)) return 'the next line is not loaded ahead';
		if (this.made.some((s) => !this.sounds.includes(s) && s.src && s.src !== next)) return 'a dropped line is still loaded';
		if (this.now && on[0].playbackRate !== this.speed) return 'another speed';
		if (this.sounds.some((s) => s.paused && (s.src || s.onended || s.onerror))) return 'an old sound can start again';
		if (this.heard.length && this.idle.at(-1) !== (this.now === null)) return 'wrong word on being idle';
		return this.player.level !== (this.now ? 1 : 0) && 'wrong level';
	}
}

/**
 * Whatever the order of lines and pieces arriving, sounds ending, breaking or being refused, holds,
 * stops, skips and changes of speed: every whole line is heard once, in the order it came, one at a
 * time and at the speed chosen, unless it was stopped or skipped; one report of an old sound moves
 * nothing on, and nothing old is kept, only
 * the next line loaded ahead. Bound: every history of four steps after two whole lines.
 */
describe('reading aloud', () => {
	it('plays each line once and in order, after any history', () => {
		const names = Object.keys(new World().steps);
		const wrong: string[] = [];
		const length = 4;
		const cases = names.length ** length;
		for (let n = 0; n < cases && wrong.length < 5; n++) {
			const world = new World();
			world.steps['a whole line']();
			world.steps['a whole line']();
			const history: string[] = [];
			for (let i = 0, rest = n; i < length; i++, rest = Math.floor(rest / names.length)) {
				const name = names[rest % names.length];
				history.push(name);
				world.steps[name]();
				const why = world.wrong();
				if (!why) continue;
				wrong.push(`${history.join(', ')}: ${why}`);
				break;
			}
		}
		expect(wrong).toEqual([]);
		console.info(`akashi: {"cases": ${cases}, "complete": true}`);
	});

	it('knows how loud it is just now, a little before and after', async () => {
		const audio = { src: '', playbackRate: 1, currentTime: 0, play: async () => {}, pause: () => {} } as unknown as AudioLike;
		const player = new SpeechPlayer({
			mime: () => '', createAudio: () => audio, createUrl: () => 'x', revokeUrl: () => {},
			envelope: async () => ({ levels: Array.from({ length: 100 }, (_, i) => (i === 50 ? 0.5 : 0.1)), bands: [] })
		});
		player.begin('1');
		player.chunk(new Uint8Array(1));
		player.end('1');
		for (let turn = 0; turn < 3; turn++) await null;
		// The peak is at 1.00 to 1.02 s; the position may lag by a quarter of a second.
		const loud = (at: number) => {
			audio.currentTime = at;
			return player.level;
		};
		expect([0, 0.9, 1, 1.24, 1.3, 9].map(loud)).toEqual([0.1, 0.1, 0.5, 0.5, 0.1, 0]);
	});

	it('unlocks once, without a sound left behind', async () => {
		const sounds: string[] = [];
		const audio = () => ({ src: '', play: async () => void sounds.push('play'), pause: () => void sounds.push('pause') }) as unknown as AudioLike;
		const player = new SpeechPlayer({ mime: () => '', createAudio: audio });
		await player.unlock();
		await player.unlock();
		expect(sounds).toEqual(['play', 'pause']);
		expect(player.playing).toBe(false);
	});
});
