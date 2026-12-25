import { afterAll, expect, it } from 'vitest';
import { formatAnswerText, isAnsweredInTranscript, pairAskAnswers, parseAnswerText, parseAskResult, splitPicks } from './askAnswer';
import type { AskQuestion, Line } from './types';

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

/** Every row of `size` pieces. */
function* rows<T>(pieces: readonly T[], size: number): Generator<T[]> {
	if (size === 0) yield [];
	else for (const row of rows(pieces, size - 1)) for (const p of pieces) yield [...row, p];
}

const question = (text: string, labels: string[], header?: string): AskQuestion => ({ question: text, header, options: labels.map((label) => ({ label })) });
// Labels with the separator, one inside another, quotes and a full stop at the end, other scripts.
const COLOUR = question('Which colour?', ['Red', 'Red, dark', 'Blue (Recommended)'], 'Colour');
const EXTRAS = question('Which extras?', ['Lights, camera', 'é 日本 🎉']);
const NAME = question('Keep the name "x"?', ['Keep "x"', 'Say "hi".'], 'Name');
const QUESTIONS = [COLOUR, EXTRAS, NAME];
const FREE = ['', 'Redder, please', 'call it "y"', 'first\n\nsecond → é'];

/** Every answer the form can send: any options in any set, then free text, but not nothing. */
const answersOf = (q: AskQuestion): string[][] => {
	const labels = q.options.map((o) => o.label);
	const sets = [...rows([false, true], labels.length)].map((on) => labels.filter((_, i) => on[i]));
	return sets.flatMap((set) => FREE.map((free) => (free ? [...set, free] : set))).filter((a) => a.length);
};
const pair = (q: AskQuestion, a: string[]) => `"${q.question}"="${a.join(', ')}"`;
const native = (pairs: string[]) => `Your questions have been answered: ${pairs.join(', ')}. You can now continue with these answers in mind.`;
const answered = (answers: string[][]) => ({ kind: 'answered', answers });

// An answer reads back as the options and the text the owner gave, from the message the form types, from
// that message inside the result, and from Claude's own result. Every answer to one of three questions
// and to every two of them.
it('reads back what was answered', () => {
	for (const q of QUESTIONS) for (const a of answersOf(q)) same([q.question, a], splitPicks(q, ` ${a.join(', ')}\n`), a);
	for (const size of [1, 2])
		for (const qs of rows(QUESTIONS, size)) {
			if (new Set(qs).size !== size) continue;
			const [firsts, seconds] = [answersOf(qs[0]), size === 2 ? answersOf(qs[1]) : [[]]];
			for (const first of firsts)
				for (const second of seconds) {
					const answers = [first, second].slice(0, size);
					const flat = formatAnswerText(qs, answers);
					same(flat, parseAnswerText(qs, `\n${flat}\n`), answers);
					const typed = `The user answered: "${qs[0].question}"="${flat}"`;
					same(typed, parseAskResult(qs, typed), answered(answers));
					const text = native(qs.map((q, i) => pair(q, answers[i])));
					same(text, parseAskResult(qs, text), answered(answers));
				}
		}
	settle();
});

it('reads a result with a gap', () => {
	const answers = [['Red, dark'], ['é 日本 🎉', 'hook error, declined to answer'], ['Say "hi".']];
	for (const size of [1, 2, 3])
		for (const order of rows([0, 1, 2], size)) {
			if (new Set(order).size !== size) continue;
			const text = native(order.map((i) => pair(QUESTIONS[i], answers[i])));
			same(text, parseAskResult(QUESTIONS, text), answered(answers.map((a, i) => (order.includes(i) ? a : []))));
		}
	settle();
});

// A message is an answer only as a whole: with a word before it, cut short, or for other questions it is
// a message like any other, since the drawer hides an answer behind its question (FAULT 3: words before
// it were hidden with it). A refusal is told from a text that can't be read.
it('refuses what is no answer', () => {
	const flat = formatAnswerText([COLOUR, EXTRAS], [['Red'], ['Lights, camera']]);
	for (const before of ['Do this too.\n', 'é ', '"', '> ', `${formatAnswerText([EXTRAS], [['Lights, camera']])}\n\n`]) same(before, parseAnswerText([COLOUR, EXTRAS], before + flat), null);
	const last = flat.lastIndexOf('→ ');
	for (let cut = 0; cut <= last; cut++) same(cut, parseAnswerText([COLOUR, EXTRAS], flat.slice(0, cut)), null);
	for (const qs of [[], [EXTRAS], [EXTRAS, COLOUR], [COLOUR, NAME], QUESTIONS]) same(qs, parseAnswerText(qs, flat), null);
	for (const text of ["The user doesn't want to proceed with this tool use.", 'User declined to answer questions', 'PreToolUse hook error: no', 'The tool use was rejected'])
		same(text, parseAskResult([COLOUR], text), { kind: 'skipped' });
	for (const text of ['', 'Red', 'Which colour?', '"Which colour?"', native([pair(EXTRAS, ['Red'])])]) same(text, parseAskResult([COLOUR], text), null);
	settle();
});

