import { silentWav } from './pushToTalk';

/** Less than any idle time after which the speech service drops its model. */
const AWAKE_MS = 2 * 60_000;
let askedAt = Number.NEGATIVE_INFINITY;

/** Loads the speech-to-text model while the user still speaks: after a pause the
 *  service has dropped it, and the first transcript would wait for it. */
export function wakeSpeech(transcribe: (clip: Blob) => Promise<unknown>): void {
	const now = Date.now();
	if (now - askedAt < AWAKE_MS) return;
	askedAt = now;
	transcribe(silentWav(0.5, 16_000)).catch(() => {
		askedAt = Number.NEGATIVE_INFINITY;
	});
}
