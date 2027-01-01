import { routeToSpeaker } from './devices';
import type { Spot } from './echoGuard';
import { type Envelope, envelope, levelAround } from './envelope';

/** Plays synthesized sentences in arrival order. Each `speak_start` opens a
 *  line that collects binary chunks until its `speak_end`, then joins the
 *  queue; one `<audio>` element plays them back to back. */

export interface AudioLike {
	src: string;
	playbackRate: number;
	currentTime?: number;
	onended: ((ev: Event) => void) | null;
	onerror: ((ev: Event | string) => void) | null;
	onpause?: ((ev: Event) => void) | null;
	readonly ended?: boolean;
	play(): Promise<void>;
	pause(): void;
	preload?: string;
	load?(): void;
	removeAttribute?(name: string): void;
}

/** Stops `a` and drops its media, so neither a late event nor an OS media
 *  control (headset play, lock screen) can start it again. */
export function releaseAudio(a: AudioLike) {
	a.onended = null;
	a.onerror = null;
	a.onpause = null;
	a.pause();
	if (a.removeAttribute) {
		a.removeAttribute('src');
		a.load?.();
	} else {
		a.src = '';
	}
}

export interface PlayerOptions {
	mime: () => string;
	speed?: () => number;
	speaker?: () => string | undefined;
	/** `true` once playback has nothing left to do. */
	onIdle?: (idle: boolean) => void;
	createAudio?: () => AudioLike;
	createUrl?: (blob: Blob) => string;
	revokeUrl?: (url: string) => void;
	envelope?: (blob: Blob) => Promise<Envelope | null>;
}

/** A position that stays the same for longer says little about what sounds. */
const POSITION_STUCK_MS = 150;

/** A line paused by the system for a moment, as while a timer rings, goes on by
 *  itself. After a pause button, or begun during a phone call, it never does: then
 *  it is tried again this often. Sooner, it would talk over the timer. */
export const RESUME_MS = 10_000;

/** The next line, loaded while the one before still plays: on a busy computer loading
 *  it only then leaves a hole between two sentences. */
interface Ready {
	blob: Blob;
	audio: AudioLike;
	url: string;
}

interface Pending {
	lineId: string;
	chunks: Uint8Array[];
}

export class SpeechPlayer {
	private open: Pending | null = null;
	private queue: Blob[] = [];
	private readonly ids = new WeakMap<Blob, string>();
	private readonly lineListeners = new Set<(lineId: string) => void>();
	private readonly envelopes = new WeakMap<Blob, Envelope | null>();
	private position = { at: -1, since: 0 };
	private currentLine: Blob | null = null;
	private current: AudioLike | null = null;
	private currentUrl: string | null = null;
	private ready: Ready | null = null;
	private unlocked = false;
	private held = false;
	private again: ReturnType<typeof setTimeout> | undefined;
	private readonly idleListeners = new Set<(idle: boolean) => void>();
	private readonly opts: PlayerOptions;

	constructor(opts: PlayerOptions) {
		this.opts = opts;
	}

	get playing(): boolean {
		return this.current !== null;
	}

	/** The level being played now, 0 when silent. A line whose level cannot be
	 *  read counts as loud throughout. */
	get level(): number {
		if (!this.current || !this.currentLine) return 0;
		const sound = this.envelopes.get(this.currentLine);
		const at = this.current.currentTime;
		return sound && at !== undefined ? levelAround(sound, at) : 1;
	}

	/** Where in the sounding line the player is; null if nothing plays, or the
	 *  browser cannot tell what sounds at this moment. */
	get spot(): Spot | null {
		const sound = this.currentLine && this.envelopes.get(this.currentLine);
		const at = this.current?.currentTime;
		if (!sound || at === undefined) return null;
		const now = Date.now();
		if (at !== this.position.at) this.position = { at, since: now };
		if (now - this.position.since > POSITION_STUCK_MS) return null;
		return { sound, at, rate: this.current?.playbackRate ?? 1 };
	}

	onIdleChange(fn: (idle: boolean) => void): () => void {
		this.idleListeners.add(fn);
		return () => this.idleListeners.delete(fn);
	}

	/** A line begins to sound. */
	onLine(fn: (lineId: string) => void): () => void {
		this.lineListeners.add(fn);
		return () => this.lineListeners.delete(fn);
	}

	/** Call from a user gesture: iOS only lets a tapped element start audio,
	 *  and one silent play per element keeps it allowed afterwards. */
	async unlock(): Promise<void> {
		if (this.unlocked) return;
		this.unlocked = true;
		try {
			const a = this.opts.createAudio?.() ?? new Audio();
			a.src = 'data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQAAAAA=';
			await a.play();
			releaseAudio(a);
		} catch {
			/* a locked element just fails on the first real play instead */
		}
	}

