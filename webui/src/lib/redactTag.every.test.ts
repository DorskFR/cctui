import { afterAll, expect, it } from 'vitest';
import {
	USER_REDACTED,
	hasUnclosedTag,
	redactStoredText,
	redactUserSpans,
	redactedSegments,
	redactedSpans,
	wrapRedacted
} from './redactTag';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 10) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

/** Every sequence of up to `max` pieces. */
function* lines(pieces: string[], max: number): Generator<string[]> {
	yield [];
	if (max === 0) return;
	for (const line of lines(pieces, max - 1)) for (const piece of pieces) yield [piece, ...line];
}

const OPENS = ['<redacted>', '<REDacted>'];
const CLOSES = ['</redacted>', '</redactED>'];
const PIECES = [...OPENS, ...CLOSES, 'a', 'é"\\', '🔑\n', '$&', '<red'];

/** The text cut into plain and hidden parts: a tag hides what follows it up to the first closing
 *  tag; an empty pair and a tag that is never closed are plain. */
function parts(line: string[]) {
	const out: { text: string; hidden: boolean }[] = [];
	let open = false;
	for (let i = 0; i < line.length; i++) {
		const close = OPENS.includes(line[i]) ? line.findIndex((p, j) => j > i && CLOSES.includes(p)) : -1;
		if (OPENS.includes(line[i]) && close < 0) open = true;
		if (close > i + 1) {
			out.push({ text: line[i], hidden: false }, { text: line.slice(i + 1, close).join(''), hidden: true }, { text: line[close], hidden: false });
			i = close;
		} else if (close > 0) {
			out.push({ text: line[i] + line[close], hidden: false });
			i = close;
		} else out.push({ text: line[i], hidden: false });
	}
	return { out, open };
}

const masked = (out: { text: string; hidden: boolean }[]) =>
	out.map((p, i) => (p.hidden ? USER_REDACTED : out[i + 1]?.hidden || out[i - 1]?.hidden ? '' : p.text)).join('');

// Exactly what a pair of tags encloses is hidden, in plain text, in every string of a JSON document
// and in the composer; the rest stays. Every text of up to four of nine pieces.
it('hides what the tags enclose', () => {
	for (const line of lines(PIECES, 4)) {
		const text = line.join('');
		const { out, open } = parts(line);
		const want = masked(out);
		const values = out.filter((p) => p.hidden).map((p) => p.text);
		same(text, redactUserSpans(text), want);
		same(text, redactStoredText(text), want);
		same(text, redactStoredText(JSON.stringify({ p: text, l: [[text], 1, null] })), JSON.stringify({ p: want, l: [[want], 1, null] }));
		same(text, redactedSpans(text).map((s) => s.value), values);
		same(text, redactedSpans(text).every((s) => redactUserSpans(text.slice(s.start, s.end)) === USER_REDACTED), true);
		same(text, hasUnclosedTag(text), open);
		const segments = redactedSegments(text);
		same(text, segments.map((s) => s.text).join(''), text);
		same(text, segments.filter((s) => s.mask).map((s) => s.text), values);
		same(text, redactedSegments(text, new Set(['a'])).filter((s) => s.mask).map((s) => s.text), values.filter((v) => v !== 'a'));
	}
	settle();
});

// Marking a part of untagged text hides exactly that part, whichever end comes first and however far
// past the text it reaches, and keeps it selected. Every pair of places.
it('marks a selection', () => {
	const text = 'aé "b\n🔑c';
	for (let a = 0; a <= text.length + 2; a++) {
		for (let b = 0; b <= text.length + 2; b++) {
			const [from, to] = [Math.min(a, b), Math.max(a, b)].map((n) => Math.min(Math.max(n, 0), text.length));
			const got = wrapRedacted(text, a, b);
			const mark = from === to ? '<redacted></redacted>' : USER_REDACTED;
			same([a, b], redactUserSpans(got.text), text.slice(0, from) + mark + text.slice(to));
			same([a, b], got.text.slice(got.selStart, got.selEnd), text.slice(from, to));
		}
	}
	settle();
});

// Marking a part of text that has tags hides all of that part, shows nothing that was hidden, loses
// no word and keeps the part selected. Every text of up to five pieces, every selection from piece
// to piece.
it('marks a selection beside other tags', () => {
	const words = (text: string) => text.replace(/<\/?redacted>|\[REDACTED:user\]/g, '');
	for (const line of lines(['<redacted>', '</redacted>', 'w'], 5)) {
		const pieces = line.map((p, i) => (p === 'w' ? 'vwxyz'[i] : p));
		const text = pieces.join('');
		const shown = words(redactUserSpans(text));
		for (let a = 0; a <= pieces.length; a++) {
			for (let b = a; b <= pieces.length; b++) {
				const [before, chosen] = [pieces.slice(0, a).join(''), pieces.slice(a, b).join('')];
				const got = wrapRedacted(text, before.length, before.length + chosen.length);
				const left = words(redactUserSpans(got.text));
				const input = [before, chosen, pieces.slice(b).join('')];
				same(input, [...left].filter((c) => !shown.includes(c) || chosen.includes(c)), []);
				same(input, words(got.text), words(text));
				const selected = got.text.slice(got.selStart, got.selEnd);
				same(input, [...words(chosen)].filter((c) => !selected.includes(c)), []);
			}
		}
	}
	settle();
});

// What is stored differs from what was written in the hidden values only: spaces, long numbers and
// repeated names stay, and a name is hidden like a value. Every document of up to three members.
it('stores a document as it was written', () => {
	const members: [string, string][] = [
		['"a" : 1.0', '"a" : 1.0'],
		['"n":12345678901234567890', '"n":12345678901234567890'],
		['"v": "x <redacted>p\\"\\n\\u00e9</redacted>"', `"v": "x ${USER_REDACTED}"`],
		['"<redacted>k</redacted>":[ ]', `"${USER_REDACTED}":[ ]`],
		['"e":"\\u003credacted>k</redacted>"', `"e":"${USER_REDACTED}"`]
	];
	for (const line of lines(['0', '1', '2', '3', '4'], 3)) {
		const doc = (side: 0 | 1) => `{ ${line.map((i) => members[Number(i)][side]).join(', ')} }`;
		same(doc(0), redactStoredText(doc(0)), doc(1));
	}
	settle();
});

// Text on both sides of a closed pair is no tag.
it('joins no tag around a pair', () => {
	for (const cut of [1, 4, 9]) {
		const text = `${'<redacted>'.slice(0, cut)}<redacted>v</redacted>${'<redacted>'.slice(cut)}`;
		same(text, hasUnclosedTag(text), false);
	}
	settle();
});
