import type { Spot } from './echoGuard';
import { ENVELOPE_HOP_S, type Envelope, levelAround, measure } from './envelope';
import { floatToPcm16 } from './pcm';
import { type AudioLike, releaseAudio } from './player';

export type MuteWord = 'muted' | 'unmuted';

export interface MuteWordsOptions {
	/** In the language of the page. */
	text: (word: MuteWord) => string;
	/** Has it said by the speech service. */
	make: (text: string, voice: string, signal: AbortSignal) => Promise<Blob>;
	speed: () => number;
	speaker?: () => string | undefined;
	route?: (audio: AudioLike, speaker?: string) => void;
	createAudio?: () => AudioLike & { volume?: number };
	createUrl?: (blob: Blob) => string;
	clip?: (blob: Blob) => Promise<Clip>;
}

export interface Clip {
	blob: Blob;
	/** Null where the browser cannot tell what it sounds like. */
	sound: Envelope | null;
}

interface Made {
	url: string;
	sound: Envelope | null;
}

const CLIP_HZ = 24_000;
/** Quieter than this share of its loudest moment, nothing is said yet or any more. */
const SILENCE = 0.03;
const MARGIN_S = 0.04;

/** The word without the silence around it: it starts when it is asked for. */
export async function trimmed(blob: Blob): Promise<Clip> {
	try {
		const audio = await new OfflineAudioContext(1, 1, CLIP_HZ).decodeAudioData(await blob.arrayBuffer());
		const samples = audio.getChannelData(0);
		const { levels } = measure(samples, CLIP_HZ);
		const loud = (level: number) => level > SILENCE * Math.max(...levels);
		const at = (hop: number, margin: number) => Math.max(0, Math.round((hop * ENVELOPE_HOP_S + margin) * CLIP_HZ));
		const word = samples.slice(at(levels.findIndex(loud), -MARGIN_S), at(levels.findLastIndex(loud) + 1, MARGIN_S));
		return { blob: wav(word, CLIP_HZ), sound: measure(word, CLIP_HZ) };
	} catch {
		return { blob, sound: null };
	}
}

function wav(samples: Float32Array, rate: number): Blob {
	const pcm = floatToPcm16(samples);
	const head = new DataView(new ArrayBuffer(44));
	const text = (at: number, s: string) => {
		for (let i = 0; i < s.length; i++) head.setUint8(at + i, s.charCodeAt(i));
	};
	text(0, 'RIFF');
	head.setUint32(4, 36 + pcm.byteLength, true);
	text(8, 'WAVEfmt ');
	head.setUint32(16, 16, true);
	head.setUint16(20, 1, true);
	head.setUint16(22, 1, true);
	head.setUint32(24, rate, true);
	head.setUint32(28, rate * 2, true);
	head.setUint16(32, 2, true);
	head.setUint16(34, 16, true);
	text(36, 'data');
	head.setUint32(40, pcm.byteLength, true);
	return new Blob([head, pcm], { type: 'audio/wav' });
}

/** A service that takes longer has the word made for the next time. */
const MAKE_MS = 20_000;
/** In whisper mode the room is quiet. */
const QUIET = 0.5;
/** A word of unknown length is over by then. */
const WORD_S = 3;
/** A phone may pause it for good: it counts as over this long after it should be. */
const LATE_MS = 1000;

/** "Muted" and "Unmuted", said by the page: made once for each voice and then
 *  kept, so that saying one waits for nothing. */
export class MuteWords {
	private readonly making = new Set<string>();
	private readonly made = new Map<string, Made>();
	private current: { audio: AudioLike; made: Made; late: ReturnType<typeof setTimeout>; end: () => void } | null = null;
	private readonly opts: MuteWordsOptions;

	constructor(opts: MuteWordsOptions) {
		this.opts = opts;
	}

	get playing(): boolean {
		return this.current !== null;
	}

	/** As the player says it of a reply. */
	get level(): number {
		if (!this.current) return 0;
		const { sound } = this.current.made;
		const at = this.current.audio.currentTime;
		return sound && at !== undefined ? levelAround(sound, at) : 1;
	}

	get spot(): Spot | null {
		const at = this.current?.audio.currentTime;
		const sound = this.current?.made.sound;
		return sound && at !== undefined ? { sound, at, rate: this.current?.audio.playbackRate ?? 1 } : null;
	}

	/** Has both made in this voice, if they are not yet. */
	prepare(voice: string) {
		for (const word of ['muted', 'unmuted'] as const) void this.fetch(this.opts.text(word), voice);
	}

	private async fetch(text: string, voice: string) {
		const key = `${voice}\n${text}`;
		if (this.made.has(key) || this.making.has(key)) return;
		this.making.add(key);
		try {
			const blob = await this.opts.make(text, voice, AbortSignal.timeout(MAKE_MS));
			const clip = await (this.opts.clip ?? trimmed)(blob);
			this.made.set(key, { url: (this.opts.createUrl ?? URL.createObjectURL)(clip.blob), sound: clip.sound });
		} catch {
			// The service is away: tones stand in, and the next call tries again.
		} finally {
			this.making.delete(key);
		}
	}

	/** False when it cannot be said at once. `ended` is told when it is over. */
	say(word: MuteWord, voice: string, quiet: boolean, ended: () => void): boolean {
		this.stop();
		const made = this.made.get(`${voice}\n${this.opts.text(word)}`);
		if (!made) {
			this.prepare(voice);
			return false;
		}
		const audio = this.opts.createAudio?.() ?? new Audio();
		audio.src = made.url;
		this.opts.route?.(audio, this.opts.speaker?.());
		audio.playbackRate = this.opts.speed();
		if (quiet) (audio as { volume?: number }).volume = QUIET;
		const over = () => {
			if (this.current?.audio === audio) this.stop();
		};
		const long = made.sound ? made.sound.levels.length * ENVELOPE_HOP_S : WORD_S;
		const late = setTimeout(over, (long / audio.playbackRate) * 1000 + LATE_MS);
		this.current = { audio, made, late, end: ended };
		audio.onended = over;
		audio.onerror = over;
		void audio.play().catch(over);
		return true;
	}

	stop() {
		const { current } = this;
		if (!current) return;
		this.current = null;
		clearTimeout(current.late);
		releaseAudio(current.audio);
		current.end();
	}
}
