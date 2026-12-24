import type { DictationPhase } from './dictationSession.svelte.ts';

/** One button press can arrive as both a keydown and a mediaSession action. */
export const PRESS_DEBOUNCE_MS = 600;
/** Mic start takes audio focus and pauses the silent track; play it again once that settles. */
export const REPLAY_MS = 300;
export const SILENCE_SECONDS = 300;
const SILENCE_RATE = 8000;

export type PressAction = 'start' | 'send' | 'ignore';

/** Live voice keeps its own controls; a press leaves it alone. */
export function pressAction(phase: DictationPhase, blocked: boolean): PressAction {
	if (blocked) return 'ignore';
	if (phase === 'idle') return 'start';
	if (phase === 'recording') return 'send';
	return 'ignore';
}

export class PressDebounce {
	#last = Number.NEGATIVE_INFINITY;
	readonly #windowMs: number;

	constructor(windowMs = PRESS_DEBOUNCE_MS) {
		this.#windowMs = windowMs;
	}

	accept(now: number): boolean {
		if (now - this.#last < this.#windowMs) return false;
		this.#last = now;
		return true;
	}
}

export interface PushTarget {
	session: { readonly phase: DictationPhase; toggle(): void; send(): void };
	blocked: () => boolean;
}

export interface SilentTrack {
	el: Pick<HTMLMediaElement, 'play' | 'paused' | 'addEventListener' | 'removeEventListener'>;
	dispose(): void;
}

type Handlers = Pick<MediaSession, 'setActionHandler'>;

export interface PushToTalkDeps {
	events: () => EventTarget;
	page: () => EventTarget & { readonly visibilityState: DocumentVisibilityState };
	mediaSession: () => Handlers | undefined;
	silence: () => SilentTrack;
	now: () => number;
}

/** 8-bit PCM: 128 is the zero line. */
export function silentWav(seconds = SILENCE_SECONDS, rate = SILENCE_RATE): Blob {
	const n = seconds * rate;
	const buf = new ArrayBuffer(44 + n);
	const v = new DataView(buf);
	const ascii = (at: number, s: string) => {
		for (let i = 0; i < s.length; i++) v.setUint8(at + i, s.charCodeAt(i));
	};
	ascii(0, 'RIFF');
	v.setUint32(4, 36 + n, true);
	ascii(8, 'WAVE');
	ascii(12, 'fmt ');
	v.setUint32(16, 16, true);
	v.setUint16(20, 1, true);
	v.setUint16(22, 1, true);
	v.setUint32(24, rate, true);
	v.setUint32(28, rate, true);
	v.setUint16(32, 1, true);
	v.setUint16(34, 8, true);
	ascii(36, 'data');
	v.setUint32(40, n, true);
	new Uint8Array(buf, 44).fill(128);
	return new Blob([buf], { type: 'audio/wav' });
}

/** Android delivers a media button to the page only while it is playing media,
 *  and silence is enough for the key event. */
function browserSilence(): SilentTrack {
	const url = URL.createObjectURL(silentWav());
	const el = document.createElement('audio');
	el.loop = true;
	el.hidden = true;
	el.src = url;
	document.body.append(el);
	return {
		el,
		dispose() {
			el.pause();
			el.removeAttribute('src');
			el.load();
			el.remove();
			URL.revokeObjectURL(url);
		}
	};
}

const BROWSER: PushToTalkDeps = {
	events: () => window,
	page: () => document,
	mediaSession: () => (typeof navigator !== 'undefined' ? navigator.mediaSession : undefined),
	silence: browserSilence,
	now: () => Date.now()
};

/** The newest registered or focused composer gets the press. Listening runs
 *  only while at least one composer is registered. */
export class PushToTalk {
	readonly #deps: PushToTalkDeps;
	readonly #debounce = new PressDebounce();
	#targets: PushTarget[] = [];
	#teardown: (() => void) | null = null;

	constructor(deps: PushToTalkDeps = BROWSER) {
		this.#deps = deps;
	}

	get listening(): boolean {
		return this.#teardown !== null;
	}

	register(target: PushTarget): () => void {
		this.#targets = [...this.#targets.filter((t) => t !== target), target];
		if (!this.#teardown) this.#teardown = this.#install();
		return () => {
			this.#targets = this.#targets.filter((t) => t !== target);
			if (this.#targets.length === 0) {
				this.#teardown?.();
				this.#teardown = null;
			}
		};
	}

	focus(target: PushTarget) {
		if (!this.#targets.includes(target)) return;
		this.#targets = [...this.#targets.filter((t) => t !== target), target];
	}

	press() {
		if (!this.#debounce.accept(this.#deps.now())) return;
		const target = this.#targets.at(-1);
		if (!target) return;
		const action = pressAction(target.session.phase, target.blocked());
		if (action === 'start') target.session.toggle();
		else if (action === 'send') target.session.send();
	}

	#install(): () => void {
		const events = this.#deps.events();
		const page = this.#deps.page();
		const track = this.#deps.silence();
		let gone = false;
		let replay: ReturnType<typeof setTimeout> | null = null;
		let ungesture: (() => void) | null = null;

		const stopWaiting = () => {
			ungesture?.();
			ungesture = null;
		};
		// Autoplay needs a user gesture; the first tap or key anywhere starts it.
		const awaitGesture = () => {
			if (ungesture || gone) return;
			const go = () => {
				stopWaiting();
				play();
			};
			events.addEventListener('pointerdown', go, true);
			events.addEventListener('keydown', go, true);
			ungesture = () => {
				events.removeEventListener('pointerdown', go, true);
				events.removeEventListener('keydown', go, true);
			};
		};
		const play = () => {
			if (gone || !track.el.paused) return;
			track.el.play().catch(awaitGesture);
		};
		const onPause = () => {
			if (gone) return;
			if (replay) clearTimeout(replay);
			replay = setTimeout(() => {
				replay = null;
				play();
			}, REPLAY_MS);
		};
		const onVisible = () => {
			if (page.visibilityState === 'visible') play();
		};
		const onKey = (e: Event) => {
			const k = e as KeyboardEvent;
			if (k.key !== 'MediaPlayPause') return;
			k.preventDefault();
			if (!k.repeat) this.press();
		};
		const onAction = () => this.press();

		track.el.addEventListener('pause', onPause);
		page.addEventListener('visibilitychange', onVisible);
		events.addEventListener('keydown', onKey);
		const session = this.#deps.mediaSession();
		const bind = (handler: (() => void) | null) => {
			for (const action of ['play', 'pause'] as const) {
				try {
					session?.setActionHandler(action, handler);
				} catch {
					// An action the browser does not support throws; the keydown still works.
				}
			}
		};
		bind(onAction);
		play();

		return () => {
			gone = true;
			if (replay) clearTimeout(replay);
			stopWaiting();
			track.el.removeEventListener('pause', onPause);
			page.removeEventListener('visibilitychange', onVisible);
			events.removeEventListener('keydown', onKey);
			bind(null);
			track.dispose();
		};
	}
}

export const pushToTalk = new PushToTalk();
