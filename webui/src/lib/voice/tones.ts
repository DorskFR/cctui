/** The soft sounds that tell, without looking, what became of a message.
 *  Rendered here, so there is no file to load when one is due. */
export type VoiceTone = 'sent' | 'unsent' | 'aside' | 'mute' | 'unmute';

/** One tap on a small wooden block. */
export interface Tap {
	/** Its lowest tone, in Hz. */
	hz: number;
	atMs: number;
	/** How long it rings. */
	ms: number;
	gain: number;
}

/** Rising when sent, low and level when not; two light knocks and a lower one when
 *  another session asks to speak. Falling when the
 *  microphone goes off, rising when it goes on: far apart, to be told from each other. */
export const TONES: Record<VoiceTone, readonly Tap[]> = {
	sent: [
		{ hz: 349, atMs: 0, ms: 200, gain: 0.125 },
		{ hz: 440, atMs: 100, ms: 260, gain: 0.156 }
	],
	unsent: [
		{ hz: 294, atMs: 0, ms: 220, gain: 0.226 },
		{ hz: 294, atMs: 150, ms: 260, gain: 0.226 }
	],
	aside: [
		{ hz: 392, atMs: 0, ms: 120, gain: 0.11 },
		{ hz: 392, atMs: 100, ms: 120, gain: 0.11 },
		{ hz: 330, atMs: 210, ms: 230, gain: 0.14 }
	],
	mute: [
		{ hz: 440, atMs: 0, ms: 280, gain: 0.13 },
		{ hz: 220, atMs: 260, ms: 480, gain: 0.19 }
	],
	unmute: [
		{ hz: 220, atMs: 0, ms: 280, gain: 0.16 },
		{ hz: 440, atMs: 260, ms: 480, gain: 0.15 }
	]
};

/** Where the taps of each session lie when voice covers several: at most the
 *  usual pitch, a high tap is unpleasant. */
const SESSION_PITCHES: readonly number[] = [1, 0.89, 0.79, 0.71];

/** The same for a session every time. */
export function sessionPitch(id: string): number {
	let hash = 0;
	for (const c of id) hash = (hash * 31 + c.charCodeAt(0)) % 65_521;
	return SESSION_PITCHES[hash % SESSION_PITCHES.length];
}

/** The tones of the block, each as [pitch over the lowest, level, share of the
 *  ring it lasts]. The upper ones are what a phone speaker still plays. */
const WOOD: readonly [number, number, number][] = [
	[1, 1, 0.55],
	[2.57, 0.45, 0.3],
	[4.9, 0.12, 0.15]
];

/** The knock of the mallet: a little dull noise. */
const KNOCK = 0.8;
const KNOCK_MS = 7;
const KNOCK_HZ = 977;

/** Every pitch in each sound. */
export const TONE_HZ: Record<VoiceTone, readonly number[]> = {
	sent: pitches(TONES.sent),
	unsent: pitches(TONES.unsent),
	aside: pitches(TONES.aside),
	mute: pitches(TONES.mute),
	unmute: pitches(TONES.unmute)
};

function pitches(taps: readonly Tap[]): number[] {
	return taps.flatMap(({ hz }) => WOOD.map(([ratio]) => hz * ratio));
}

/** In whisper mode the room is quiet. */
const QUIET = 0.5;
const ATTACK_MS = 3;
const RELEASE_MS = 20;
/** How far a tap has faded by its end. */
const FADE = 5.5;

export function renderTone(
	taps: readonly Tap[],
	sampleRate: number,
	quiet = false,
	pitch = 1
): Float32Array<ArrayBuffer> {
	const at = (ms: number) => Math.round((ms * sampleRate) / 1000);
	const out = new Float32Array(Math.max(...taps.map((t) => at(t.atMs) + at(t.ms))));
	const dull = 1 - Math.exp((-2 * Math.PI * KNOCK_HZ) / sampleRate);
	for (const tap of taps) {
		const length = at(tap.ms);
		const gain = quiet ? tap.gain * QUIET : tap.gain;
		let seed = 569;
		let knock = 0;
		for (let i = 0; i < length; i++) {
			const attack = Math.sin((Math.PI / 2) * Math.min(1, i / at(ATTACK_MS))) ** 2;
			const release = Math.min(1, (length - i) / at(RELEASE_MS));
			seed = (seed * 16_807) % 2_147_483_647;
			knock += ((2 * seed) / 2_147_483_647 - 1 - knock) * dull;
			let wave = KNOCK * knock * Math.exp(-i / at(KNOCK_MS));
			for (const [ratio, level, ring] of WOOD) {
				const fade = Math.exp((-FADE * i) / (length * ring));
				wave += level * fade * Math.sin((2 * Math.PI * tap.hz * pitch * ratio * i) / sampleRate);
			}
			out[at(tap.atMs) + i] += gain * attack * release * wave;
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

	play(tone: VoiceTone, quiet = false, pitch = 1) {
		const ctx = this.ctx;
		if (!ctx) return;
		void ctx.setSinkId?.(this.speaker() ?? '').catch(() => {});
		void ctx.resume().catch(() => {});
		const samples = renderTone(TONES[tone], ctx.sampleRate, quiet, pitch);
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
