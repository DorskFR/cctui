import { errMessage } from '#lib/api.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { settings } from '#lib/settings.svelte.ts';
import { m } from '#lib/paraglide/messages.js';
import { Dictation } from './dictation.ts';
import { TapHold, type TapHoldAction } from './tapHold.ts';

export type DictationPhase = 'idle' | 'recording' | 'transcribing';
/** `starting` until audio flows, `silent` once it has not within `MIC_DEADLINE_MS`. */
export type MicState = 'starting' | 'live' | 'silent';

export const WAVE_BARS = 24;
export const TRANSCRIBE_TIMEOUT_MS = 30_000;
export const MIC_DEADLINE_MS = 3000;
/** The click a tap fires after its release follows within this; a later one is the user's. */
export const GHOST_CLICK_MS = 600;

/** Speech RMS sits around 0.02–0.3; the square root spreads it over 0–1. */
export function barHeight(rms: number): number {
	return Math.min(1, Math.sqrt(Math.max(0, rms)) * 2);
}

export function clock(ms: number): string {
	const s = Math.floor(ms / 1000);
	return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** A hold ends on a release anywhere, not only over the mic.
 *  Where `live` hands back a starter, pressing the mic again while recording
 *  drops the clip and switches to live voice instead of sending it. */
export class DictationSession {
	phase = $state<DictationPhase>('idle');
	elapsed = $state(0);
	/** Newest last; empty until the microphone level can be read. */
	levels = $state<number[]>([]);
	mic = $state<MicState>('starting');
	readonly #dictation = new Dictation(
		() => ({
			micId: settings.voice.micId,
			whisper: settings.voice.whisper,
			language: settings.voice.language === 'auto' ? undefined : settings.voice.language
		}),
		(rms) => {
			if (this.phase === 'recording') this.levels = [...this.levels, barHeight(rms)].slice(-WAVE_BARS);
		},
		() => {
			if (this.phase === 'recording') this.mic = 'live';
		}
	);
	readonly #gesture = new TapHold(() => this.#dictation.heard);
	readonly #ondictated: (text: string, send: boolean) => void;
	#send = false;
	readonly #blocked: () => boolean;
	readonly #live: () => (() => void) | undefined;
	#startedAt = 0;
	#ticker: ReturnType<typeof setInterval> | null = null;
	/** Bumped by every cancel: a transcript from an older generation is dropped. */
	#generation = 0;
	#inflight: AbortController | null = null;
	#unlisten: (() => void) | null = null;
	#deadline: ReturnType<typeof setTimeout> | null = null;
	#unguard: (() => void) | null = null;

	constructor(
		ondictated: (text: string, send: boolean) => void,
		blocked: () => boolean = () => false,
		live: () => (() => void) | undefined = () => undefined
	) {
		this.#ondictated = ondictated;
		this.#blocked = blocked;
		this.#live = live;
	}

	/** The next press on the mic switches to live voice. */
	get switchesToLive(): boolean {
		return this.phase === 'recording' && !!this.#live();
	}

	get active(): boolean {
		return this.phase !== 'idle';
	}

	get timer(): string {
		return clock(this.elapsed);
	}

	press(e: PointerEvent) {
		e.preventDefault();
		if (this.#goLive() || !this.#armed()) return;
		this.#act(this.#gesture.down(Date.now()));
		this.#awaitRelease(e.pointerId);
	}

	key(e: KeyboardEvent) {
		if (e.key !== 'Enter' && e.key !== ' ') return;
		e.preventDefault();
		if (!this.#goLive()) this.toggle();
	}

	toggle() {
		if (this.phase === 'transcribing') return;
		if (this.phase === 'idle' && !this.#armed()) return;
		this.#act(this.#gesture.toggle(Date.now()));
	}

	/** Stop and hand the text over to be sent, whatever the auto-send pref says. */
	send() {
		if (this.phase !== 'recording') return;
		this.#send = true;
		this.toggle();
	}

	cancel() {
		this.#send = false;
		this.#gesture.reset();
		this.#unlistenRelease();
		this.#unguard?.();
		this.#stopClock();
		this.#clearDeadline();
		this.#generation += 1;
		this.#inflight?.abort();
		this.#inflight = null;
		this.phase = 'idle';
		this.#dictation.cancel();
	}

	#goLive(): boolean {
		const start = this.phase === 'recording' ? this.#live() : undefined;
		if (!start) return false;
		this.cancel();
		start();
		return true;
	}

	#armed(): boolean {
		return this.phase !== 'transcribing' && !this.#blocked();
	}

	#awaitRelease(pointerId: number | undefined) {
		this.#unlistenRelease();
		const done = (ev: Event) => {
			const id = (ev as PointerEvent).pointerId;
			if (typeof pointerId === 'number' && typeof id === 'number' && id !== pointerId) return;
			this.#unlistenRelease();
			if (ev.type === 'pointerup') this.#swallowNextClick();
			this.#act(this.#gesture.up(Date.now()));
		};
		window.addEventListener('pointerup', done, true);
		window.addEventListener('pointercancel', done, true);
		this.#unlisten = () => {
			window.removeEventListener('pointerup', done, true);
			window.removeEventListener('pointercancel', done, true);
		};
	}

	/** A tap's release is followed by a click wherever the finger is. Where the
	 *  press swapped the mic for the recording bar, that click would hit the bar's
	 *  controls: drop it, unless a new press comes first. */
	#swallowNextClick() {
		this.#unguard?.();
		const swallow = (ev: Event) => {
			ev.preventDefault();
			ev.stopPropagation();
			end();
		};
		const end = () => {
			clearTimeout(timer);
			window.removeEventListener('click', swallow, true);
			window.removeEventListener('pointerdown', end, true);
			if (this.#unguard === end) this.#unguard = null;
		};
		const timer = setTimeout(end, GHOST_CLICK_MS);
		window.addEventListener('click', swallow, true);
		window.addEventListener('pointerdown', end, true);
		this.#unguard = end;
	}

	#unlistenRelease() {
		this.#unlisten?.();
		this.#unlisten = null;
	}

	#act(action: TapHoldAction) {
		if (action === 'start') void this.#begin();
		else if (action === 'stop') void this.#finish();
		else if (action === 'cancel') this.cancel();
	}

	#startClock() {
		this.#startedAt = Date.now();
		this.elapsed = 0;
		this.#stopClock();
		this.#ticker = setInterval(() => (this.elapsed = Date.now() - this.#startedAt), 250);
	}

	#stopClock() {
		if (this.#ticker) clearInterval(this.#ticker);
		this.#ticker = null;
	}

	#clearDeadline() {
		if (this.#deadline) clearTimeout(this.#deadline);
		this.#deadline = null;
	}

	async #begin() {
		this.phase = 'recording';
		this.levels = [];
		this.mic = 'starting';
		this.#startClock();
		try {
			await this.#dictation.start();
			if (!this.#gesture.recording) return;
			if (!this.#dictation.recording) return this.cancel();
			this.#clearDeadline();
			this.#deadline = setTimeout(() => {
				this.#deadline = null;
				if (this.phase === 'recording' && this.mic === 'starting') this.mic = 'silent';
			}, MIC_DEADLINE_MS);
		} catch (e) {
			this.cancel();
			toasts.error(errMessage(e));
		}
	}

	async #finish() {
		this.#stopClock();
		this.#clearDeadline();
		const send = this.#send;
		this.#send = false;
		if (this.phase !== 'recording') {
			this.#dictation.cancel();
			return;
		}
		this.phase = 'transcribing';
		const generation = this.#generation;
		const inflight = new AbortController();
		this.#inflight = inflight;
		const timeout = setTimeout(() => inflight.abort(), TRANSCRIBE_TIMEOUT_MS);
		let text = '';
		let failure: string | null = null;
		try {
			text = await this.#dictation.stop(inflight.signal);
		} catch (e) {
			failure = errMessage(e);
		} finally {
			clearTimeout(timeout);
		}
		if (generation !== this.#generation) return;
		if (inflight.signal.aborted) failure = m.voice_transcribe_timeout();
		this.#inflight = null;
		this.phase = 'idle';
		if (failure !== null) toasts.error(failure);
		else if (!text) toasts.info(m.voice_dictation_empty());
		else this.#ondictated(text, send);
	}
}
