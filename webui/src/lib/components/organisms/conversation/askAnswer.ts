import type { AskQuestion, Line } from './types';

export type AskOutcome =
	| { kind: 'answered'; answers: string[][] }
	| { kind: 'skipped' }
	| { kind: 'none' };

const ASK_TOOL = 'AskUserQuestion';
const SKIPPED = /doesn't want to proceed|declined to answer|hook error|tool use was rejected/i;
/** Words the owner gave with a refusal: no question shows them, so the line stays. */
const REASON = /the user said:\s*\S/i;
const RESULT_END = /"\s*\.?\s*(?:You can now continue[\s\S]*)?$/;

const head = (q: AskQuestion) => (q.header ? `**${q.header}** — ` : '');
const blockPrefix = (q: AskQuestion) => `${head(q)}${q.question}\n→ `;

/** The daemon types this text into the form for a free-text answer, so it
 * comes back verbatim in the user turn and sometimes inside the tool result. */
export function formatAnswerText(questions: AskQuestion[], answers: string[][]): string {
	return questions.map((q, qi) => `${blockPrefix(q)}${(answers[qi] ?? []).join(', ')}`).join('\n\n');
}

/** Option labels can contain ", ", so picks are matched as whole labels,
 * longest first; whatever follows the last label is the free text. */
export function splitPicks(q: AskQuestion, raw: string): string[] {
	let rest = raw.trim();
	const labels = q.options.map((o) => o.label).filter(Boolean).sort((x, y) => y.length - x.length);
	const out: string[] = [];
	while (rest) {
		const hit = labels.find((l) => rest === l || rest.startsWith(`${l}, `));
		if (!hit) break;
		out.push(hit);
		rest = rest.slice(hit.length + 2);
	}
	if (rest) out.push(rest);
	return out;
}

function sliceByMarkers(text: string, markers: string[]): string[] | null {
	const starts: number[] = [];
	let from = 0;
	for (const mk of markers) {
		const at = text.indexOf(mk, from);
		if (at < 0) return null;
		starts.push(at);
		from = at + mk.length;
	}
	return markers.map((mk, i) => {
		const start = starts[i] + mk.length;
		return text.slice(start, starts[i + 1]);
	});
}

/** Null when anything stands before the answer: the caller folds the whole
 * message away, and those words would go with it. */
export function parseAnswerText(questions: AskQuestion[], text: string): string[][] | null {
	if (!questions.length || !text.trim().startsWith(blockPrefix(questions[0]))) return null;
	const parts = sliceByMarkers(text.trim(), questions.map(blockPrefix));
	if (!parts) return null;
	return parts.map((p, qi) => splitPicks(questions[qi], p.replace(/\n\n$/, '')));
}

/** The answer in a user turn. Claude can deliver several queued messages as one
 * turn: with other words before the answer `whole` is false. */
function typedAnswer(questions: AskQuestion[], text: string): { answers: string[][]; whole: boolean } | null {
	const answers = parseAnswerText(questions, text);
	if (answers) return { answers, whole: true };
	const at = questions.length ? text.indexOf(`\n${blockPrefix(questions[0])}`) : -1;
	const later = at < 0 ? null : parseAnswerText(questions, text.slice(at));
	return later && { answers: later, whole: false };
}

/** Claude's result text: `…: "Q1"="A1", "Q2"="A2". You can now continue…`.
 * It names only the questions that got an answer, in any order. */
export function parseAskResult(questions: AskQuestion[], text: string): AskOutcome | null {
	const markers = questions.map((q) => `"${q.question}"="`);
	const starts = markers.map((mk) => text.indexOf(mk));
	const raws = starts.map((at, qi) => {
		if (at < 0) return null;
		const end = Math.min(...starts.filter((other) => other > at));
		const raw = text.slice(at + markers[qi].length, end);
		return raw.replace(end < text.length ? /",\s*$/ : RESULT_END, '');
	});
	if (raws.some((raw) => raw !== null)) {
		// The free-text path answers the first question with the whole flattened text.
		const flattened = parseAnswerText(questions, raws[0] ?? '');
		return { kind: 'answered', answers: flattened ?? raws.map((raw, qi) => splitPicks(questions[qi], raw ?? '')) };
	}
	if (SKIPPED.test(text)) return { kind: 'skipped' };
	return null;
}

export interface AskPairing {
	outcomes: Map<string, AskOutcome>;
	/** Ask lines followed by agent output: the prompt is no longer pending. */
	settled: Set<string>;
	/** Lines folded into an ask's record (its tool result, the answer echo). */
	consumed: Set<string>;
}

const lineKey = (ln: Line, i: number) => ln.key ?? `#${i}`;

export function pairAskAnswers(lines: Line[]): AskPairing {
	const outcomes = new Map<string, AskOutcome>();
	const settled = new Set<string>();
	const consumed = new Set<string>();
	const askIdx = lines.flatMap((ln, i) => (ln.ask ? [i] : []));
	const askOf = new Map(askIdx.map((i) => [lines[i].toolUseId, i]));
	/** The ask a result names by its call id; without one it goes by position. */
	const named = (ln: Line) => (ln.toolUseId ? askOf.get(ln.toolUseId) : undefined);
	askIdx.forEach((ai, n) => {
		const ask = lines[ai].ask ?? [];
		const key = lineKey(lines[ai], ai);
		const lo = n > 0 ? askIdx[n - 1] + 1 : 0;
		const hi = askIdx[n + 1] ?? lines.length;
		let outcome: AskOutcome = { kind: 'none' };
		for (let i = ai + 1; i < lines.length; i++) {
			const ln = lines[i];
			const own = named(ln) === ai;
			if (own || (i < hi && (ln.role === 'assistant' || ln.role === 'user' || ln.role === 'result'))) settled.add(key);
			if (outcome.kind !== 'none' || ln.role !== 'result' || ln.tool !== ASK_TOOL) continue;
			// Two ids that differ never belong together, even when the other question is not here.
			if (!own && (i >= hi || named(ln) !== undefined || (ln.toolUseId && lines[ai].toolUseId))) continue;
			// A result that can't be read stays in view as a line of its own.
			const read = parseAskResult(ask, ln.text ?? '');
			if (!read) continue;
			outcome = read;
			if (read.kind === 'answered' || !REASON.test(ln.text ?? '')) consumed.add(lineKey(ln, i));
		}
		for (let i = lo; i < hi; i++) {
			const ln = lines[i];
			if (ln.role !== 'user' || !ln.text || consumed.has(lineKey(ln, i))) continue;
			const typed = typedAnswer(ask, ln.text);
			if (!typed) continue;
			const { answers, whole } = typed;
			// Another answer than the recorded one belongs to another ask.
			if (outcome.kind === 'answered' && JSON.stringify(outcome.answers) !== JSON.stringify(answers)) continue;
			outcome = { kind: 'answered', answers };
			if (whole) consumed.add(lineKey(ln, i));
			break;
		}
		outcomes.set(key, outcome);
	});
	return { outcomes, settled, consumed };
}

/** First question of the newest transcript ask that already has an answer
 * or was skipped, so a replayed live prompt for it is not shown again. */
export function isAnsweredInTranscript(lines: Line[], pairing: AskPairing, question: string): boolean {
	for (let i = lines.length - 1; i >= 0; i--) {
		const ln = lines[i];
		if (ln.ask?.[0]?.question !== question) continue;
		return (pairing.outcomes.get(lineKey(ln, i))?.kind ?? 'none') !== 'none';
	}
	return false;
}

export { lineKey as askLineKey };
