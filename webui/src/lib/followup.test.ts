import { describe, expect, it, } from 'vitest';
import type { BriefSession } from '@bindings/BriefSession';
import {
	followupPrompt,
} from './followup';
import { splitInjected } from '#lib/components/organisms/conversation/format.ts';

const src = { id: 's1', name: 'my "run"', working_dir: '/w' };

describe('followupPrompt', () => {
	it('splits back into one previous-conversation block and the ask', () => {
		const { prompt } = followupPrompt(src, '**User:**\n\nq', 'Now add tests.');
		const { blocks, prose } = splitInjected(prompt);
		expect(blocks).toHaveLength(1);
		expect(blocks[0]).toMatchObject({
			kind: 'previous-conversation',
			attrs: { session: 'my "run"', id: 's1' },
			body: '**User:**\n\nq'
		});
		expect(prose).toBe('Now add tests.');
	});

});

describe('followupPrompt for a follow-up chain', () => {
	const part = (id: string, name: string | null, markdown: string): BriefSession => ({
		id,
		name,
		markdown,
		turns: 2,
		omitted: 0,
		truncated: false
	});
	const chain = [
		part('s-a', 'first "run"', '**User:**\n\nask A'),
		part('s-x', null, '(session s-x could not be included)'),
		part('s-c', 'c', '**User:**\n\nask C')
	];

	const READ =
		'The whole conversation is in the attached file previous-conversation.md. Read all of it before you continue: ' +
		'it can be longer than one Read call returns, so keep reading until the end of the file.';

	it('builds the same envelope as the server for the shared fixture', () => {
		const sessions: BriefSession[] = [
			{
				...part('s-a', 'n-s-a', '**User:**\n\nask A\n\n**Assistant:**\n\nanswer A'),
				tail: '**User:**\n\nask A\n\n**Assistant:**\n\nanswer A'
			},
			part('s-x', null, '(session s-x could not be included)'),
			{ ...part('s-c', 'c "x"', '**User:**\n\nask C'), tail: '**User:**\n\nask C' }
		];
		const { prompt, file } = followupPrompt(src, { markdown: '', sessions }, 'go');
		expect(prompt).toBe(
			'<cctui-previous-sessions>\n' +
				'<cctui-previous-conversation n="1" session="n-s-a" id="s-a">\n' +
				'In the attached file previous-conversation.md.\n\n' +
				'**User:**\n\nask A\n\n**Assistant:**\n\nanswer A\n' +
				'</cctui-previous-conversation>\n' +
				'<cctui-previous-conversation n="2" id="s-x">\n' +
				'In the attached file previous-conversation.md.\n' +
				'</cctui-previous-conversation>\n' +
				'<cctui-previous-conversation n="3" session="c &quot;x&quot;" id="s-c">\n' +
				`${READ}\n\n` +
				'**User:**\n\nask C\n' +
				'</cctui-previous-conversation>\n' +
				'</cctui-previous-sessions>\n\ngo'
		);
		expect(file).toBe(
			'<cctui-previous-sessions>\n' +
				'<cctui-previous-conversation n="1" session="n-s-a" id="s-a">\n' +
				'**User:**\n\nask A\n\n**Assistant:**\n\nanswer A\n' +
				'</cctui-previous-conversation>\n' +
				'<cctui-previous-conversation n="2" id="s-x">\n' +
				'(session s-x could not be included)\n' +
				'</cctui-previous-conversation>\n' +
				'<cctui-previous-conversation n="3" session="c &quot;x&quot;" id="s-c">\n' +
				'**User:**\n\nask C\n' +
				'</cctui-previous-conversation>\n' +
				'</cctui-previous-sessions>\n'
		);
	});

});
