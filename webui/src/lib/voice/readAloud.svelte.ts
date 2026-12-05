export type ReadMode = 'quick' | 'full';
export type ReadGesture = 'tap' | 'hold';

/** Matches the server's `SUMMARY_MIN_CHARS`: shorter text is read as written. */
export const SUMMARY_MIN_CHARS = 600;
export const READ_HOLD_MS = 500;

export const readAloud = $state<{ key: string | null; mode: ReadMode | null }>({
	key: null,
	mode: null
});

export function summarizes(text: string, canSummarize: boolean): boolean {
	return canSummarize && text.length > SUMMARY_MIN_CHARS;
}

export function nextRead(
	playing: { key: string | null; mode: ReadMode | null },
	key: string,
	gesture: ReadGesture,
	opts: { quickFirst: boolean; summarizes: boolean }
): ReadMode | 'stop' {
	const here = playing.key === key ? playing.mode : null;
	if (gesture === 'hold') return here === 'full' ? 'stop' : 'full';
	if (here === 'quick') return 'full';
	if (here === 'full') return 'stop';
	return opts.quickFirst && opts.summarizes ? 'quick' : 'full';
}
