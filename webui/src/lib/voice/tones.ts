/** The soft sounds that tell, without looking, what became of a message.
 *  Rendered here, so there is no file to load when one is due. */
export type VoiceTone = 'sent' | 'unsent';

/** A note glides from `from` to `to` (Hz), and fades out over its length. */
export interface Note {
	from: number;
	to: number;
	atMs: number;
	ms: number;
	gain: number;
}

/** No note goes below 500 Hz: the speech detector takes those for a voice. */
export const TONES: Record<VoiceTone, readonly Note[]> = {
	sent: [
		{ from: 659, to: 659, atMs: 0, ms: 110, gain: 0.8 },
		{ from: 880, to: 880, atMs: 80, ms: 200, gain: 1 }
	],
	unsent: [
		{ from: 784, to: 784, atMs: 0, ms: 150, gain: 0.9 },
		{ from: 587, to: 587, atMs: 130, ms: 270, gain: 1 }
	]
};

const PEAK = 0.14;
/** In whisper mode the room is quiet. */
const QUIET = 0.5;
const ATTACK_MS = 12;
/** A little of the octave above, for a rounder sound. */
const OCTAVE = 0.15;
/** How far a note has faded by its end. */
const FADE = 5;

export function renderTone(
	notes: readonly Note[],
	sampleRate: number,
	quiet = false
): Float32Array<ArrayBuffer> {
	const peak = quiet ? PEAK * QUIET : PEAK;
	const at = (ms: number) => Math.round((ms * sampleRate) / 1000);
	const out = new Float32Array(Math.max(...notes.map((n) => at(n.atMs) + at(n.ms))));
	for (const n of notes) {
		const length = at(n.ms);
		let phase = 0;
		for (let i = 0; i < length; i++) {
			const t = i / length;
			phase += (2 * Math.PI * n.from * (n.to / n.from) ** t) / sampleRate;
			const attack = Math.sin((Math.PI / 2) * Math.min(1, i / at(ATTACK_MS))) ** 2;
			const fade = Math.exp(-FADE * t) * (1 - t);
			const wave = Math.sin(phase) + OCTAVE * Math.sin(2 * phase);
			out[at(n.atMs) + i] += peak * n.gain * attack * fade * wave;
		}
	}
	return out;
}

type Output = AudioContext & { setSinkId?: (id: string) => Promise<void> };

export class TonePlayer {
	private ctx: Output | null = null;
	private live = false;
	private sounding = 0;
	private readonly speaker: () => string | undefined;

	constructor(speaker: () => string | undefined = () => undefined) {
		this.speaker = speaker;
	}

	/** Call from a user gesture: only then may a page make sound later on. */
	unlock() {
		this.live = true;
		try {
			this.ctx ??= new AudioContext();
			void this.ctx.resume().catch(() => {});
		} catch {
			/* no audio output: voice goes on without the sounds */
		}
	}

	play(tone: VoiceTone, quiet = false) {
		const ctx = this.ctx;
		if (!ctx) return;
		void ctx.setSinkId?.(this.speaker() ?? '').catch(() => {});
		void ctx.resume().catch(() => {});
		const samples = renderTone(TONES[tone], ctx.sampleRate, quiet);
		const buffer = ctx.createBuffer(1, samples.length, ctx.sampleRate);
		buffer.copyToChannel(samples, 0);
		const source = ctx.createBufferSource();
		source.buffer = buffer;
		source.connect(ctx.destination);
		source.onended = () => {
			this.sounding--;
			this.rest();
		};
		this.sounding++;
		source.start();
	}

	/** Voice ended: the audio output is let go, after what still sounds. */
	release() {
		this.live = false;
		this.rest();
	}

	private rest() {
		if (!this.live && !this.sounding) void this.ctx?.suspend().catch(() => {});
	}
}
