/** A spoken sentence is a message's text without its markdown and web
 *  addresses, so letters and digits are what the two share. */
export function spokenLetters(text: string): string {
	return text
		.replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
		.replace(/https?:\/\/\S+|<\/?[a-z][^>]*>/gi, '')
		.replace(/[^\p{L}\p{N}]+/gu, '')
		.toLowerCase();
}

export interface SpokenCandidate {
	key?: string;
	role: string;
	text?: string;
}

/** The newest messages only: a voice reads what just arrived. */
const LOOK_BACK = 30;
/** Two letters are found in almost any message. */
const MIN_LETTERS = 3;

/** Which message a sentence is read from. `last` is the one read just before:
 *  of several that hold the sentence it wins, else the newest does. */
export function spokenLineKey(
	lines: readonly SpokenCandidate[],
	sentence: string,
	last: string | null = null
): string | null {
	const letters = spokenLetters(sentence);
	if (letters.length < MIN_LETTERS) return last;
	let newest: string | null = null;
	let left = LOOK_BACK;
	for (let i = lines.length - 1; i >= 0 && left > 0; i--) {
		const { key, role, text } = lines[i];
		if (role !== 'assistant' || !key || !text) continue;
		left--;
		if (!spokenLetters(text).includes(letters)) continue;
		if (key === last) return key;
		newest ??= key;
	}
	return newest;
}
