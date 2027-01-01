/** What was picked and typed in a question form that is not sent yet. The form
 *  moves between the transcript and the place above the composer, and is a new
 *  component there. */
export interface AskDraft {
	chosen: number[][];
	other: string[];
}

const KEEP = 20;
const drafts = new Map<string, AskDraft>();

interface Asked {
	question: string;
	multiSelect?: boolean;
	options: readonly { label: string }[];
}

/** Picks are positions, so they fit only the same options in the same order. */
export const askSignature = (questions: readonly Asked[]) =>
	JSON.stringify(questions.map((q) => [q.question, !!q.multiSelect, q.options.map((o) => o.label)]));

export function askDraft(scope: string, questions: readonly Asked[]): AskDraft | null {
	const held = drafts.get(`${scope}\0${askSignature(questions)}`);
	return held && held.chosen.length === questions.length ? held : null;
}

export function keepAskDraft(
	scope: string,
	questions: readonly Asked[],
	draft: AskDraft | null
) {
	const key = `${scope}\0${askSignature(questions)}`;
	drafts.delete(key);
	if (!draft || (draft.chosen.every((c) => !c.length) && draft.other.every((o) => !o))) return;
	drafts.set(key, draft);
	trim(drafts);
}

const planDrafts = new Map<string, string>();

/** What was typed about a plan and is not sent yet. */
export const planDraft = (scope: string, plan: string) => planDrafts.get(`${scope}\0${plan}`) ?? '';

export function keepPlanDraft(scope: string, plan: string, text: string) {
	const key = `${scope}\0${plan}`;
	planDrafts.delete(key);
	if (!text) return;
	planDrafts.set(key, text);
	trim(planDrafts);
}

function trim(held: Map<string, unknown>) {
	if (held.size > KEEP) held.delete(held.keys().next().value as string);
}
