import { rms } from './pcm';
import { bandLevels } from './soundBands';

export const ENVELOPE_HOP_S = 0.02;

/** The level of a sound file every `ENVELOPE_HOP_S`, whole and by band. */
export interface Envelope {
	levels: number[];
	bands: number[][];
}

export function measure(samples: Float32Array, sampleRate: number): Envelope {
	const hop = Math.round(sampleRate * ENVELOPE_HOP_S);
	const pieces = Array.from({ length: Math.ceil(samples.length / hop) }, (_, i) =>
		samples.subarray(i * hop, (i + 1) * hop)
	);
	return { levels: pieces.map(rms), bands: pieces.map(bandLevels(sampleRate)) };
}

/** Null where the browser plays the format but cannot decode it. */
export async function envelope(blob: Blob): Promise<Envelope | null> {
	const Ctx = globalThis.OfflineAudioContext;
	if (typeof Ctx !== 'function') return null;
	try {
		const audio = await new Ctx(1, 1, 16_000).decodeAudioData(await blob.arrayBuffer());
		return measure(audio.getChannelData(0), audio.sampleRate);
	} catch {
		return null;
	}
}

/** What a sound was like between two moments of it, by band. */
export function bandsBetween({ bands }: Envelope, from: number, to: number): number[] {
	const part = bands.slice(Math.max(0, Math.floor(from / ENVELOPE_HOP_S)), Math.max(0, Math.floor(to / ENVELOPE_HOP_S) + 1));
	return [0, 1, 2].map((b) => part.reduce((sum, levels) => sum + levels[b], 0) / (part.length || 1));
}
