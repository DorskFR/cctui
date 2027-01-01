export const DEFAULT_STOP_WORDS: readonly string[] = ['stop', 'wait', 'hold on', 'arrête', 'attends'];
export const MAX_STOP_WORDS = 20;
export const MAX_STOP_WORD_CHARS = 40;

/** Case, accents and punctuation do not matter. */
const plain = (text: string) =>
	text
		.normalize('NFKD')
		.replace(/[\u0300-\u036f]/g, '')
		.normalize('NFC')
		.toLowerCase()
		.replace(/[^\p{L}\p{N}]+/gu, ' ')
		.trim();

/** The words of a list as somebody types it. */
export function stopWords(raw: unknown): string[] {
	const list = typeof raw === 'string' ? raw.split(/[,;、，\n]/) : Array.isArray(raw) ? raw : [];
	const seen = new Set<string>();
	return list
		.flatMap((word) => {
			const said = typeof word === 'string' ? word.trim() : '';
			const key = plain(said);
			if (!key || said.length > MAX_STOP_WORD_CHARS || seen.has(key)) return [];
			seen.add(key);
			return [said];
		})
		.slice(0, MAX_STOP_WORDS);
}

/** Without spaces between its words. */
const JOINED = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}]/u;

export function says(text: string, word: string): boolean {
	const key = plain(word);
	return JOINED.test(key) ? plain(text).includes(key) : ` ${plain(text)} `.includes(` ${key} `);
}
