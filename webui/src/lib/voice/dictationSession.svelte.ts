import { errMessage } from '#lib/api.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { settings } from '#lib/settings.svelte.ts';
import { m } from '#lib/paraglide/messages.js';
import { Dictation } from './dictation.ts';
import { TapHold, type TapHoldAction } from './tapHold.ts';

export type DictationPhase = 'idle' | 'recording' | 'transcribing';

export const WAVE_BARS = 24;

/** Speech RMS sits around 0.02–0.3; the square root spreads it over 0–1. */
export function barHeight(rms: number): number {
	return Math.min(1, Math.sqrt(Math.max(0, rms)) * 2);
}

export function clock(ms: number): string {
	const s = Math.floor(ms / 1000);
	return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** A hold ends on a release anywhere: the recording bar covers the mic mid-hold. */
export class DictationSession {
	phase = $state<DictationPhase>('idle');
	elapsed = $state(0);
	/** Newest last; empty until the microphone level can be read. */
	levels = $state<number[]>([]);
	readonly #dictation = new Dictation(
		() => ({
			micId: settings.voice.micId,
			language: settings.voice.language === 'auto' ? undefined : settings.voice.language
		}),
		(rms) => {
			if (this.phase === 'recording') this.levels = [...this.levels, barHeight(rms)].slice(-WAVE_BARS);
		}
	);
	readonly #gesture = new TapHold(() => this.#dictation.heard);
	readonly #ondictated: (text: string) => void;
	readonly #blocked: () => boolean;
	#startedAt = 0;
	#ticker: ReturnType<typeof setInterval> | null = null;
	#unlisten: (() => void) | null = null;

	constructor(ondictated: (text: string) => void, blocked: () => boolean = () => false) {
		this.#ondictated = ondictated;
		this.#blocked = blocked;
	}

	get active(): boolean {
		return this.phase !== 'idle';
	}

	get timer(): string {
		return clock(this.elapsed);
	}

	press(e: PointerEvent) {
		e.preventDefault();
		if (!this.#armed()) return;
		this.#act(this.#gesture.down(Date.now()));
		this.#awaitRelease(e.pointerId);
	}

	key(e: KeyboardEvent) {
		if (e.key !== 'Enter' && e.key !== ' ') return;
		e.preventDefault();
		this.toggle();
	}

	toggle() {
		if (this.phase === 'transcribing') return;
		if (this.phase === 'idle' && !this.#armed()) return;
		this.#act(this.#gesture.toggle(Date.now()));
	}

	cancel() {
		this.#gesture.reset();
		this.#unlistenRelease();
		this.#stopClock();
		if (this.phase === 'recording') this.phase = 'idle';
		this.#dictation.cancel();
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
			this.#act(this.#gesture.up(Date.now()));
		};
		window.addEventListener('pointerup', done, true);
		window.addEventListener('pointercancel', done, true);
		this.#unlisten = () => {
			window.removeEventListener('pointerup', done, true);
			window.removeEventListener('pointercancel', done, true);
		};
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

	async #begin() {
		this.phase = 'recording';
		this.levels = [];
		this.#startClock();
		try {
			await this.#dictation.start();
			if (!this.#gesture.recording) return;
			if (!this.#dictation.recording) this.cancel();
		} catch (e) {
			this.cancel();
			toasts.error(errMessage(e));
		}
	}

	async #finish() {
		this.#stopClock();
		if (this.phase !== 'recording') {
			this.#dictation.cancel();
			return;
		}
		this.phase = 'transcribing';
		let text = '';
		try {
			text = await this.#dictation.stop();
			if (!text) toasts.info(m.voice_dictation_empty());
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			this.phase = 'idle';
		}
		if (text) this.#ondictated(text);
	}
}
