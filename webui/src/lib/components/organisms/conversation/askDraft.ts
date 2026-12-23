/** What was picked and typed in a question form that is not sent yet. The form
 *  moves between the transcript and the place above the composer, and is a new
 *  component there. */
export interface AskDraft {
	chosen: number[][];
	other: string[];
}

const KEEP = 20;
const drafts = new Map<string, AskDraft>();

export const askSignature = (questions: readonly { question: string }[]) =>
	questions.map((q) => q.question).join('\0');

export function askDraft(scope: string, questions: readonly { question: string }[]): AskDraft | null {
	const held = drafts.get(`${scope}\0${askSignature(questions)}`);
	return held && held.chosen.length === questions.length ? held : null;
}

export function keepAskDraft(
	scope: string,
	questions: readonly { question: string }[],
	draft: AskDraft | null
) {
	const key = `${scope}\0${askSignature(questions)}`;
	drafts.delete(key);
	if (!draft || (draft.chosen.every((c) => !c.length) && draft.other.every((o) => !o))) return;
	drafts.set(key, draft);
	if (drafts.size > KEEP) drafts.delete(drafts.keys().next().value as string);
}
