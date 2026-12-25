/** The search of the documentation: the index is made at build time, the rest runs in the browser. */
import type { Block, Doc } from './docs.server.ts';

/** One heading of a page with the text below it; the start of a page has no heading. */
export type Section = { page: string; heading: string; href: string; text: string[] };
export type Part = { text: string; hit: boolean };
export type Result = { page: Part[]; heading: Part[]; href: string; excerpt: Part[] };

const ENTITIES: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', '#39': "'", nbsp: ' ' };

/** The lines of a rendered block: one per paragraph, list item, table row or line of code. */
function lines(block: Block): string[] {
	if (block.kind === 'heading') return [];
	if (block.kind === 'shot') return [block.alt];
	const source =
		block.kind === 'code'
			? block.code
			: block.html
					.replace(/<\/(p|li|tr|h\d)>|<br\s*\/?>/g, '\n')
					.replace(/<\/t[dh]>/g, ' ')
					.replace(/<[^>]*>/g, '')
					.replace(/&(#?\w+);/g, (whole, name) => ENTITIES[name] ?? whole);
	return source
		.split('\n')
		.map((line) => line.replace(/\s+/g, ' ').trim())
		.filter(Boolean);
}

export function sectionsOf(doc: Doc, href: string): Section[] {
	const sections: Section[] = [{ page: doc.title, heading: '', href, text: [doc.description] }];
	for (const block of doc.blocks) {
		if (block.kind === 'heading')
			sections.push({ page: doc.title, heading: block.text, href: `${href}#${block.id}`, text: [] });
		else sections[sections.length - 1].text.push(...lines(block));
	}
	return sections;
}

const WORD = /[\p{L}\p{N}]+/gu;
const words = (text: string) => text.toLowerCase().match(WORD) ?? [];

/** Whether one letter added, missing, wrong or swapped with its neighbour turns `a` into `b`. */
export function oneTypo(a: string, b: string): boolean {
	if (Math.abs(a.length - b.length) > 1) return false;
	let start = 0;
	while (start < a.length && a[start] === b[start]) start++;
	const [x, y] = [a.slice(start), b.slice(start)];
	return (
		x.slice(1) === y.slice(1) ||
		x.slice(1) === y ||
		x === y.slice(1) ||
		(x[0] === y[1] && x[1] === y[0] && x.slice(2) === y.slice(2))
	);
}

type Match = (word: string) => number;

/**
 * How well a word fits: whole word, beginning of a word, or, only when the index has neither, a typo.
 * A word of one or two letters begins too many others, so it counts whole where the index has it.
 */
function matcher(query: string, vocabulary: Set<string>): Match {
	const exact: Match = (word) => (word === query ? 1 : word.startsWith(query) ? 0.7 : 0);
	if (query.length < 3 && vocabulary.has(query)) return (word) => (word === query ? 1 : 0);
	if (query.length < 4) return exact;
	for (const word of vocabulary) if (exact(word)) return exact;
	return (word) =>
		oneTypo(query, word) || (word.length > query.length && oneTypo(query, word.slice(0, query.length)))
			? 0.4
			: 0;
}

const best = (text: string, match: Match) => Math.max(0, ...words(text).map(match));

type Hit = (word: string) => boolean;

function mark(text: string, hit: Hit): Part[] {
	const parts: Part[] = [];
	let end = 0;
	for (const found of text.matchAll(WORD)) {
		if (!hit(found[0])) continue;
		if (found.index > end) parts.push({ text: text.slice(end, found.index), hit: false });
		end = found.index + found[0].length;
		parts.push({ text: found[0], hit: true });
	}
	if (end < text.length) parts.push({ text: text.slice(end), hit: false });
	return parts;
}

const MAX_EXCERPT = 150;

function excerpt(section: Section, matches: Match[], hit: Hit): Part[] {
	const sentences = section.text.flatMap((line) => line.split(/(?<=[.!?:]) (?=\S)/));
	let sentence = sentences[0] ?? '';
	let top = 0;
	for (const candidate of sentences) {
		const score = matches.reduce((sum, match) => sum + best(candidate, match), 0);
		if (score > top) [sentence, top] = [candidate, score];
	}
	if (sentence.length > MAX_EXCERPT) {
		const first = [...sentence.matchAll(WORD)].find(([word]) => hit(word))?.index ?? 0;
		const from = first < MAX_EXCERPT - 40 ? 0 : sentence.indexOf(' ', first - 60) + 1;
		const cut = sentence.lastIndexOf(' ', from + MAX_EXCERPT);
		const to = sentence.length - from <= MAX_EXCERPT ? sentence.length : cut > from ? cut : from + MAX_EXCERPT;
		sentence = `${from ? '… ' : ''}${sentence.slice(from, to)}${to < sentence.length ? ' …' : ''}`;
	}
	return mark(sentence, hit);
}

/** The sections that contain every word of the query, the best first. */
export function search(index: Section[], query: string, limit = 20): Result[] {
	const asked = [...new Set(words(query))];
	if (!asked.length) return [];
	const vocabulary = new Set(
		index.flatMap((s) => [s.page, s.heading, ...s.text].flatMap((text) => words(text)))
	);
	const matches = asked.map((word) => matcher(word, vocabulary));
	const hit: Hit = (word) => matches.some((match) => match(word.toLowerCase()) > 0);

	const found: { section: Section; score: number }[] = [];
	for (const section of index) {
		let score = 0;
		let own = false;
		const complete = matches.every((match) => {
			const page = best(section.page, match);
			const heading = best(section.heading, match);
			const text = section.text.flatMap((line) => words(line)).map(match).filter(Boolean);
			// The title of a page belongs to its first section; to the others it only lends a word.
			const title = section.heading ? page : page * 12;
			if (heading || text.length || (page && !section.heading)) own = true;
			const inText = text.length ? Math.max(...text) * (1 + Math.min(text.length, 5) / 5) : 0;
			score += title + heading * 10 + inText;
			return page || heading || text.length;
		});
		if (complete && own) found.push({ section, score });
	}
	return found
		.sort((a, b) => b.score - a.score)
		.slice(0, limit)
		.map(({ section }) => ({
			page: mark(section.page, hit),
			heading: mark(section.heading, hit),
			href: section.href,
			excerpt: excerpt(section, matches, hit)
		}));
}
