/** The soft sounds that tell, without looking, what became of a message.
 *  Rendered here, so there is no file to load when one is due. */
export type VoiceTone = 'sent' | 'unsent';

/** One stroke on a small singing bowl. */
export interface Stroke {
	/** Its lowest tone, in Hz. */
	hz: number;
	atMs: number;
	/** How long it rings. */
	ms: number;
	gain: number;
}

/** Rising when sent, falling when not. */
export const TONES: Record<VoiceTone, readonly Stroke[]> = {
	sent: [
		{ hz: 330, atMs: 0, ms: 420, gain: 0.076 },
		{ hz: 440, atMs: 120, ms: 470, gain: 0.109 }
	],
	unsent: [
		{ hz: 392, atMs: 0, ms: 380, gain: 0.117 },
		{ hz: 294, atMs: 150, ms: 440, gain: 0.146 }
	]
};

/** The tones of a bowl, each as [pitch over the lowest, level, share of the
 *  ring it lasts]. The upper ones are what a phone speaker still plays. */
const BOWL: readonly [number, number, number][] = [
	[1, 0.8, 1],
	[1.006, 0.4, 1],
	[2.71, 0.42, 0.7],
	[5.15, 0.14, 0.4]
];

/** Every pitch in each sound. */
export const TONE_HZ: Record<VoiceTone, readonly number[]> = {
	sent: pitches(TONES.sent),
	unsent: pitches(TONES.unsent)
};

function pitches(strokes: readonly Stroke[]): number[] {
	return strokes.flatMap(({ hz }) => BOWL.map(([ratio]) => hz * ratio));
}

/** In whisper mode the room is quiet. */
const QUIET = 0.5;
const ATTACK_MS = 35;
const RELEASE_MS = 20;
/** How far a stroke has faded by its end. */
const FADE = 5.5;

export function renderTone(
	strokes: readonly Stroke[],
	sampleRate: number,
	quiet = false
): Float32Array<ArrayBuffer> {
	const at = (ms: number) => Math.round((ms * sampleRate) / 1000);
	const out = new Float32Array(Math.max(...strokes.map((s) => at(s.atMs) + at(s.ms))));
	for (const s of strokes) {
		const length = at(s.ms);
		const gain = quiet ? s.gain * QUIET : s.gain;
		for (let i = 0; i < length; i++) {
			const attack = Math.sin((Math.PI / 2) * Math.min(1, i / at(ATTACK_MS))) ** 2;
			const release = Math.min(1, (length - i) / at(RELEASE_MS));
			let wave = 0;
			for (const [ratio, level, ring] of BOWL) {
				const fade = Math.exp((-FADE * i) / (length * ring));
				wave += level * fade * Math.sin((2 * Math.PI * s.hz * ratio * i) / sampleRate);
			}
			out[at(s.atMs) + i] += gain * attack * release * wave;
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
