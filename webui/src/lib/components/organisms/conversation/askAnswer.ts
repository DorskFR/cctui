import type { AskQuestion, Line } from './types';

export type AskOutcome =
	| { kind: 'answered'; answers: string[][] }
	| { kind: 'skipped' }
	| { kind: 'none' };

const ASK_TOOL = 'AskUserQuestion';
const SKIPPED = /doesn't want to proceed|declined to answer|hook error|tool use was rejected/i;
const RESULT_TAIL = /"\.\s*You can now continue/;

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

function sliceByMarkers(text: string, markers: string[], tail?: RegExp): string[] | null {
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
		const next = starts[i + 1];
		if (next !== undefined) return text.slice(start, next);
		const t = tail ? text.slice(start).search(tail) : -1;
		return t >= 0 ? text.slice(start, start + t) : text.slice(start);
	});
}

export function parseAnswerText(questions: AskQuestion[], text: string): string[][] | null {
	if (!questions.length) return null;
	const parts = sliceByMarkers(text.trim(), questions.map(blockPrefix));
	if (!parts) return null;
	return parts.map((p, qi) => splitPicks(questions[qi], p.replace(/\n\n$/, '')));
}

/** Claude's result text: `…: "Q1"="A1", "Q2"="A2". You can now continue…`. */
export function parseAskResult(questions: AskQuestion[], text: string): AskOutcome | null {
	if (!questions.length) return null;
	const markers = questions.map((q) => `"${q.question}"="`);
	const parts = sliceByMarkers(text, markers, RESULT_TAIL);
	if (parts) {
		const raws = parts.map((p, i) => (i < parts.length - 1 ? p.replace(/",\s*$/, '') : p.replace(/"\s*\.?\s*$/, '')));
		const flattened = parseAnswerText(questions, raws[0]);
		if (flattened) return { kind: 'answered', answers: flattened };
		return { kind: 'answered', answers: raws.map((r, qi) => splitPicks(questions[qi], r)) };
	}
	// The free-text path can answer only the first question with the whole
	// flattened text.
	const first = sliceByMarkers(text, [markers[0]], RESULT_TAIL);
	if (first) {
		const flattened = parseAnswerText(questions, first[0].replace(/"\s*\.?\s*$/, ''));
		if (flattened) return { kind: 'answered', answers: flattened };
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
	askIdx.forEach((ai, n) => {
		const ask = lines[ai].ask ?? [];
		const lo = n > 0 ? askIdx[n - 1] + 1 : 0;
		const hi = askIdx[n + 1] ?? lines.length;
		let fromResult: AskOutcome | null = null;
		let fromEcho: string[][] | null = null;
		for (let i = lo; i < hi; i++) {
			const ln = lines[i];
			if (i > ai && (ln.role === 'assistant' || ln.role === 'user' || ln.role === 'result'))
				settled.add(lineKey(lines[ai], ai));
			if (i > ai && !fromResult && ln.role === 'result' && ln.tool === ASK_TOOL) {
				fromResult = parseAskResult(ask, ln.text ?? '') ?? { kind: 'none' };
				consumed.add(lineKey(ln, i));
			} else if (!fromEcho && ln.role === 'user' && ln.text && !consumed.has(lineKey(ln, i))) {
				const echo = parseAnswerText(ask, ln.text);
				if (echo) {
					fromEcho = echo;
					consumed.add(lineKey(ln, i));
				}
			}
		}
		const outcome: AskOutcome =
			fromResult?.kind === 'answered'
				? fromResult
				: fromEcho
					? { kind: 'answered', answers: fromEcho }
					: (fromResult ?? { kind: 'none' });
		outcomes.set(lineKey(lines[ai], ai), outcome);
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
