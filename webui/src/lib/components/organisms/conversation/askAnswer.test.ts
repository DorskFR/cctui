import { describe, expect, it } from 'vitest';
import {
	formatAnswerText,
	isAnsweredInTranscript,
	pairAskAnswers,
	parseAnswerText,
	parseAskResult,
	splitPicks
} from './askAnswer';
import type { AskQuestion, Line } from './types';

const colour: AskQuestion = {
	header: 'Colour',
	question: 'Which colour should the banner use?',
	options: [{ label: 'Red' }, { label: 'Blue (Recommended)' }]
};
const extras: AskQuestion = {
	question: 'Which extras?',
	multiSelect: true,
	options: [{ label: 'Sound' }, { label: 'Lights, camera' }, { label: 'Smoke' }]
};

const native = (pairs: [string, string][]) =>
	`Your questions have been answered: ${pairs.map(([q, a]) => `"${q}"="${a}"`).join(', ')}. You can now continue with these answers in mind.`;

describe('parseAskResult', () => {
	it('reads one native pick', () => {
		expect(parseAskResult([colour], native([[colour.question, 'Blue (Recommended)']]))).toEqual({
			kind: 'answered',
			answers: [['Blue (Recommended)']]
		});
	});

	it('reads several questions and a multi-select whose label contains a comma', () => {
		const text = native([
			[colour.question, 'Red'],
			[extras.question, 'Sound, Lights, camera']
		]);
		expect(parseAskResult([colour, extras], text)).toEqual({
			kind: 'answered',
			answers: [['Red'], ['Sound', 'Lights, camera']]
		});
	});

	it('keeps a free-text answer as typed', () => {
		const text = `The user answered: "${colour.question}"="something green, please"`;
		expect(parseAskResult([colour], text)).toEqual({ kind: 'answered', answers: [['something green, please']] });
	});

	it('unfolds the flattened text the free-text path puts under the first question', () => {
		const flat = formatAnswerText([colour, extras], [['Red'], ['Smoke', 'a quiet one']]);
		const text = `The user answered: "${colour.question}"="${flat}"`;
		expect(parseAskResult([colour, extras], text)).toEqual({
			kind: 'answered',
			answers: [['Red'], ['Smoke', 'a quiet one']]
		});
	});

	it('reports a rejected or blocked question as skipped', () => {
		expect(
			parseAskResult(
				[colour],
				"The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file)."
			)
		).toEqual({ kind: 'skipped' });
		expect(parseAskResult([colour], 'User declined to answer questions')).toEqual({ kind: 'skipped' });
		expect(parseAskResult([colour], 'PreToolUse:AskUserQuestion hook error: disabled')).toEqual({ kind: 'skipped' });
	});

	it('returns null for text it cannot read', () => {
		expect(parseAskResult([colour], 'unrelated output')).toBeNull();
	});
});

describe('answer text', () => {
	it('round-trips the flattened answer the form sends', () => {
		const answers = [['Blue (Recommended)'], ['Sound', 'Lights, camera', 'and a fog machine']];
		const text = formatAnswerText([colour, extras], answers);
		expect(text).toBe(
			'**Colour** — Which colour should the banner use?\n→ Blue (Recommended)\n\nWhich extras?\n→ Sound, Lights, camera, and a fog machine'
		);
		expect(parseAnswerText([colour, extras], text)).toEqual(answers);
	});

	it('does not read an unrelated user message as an answer', () => {
		expect(parseAnswerText([colour], 'Blue please')).toBeNull();
	});

	it('splits picks only on whole labels', () => {
		expect(splitPicks(extras, 'Lights, camera')).toEqual(['Lights, camera']);
		expect(splitPicks(extras, 'Smoke, free, text')).toEqual(['Smoke', 'free, text']);
	});
});

const ln = (key: string, extra: Partial<Line>): Line => ({ key, ts: 1, role: 'tool', ...extra }) as Line;

describe('pairAskAnswers', () => {
	it('pairs an ask with its result and folds the result line away', () => {
		const lines = [
			ln('a', { ask: [colour], tool: 'AskUserQuestion' }),
			ln('r', { role: 'result', tool: 'AskUserQuestion', text: native([[colour.question, 'Red']]) })
		];
		const p = pairAskAnswers(lines);
		expect(p.outcomes.get('a')).toEqual({ kind: 'answered', answers: [['Red']] });
		expect(p.consumed.has('r')).toBe(true);
		expect(p.settled.has('a')).toBe(true);
	});

	it('takes the answer echo when no result is there yet, even if the echo landed first', () => {
		const echo = formatAnswerText([colour], [['Red']]);
		const lines = [ln('u', { role: 'user', text: echo }), ln('a', { ask: [colour], tool: 'AskUserQuestion' })];
		const p = pairAskAnswers(lines);
		expect(p.outcomes.get('a')).toEqual({ kind: 'answered', answers: [['Red']] });
		expect(p.consumed.has('u')).toBe(true);
	});

	it('prefers a typed answer over the dismissal the free-text path records', () => {
		const lines = [
			ln('a', { ask: [colour], tool: 'AskUserQuestion' }),
			ln('r', { role: 'result', tool: 'AskUserQuestion', text: 'User declined to answer questions' }),
			ln('u', { role: 'user', text: formatAnswerText([colour], [['a softer green']]) })
		];
		expect(pairAskAnswers(lines).outcomes.get('a')).toEqual({ kind: 'answered', answers: [['a softer green']] });
	});

	it('keeps a pending ask unsettled and a passed-over one settled with no outcome', () => {
		const pending = pairAskAnswers([ln('a', { ask: [colour] }), ln('m', { role: 'marker', text: 'tick' })]);
		expect(pending.outcomes.get('a')).toEqual({ kind: 'none' });
		expect(pending.settled.has('a')).toBe(false);
		const passed = pairAskAnswers([ln('a', { ask: [colour] }), ln('x', { role: 'assistant', text: 'moving on' })]);
		expect(passed.settled.has('a')).toBe(true);
	});

	it('does not take the answer to the first of two equal asks for the second', () => {
		const echo = formatAnswerText([colour], [['Red']]);
		for (const result of [[], [ln('r1', { role: 'result', tool: 'AskUserQuestion', text: native([[colour.question, 'Red']]) })]]) {
			const lines = [
				ln('a1', { ask: [colour], tool: 'AskUserQuestion' }),
				...result,
				ln('u1', { role: 'user', text: echo }),
				ln('a2', { ask: [colour], tool: 'AskUserQuestion' })
			];
			const p = pairAskAnswers(lines);
			expect(p.outcomes.get('a1')?.kind).toBe('answered');
			expect(p.outcomes.get('a2')).toEqual({ kind: 'none' });
			expect(isAnsweredInTranscript(lines, p, colour.question)).toBe(false);
		}
	});

	it('pairs two successive asks with their own results', () => {
		const lines = [
			ln('a1', { ask: [colour] }),
			ln('r1', { role: 'result', tool: 'AskUserQuestion', text: native([[colour.question, 'Red']]) }),
			ln('a2', { ask: [colour] })
		];
		const p = pairAskAnswers(lines);
		expect(p.outcomes.get('a1')?.kind).toBe('answered');
		expect(p.outcomes.get('a2')).toEqual({ kind: 'none' });
		expect(isAnsweredInTranscript(lines, p, colour.question)).toBe(false);
		expect(isAnsweredInTranscript(lines.slice(0, 2), pairAskAnswers(lines.slice(0, 2)), colour.question)).toBe(true);
	});
});
