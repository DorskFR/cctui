import { describe, expect, it } from 'vitest';
import { formatAnswerText } from './askAnswer';
import { askIsOpen } from './openPrompts';
import type { ConversationStream } from './stream.svelte';
import type { AskQuestion, Line } from './types';

const merge = { question: 'Merge it?', header: 'PR', options: [{ label: 'Yes' }, { label: 'No' }] } as AskQuestion;
const stream = (replayed?: true) =>
	({ ask: { question: merge.question, questions: null, preamble: null, replayed }, liveAskQuestions: [merge] }) as unknown as ConversationStream;
const answeredBefore = [
	{ key: 'a1', ts: 1, role: 'tool', tool: 'AskUserQuestion', ask: [merge] },
	{ key: 'u1', ts: 2, role: 'user', text: formatAnswerText([merge], [['Yes']]) }
] as Line[];

describe('askIsOpen', () => {
	it('a question that just came is open, though the same words were answered before', () => {
		expect(askIsOpen(stream(), answeredBefore)).toBe(true);
	});

	it('a replayed question is open only while the transcript has no answer to it', () => {
		expect(askIsOpen(stream(true), answeredBefore)).toBe(false);
		const again = [...answeredBefore, { ...answeredBefore[0], key: 'a2', ts: 3 }];
		expect(askIsOpen(stream(true), again)).toBe(true);
	});
});