	begin(lineId: string) {
		this.open = { lineId, chunks: [] };
	}

	chunk(bytes: Uint8Array) {
		this.open?.chunks.push(bytes);
	}

	end(lineId: string) {
		const line = this.open;
		this.open = null;
		if (!line || line.lineId !== lineId || !line.chunks.length) return;
		const blob = new Blob(line.chunks as BlobPart[], { type: this.opts.mime() });
		void (this.opts.envelope ?? envelope)(blob).then((levels) => this.envelopes.set(blob, levels));
		this.ids.set(blob, lineId);
		this.queue.push(blob);
		if (!this.current && !this.held) this.next();
		else this.prepare();
	}

	/** Held lines queue up without starting; what already plays goes on. */
	hold(on: boolean) {
		this.held = on;
		if (!on && !this.current && this.queue.length) this.next();
	}

	/** Drop everything queued and stop what is playing. */
	stop() {
		this.open = null;
		this.queue = [];
		const cur = this.current;
		this.current = null;
		this.currentLine = null;
		if (cur) releaseAudio(cur);
		this.releaseUrl();
		this.dropReady();
		this.idle(true);
	}

	/** Drops these lines only; the others go on. */
	skip(ids: ReadonlySet<string>) {
		const dropped = (blob: Blob | null) => !!blob && ids.has(this.ids.get(blob) ?? '');
		if (this.open && ids.has(this.open.lineId)) this.open = null;
		this.queue = this.queue.filter((blob) => !dropped(blob));
		if (this.ready && !this.queue.includes(this.ready.blob)) {
			this.dropReady();
			this.prepare();
		}
		if (!this.current || !dropped(this.currentLine)) return;
		releaseAudio(this.current);
		this.next();
	}

	private next() {
		const blob = this.held ? undefined : this.queue.shift();
		if (!blob) {
			this.current = null;
			this.currentLine = null;
			this.releaseUrl();
			this.idle(true);
			return;
		}
		this.idle(false);
		this.releaseUrl();
		const { audio: a, url } = this.ready?.blob === blob ? this.ready : this.load(blob);
		this.ready = null;
		routeToSpeaker(a, this.opts.speaker?.());
		this.current = a;
		this.currentUrl = url;
		this.currentLine = blob;
		const id = this.ids.get(blob);
		if (id) for (const fn of this.lineListeners) fn(id);
		a.playbackRate = this.opts.speed?.() ?? 1;
		a.onended = () => this.finished(a);
		a.onerror = () => this.finished(a);
		a.onpause = () => this.goOn(a);
		void a.play().catch((e) => this.refused(a, e));
		this.prepare();
	}

	private refused(a: AudioLike, e: unknown) {
		if ((e as Error | null)?.name === 'AbortError') this.goOn(a);
		else this.finished(a);
	}

	/** Not for a pause of ours, nor the one that comes with the end. */
	private goOn(a: AudioLike) {
		if (this.current !== a || a.ended) return;
		clearTimeout(this.again);
		this.again = setTimeout(() => {
			if (this.current === a) void a.play().catch((e) => this.refused(a, e));
		}, RESUME_MS);
	}

	private load(blob: Blob): Ready {
		const audio = this.opts.createAudio?.() ?? new Audio();
		const url = this.opts.createUrl?.(blob) ?? URL.createObjectURL(blob);
		audio.preload = 'auto';
		audio.src = url;
		return { blob, audio, url };
	}

	private prepare() {
		const blob = this.queue[0];
		if (this.current && blob && !this.ready) this.ready = this.load(blob);
	}

	private dropReady() {
		if (!this.ready) return;
		releaseAudio(this.ready.audio);
		(this.opts.revokeUrl ?? URL.revokeObjectURL)(this.ready.url);
		this.ready = null;
	}

	/** `onerror` and a rejected `play()` can both report the same element;
	 *  only the first report of the element playing now moves on. */
	private finished(a: AudioLike) {
		if (this.current !== a) return;
		releaseAudio(a);
		this.next();
	}

	/** The line being played takes a new speed at once. */
	paceChanged() {
		if (this.current) this.current.playbackRate = this.opts.speed?.() ?? 1;
	}

	private idle(idle: boolean) {
		this.opts.onIdle?.(idle);
		for (const fn of this.idleListeners) fn(idle);
	}

	private releaseUrl() {
		if (!this.currentUrl) return;
		(this.opts.revokeUrl ?? URL.revokeObjectURL)(this.currentUrl);
		this.currentUrl = null;
	}
}