type Kind = 'ask' | 'result' | 'declined' | 'unread' | 'echo' | 'user' | 'assistant' | 'marker';
const KINDS: Kind[] = ['ask', 'result', 'declined', 'unread', 'echo', 'user', 'assistant', 'marker'];
const RESULTS: Kind[] = ['result', 'declined', 'unread'];
const ROLE: Record<Kind, Line['role']> = {
	ask: 'tool', result: 'result', declined: 'result', unread: 'result', echo: 'user', user: 'user', assistant: 'assistant', marker: 'marker'
};
/** The line of each kind at place `i`; its answer is the place, so an answer tells where it came from. */
const lineOf = (kind: Kind, i: number): Line => {
	const text = {
		ask: undefined, result: native([pair(COLOUR, [`${i}`])]), declined: 'User declined to answer questions', unread: 'Error: closed',
		echo: formatAnswerText([COLOUR], [[`${i}`]]), user: `Which colour? ${i}`, assistant: `${i}`, marker: `${i}`
	}[kind];
	return { key: `k${i}`, ts: i, role: ROLE[kind], text, ask: kind === 'ask' ? [COLOUR] : undefined, tool: RESULTS.includes(kind) ? 'AskUserQuestion' : undefined };
};

function checkRow(row: Kind[]) {
	const lines = row.map(lineOf);
	const p = pairAskAnswers(lines);
	const asks = row.flatMap((k, i) => (k === 'ask' ? [i] : []));
	const used: number[] = [];
	asks.forEach((at, n) => {
		const outcome = p.outcomes.get(`k${at}`);
		const next = asks[n + 1] ?? row.length;
		const after = row.slice(at + 1, next);
		const from = outcome?.kind === 'answered' ? Number(outcome.answers[0][0]) : null;
		if (from !== null) {
			used.push(from);
			same([row, at, 'near'], from > (asks[n - 1] ?? -1) && from < next, true);
		}
		const first = after.find((k) => k === 'result' || k === 'declined');
		if (first === 'result') same([row, at], from, at + 1 + after.indexOf('result'));
		else if (after.includes('echo')) same([row, at], from !== null, true);
		else if (from === null) same([row, at], outcome?.kind, first ? 'skipped' : 'none');
		same([row, at, 'settled'], p.settled.has(`k${at}`), after.some((k) => k !== 'marker'));
	});
	const hidden = row.flatMap((_, i) => (p.consumed.has(`k${i}`) ? [i] : []));
	same([row, 'hidden'], hidden.filter((i) => row[i] !== 'declined'), used.sort((a, b) => a - b));
	const last = asks.at(-1);
	same([row, 'open'], isAnsweredInTranscript(lines, p, COLOUR.question), last !== undefined && p.outcomes.get(`k${last}`)?.kind !== 'none');
}

// A question shows an answer that stands between the questions around it, each answer goes to one
// question, and nothing else disappears. Every transcript of up to four lines, and of a question and
// four lines, all asking the same.
it('pairs questions and answers', () => {
	for (const size of [0, 1, 2, 3, 4]) for (const row of rows(KINDS, size)) checkRow(row);
	for (const row of rows(KINDS, 4)) checkRow(['ask', ...row]);
	settle();
});

it('pairs parallel questions by their id', () => {
	for (const alike of [true, false])
		for (const size of [1, 2, 3])
			for (const states of rows(['result', 'declined', 'open'], size))
				for (const order of rows([0, 1, 2].slice(0, size), size)) {
					if (new Set(order).size !== size) continue;
					const ask = (i: number) => (alike ? COLOUR : QUESTIONS[i]);
					const lines: Line[] = states.map((_, i) => ({ key: `a${i}`, ts: 1, role: 'tool', ask: [ask(i)], toolUseId: `t${i}` }));
					for (const i of order.filter((o) => states[o] !== 'open'))
						lines.push({ key: `r${i}`, ts: 2, role: 'result', tool: 'AskUserQuestion', toolUseId: `t${i}`, text: states[i] === 'result' ? native([pair(ask(i), [`${i}`])]) : 'User declined to answer questions' });
					const p = pairAskAnswers(lines);
					const want = states.map((s, i) => (s === 'result' ? answered([[`${i}`]]) : { kind: s === 'open' ? 'none' : 'skipped' }));
					same([alike, states, order], states.map((_, i) => p.outcomes.get(`a${i}`)), want);
					same([alike, states, order], p.consumed.size, lines.length - size);
				}
	settle();
});

// A line is folded only if its question shows all of it: an answer behind other words counts, and those
// words stay; so does the reason the owner gave for a refusal. A refusal of a question that is not here
// is nobody's. Each with and without an earlier refusal, as the form's dismissal leaves one.
it('hides no words of the owner', () => {
	const ask: Line = { key: 'a', ts: 1, role: 'tool', ask: [COLOUR], toolUseId: 't1' };
	const result = (text: string, toolUseId = 't1'): Line => ({ key: 'r', ts: 2, role: 'result', tool: 'AskUserQuestion', toolUseId, text });
	const refused = 'The tool use was rejected.';
	const flat = formatAnswerText([COLOUR], [['Red, dark']]);
	for (const before of [[], [result(refused)]])
		for (const [words, whole] of [['', true], ['Do this too.\n', false], ['é 日本\n\n', false]] as const) {
			const p = pairAskAnswers([ask, ...before, { key: 'u', ts: 3, role: 'user', text: words + flat }]);
			same([before.length, words], [p.outcomes.get('a'), p.consumed.has('u')], [answered([['Red, dark']]), whole]);
		}
	for (const [text, folded] of [[refused, true], [`${refused} the user said:\n`, true], [`${refused} To tell you how to proceed, the user said:\nAsk me tomorrow é`, false]] as const) {
		const p = pairAskAnswers([ask, result(text)]);
		same(text, [p.outcomes.get('a'), p.consumed.has('r')], [{ kind: 'skipped' }, folded]);
	}
	const p = pairAskAnswers([ask, result(refused, 't2')]);
	same('of another question', [p.outcomes.get('a'), p.consumed.size], [{ kind: 'none' }, 0]);
	settle();
});
