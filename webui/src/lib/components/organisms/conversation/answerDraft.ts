import { drafts } from '#lib/drafts.ts';

/** An answer that is not sent yet. */
export interface AnswerDraft {
	chosen: number[];
	text: string;
}

const KEY = 'cctui_needs_you_words';
const KEPT = 20;

function read(): [string, AnswerDraft][] {
	try {
		const stored: unknown = JSON.parse(drafts.get(KEY) || '[]');
		return Array.isArray(stored) ? (stored as [string, AnswerDraft][]) : [];
	} catch {
		return [];
	}
}

function write(all: [string, AnswerDraft][]) {
	drafts.set(KEY, all.length ? JSON.stringify(all.slice(-KEPT)) : '');
}

export const answerDraft = (item: string): AnswerDraft | null => read().find(([id]) => id === item)?.[1] ?? null;

export function keepAnswerDraft(item: string, draft: AnswerDraft) {
	const all = read();
	const others = all.filter(([id]) => id !== item);
	if (draft.text.trim() || draft.chosen.length) write([...others, [item, draft]]);
	else if (others.length < all.length) write(others);
}

/** These are settled: nobody goes on writing. */
export function dropAnswerDrafts(items: readonly string[]) {
	const all = read();
	const left = all.filter(([id]) => !items.includes(id));
	if (left.length < all.length) write(left);
}
