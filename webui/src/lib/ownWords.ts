/** What one key, one suggestion or one correction brings at the most, in words
 *  and in characters. A phone's keyboard hands over its clipboard as plain
 *  inserted text, so of that only a single word is taken for typed. */
const INSERTED = [1, 24] as const;
const COMPOSED = [2, 40] as const;
/** Scripts that put no spaces between words. */
const UNSPACED = /[\u3040-\u30ff\u3400-\u9fff\u0e00-\u0eff]/;
const MOST_UNSPACED = 6;

const BY_HAND = new Set([
	'insertText',
	'insertCompositionText',
	'insertFromComposition',
	'insertLineBreak',
	'insertParagraph',
	'insertReplacementText'
]);

/** What `after` holds that `before` did not, at the one place they differ. */
export function inserted(before: string, after: string): string {
	const most = Math.min(before.length, after.length);
	let head = 0;
	while (head < most && before[head] === after[head]) head++;
	let tail = 0;
	while (tail < most - head && before[before.length - 1 - tail] === after[after.length - 1 - tail]) tail++;
	return after.slice(head, after.length - tail);
}

function atOnce(text: string, inputType: string): boolean {
	const plain = inputType === 'insertText';
	const [mostWords, mostChars] = plain ? INSERTED : COMPOSED;
	const words = text.split(/\s+/).filter(Boolean).length;
	if (words > mostWords || text.length > mostChars || (words > 0 && /[\r\n]/.test(text))) return false;
	return !plain || text.length <= MOST_UNSPACED || !UNSPACED.test(text);
}

/** Whether a field holds only what the person typed or dictated. Anything it
 *  didn't see being typed makes it no, until the field is empty again. */
export class OwnWords {
	/** The text as far as it is theirs; `null` once something else came in. */
	#text: string | null = '';

	/** An `input` event left `after` in the field. Runs before anything else can see it. */
	typed(e: Pick<InputEvent, 'isTrusted' | 'inputType'>, after: string) {
		if (after === '') this.#text = '';
		if (this.#text === null || after === '') return;
		const byHand = e.isTrusted && (BY_HAND.has(e.inputType) || e.inputType?.startsWith('delete'));
		this.#text = byHand && atOnce(inserted(this.#text, after), e.inputType) ? after : null;
	}

	/** The person said what was added. */
	said(after: string) {
		if (this.#text !== null) this.#text = after;
	}

	/** The field holds `now`, whoever put it there. */
	holds(now: string) {
		if (now === '') this.#text = '';
		else if (now !== this.#text) this.#text = null;
	}

	/** Whether all of `now` is theirs. */
	are(now: string): boolean {
		return now !== '' && now === this.#text;
	}
}
