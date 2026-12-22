/** Whisper mode: a whisper has no voicing, which is what the detector scores,
 *  so it rarely reaches the detector's defaults even when it is loud. */

/** Options `MicVAD` takes in place of its defaults (0.3, 0.25, 400 ms). */
export const WHISPER_DETECTION = {
	positiveSpeechThreshold: 0.15,
	negativeSpeechThreshold: 0.1,
	minSpeechMs: 200
} as const;

/** Input level that counts as a voice in dictation, in place of `SPEECH_RMS`. */
export const WHISPER_RMS = 0.004;
