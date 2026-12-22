import { rms } from './pcm';

export const ENVELOPE_HOP_S = 0.02;

/** The level of a sound file every `ENVELOPE_HOP_S`; null where the browser
 *  plays the format but cannot decode it. */
export async function envelope(blob: Blob): Promise<number[] | null> {
	const Ctx = globalThis.OfflineAudioContext;
	if (typeof Ctx !== 'function') return null;
	try {
		const audio = await new Ctx(1, 1, 16_000).decodeAudioData(await blob.arrayBuffer());
		const samples = audio.getChannelData(0);
		const hop = Math.round(audio.sampleRate * ENVELOPE_HOP_S);
		return Array.from({ length: Math.ceil(samples.length / hop) }, (_, i) =>
			rms(samples.subarray(i * hop, (i + 1) * hop))
		);
	} catch {
		return null;
	}
}
