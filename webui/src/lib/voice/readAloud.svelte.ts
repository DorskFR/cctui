export type ReadMode = 'quick' | 'full';
export type ReadGesture = 'tap' | 'hold';

/** Matches the server's `SUMMARY_MIN_CHARS`: shorter text is read as written. */
export const SUMMARY_MIN_CHARS = 600;
export const READ_HOLD_MS = 500;

/** `pending`: tapped, waiting for the summary or the first audio bytes. */
export const readAloud = $state<{ key: string | null; mode: ReadMode | null; pending: boolean }>({
	key: null,
	mode: null,
	pending: false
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

/** Calling it again with the mode in flight stops that read. */
export type SpeakRead = (mode: ReadMode, onend: () => void) => Promise<'started' | 'stopped'>;

let request = 0;

function setRead(key: string | null, mode: ReadMode | null, pending: boolean) {
	readAloud.key = key;
	readAloud.mode = key ? mode : null;
	readAloud.pending = key ? pending : false;
}

export async function read(
	key: string,
	gesture: ReadGesture,
	opts: { quickFirst: boolean; summarizes: boolean },
	speak: SpeakRead
): Promise<void> {
	const mine = ++request;
	if (readAloud.pending && readAloud.key === key && readAloud.mode && gesture === 'tap') {
		const mode = readAloud.mode;
		setRead(null, null, false);
		await speak(mode, () => {});
		return;
	}
	const next = nextRead(readAloud, key, gesture, opts);
	const mode = next === 'stop' ? 'full' : next;
	if (next !== 'stop') setRead(key, mode, true);
	try {
		const outcome = await speak(mode, () => {
			if (readAloud.key === key && readAloud.mode === mode) setRead(null, null, false);
		});
		if (mine !== request) return;
		if (outcome === 'started') setRead(key, mode, false);
		else setRead(null, null, false);
	} catch (e) {
		if (mine === request) setRead(null, null, false);
		throw e;
	}
}
