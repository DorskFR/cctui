import { describe, expect, it } from 'vitest';
import { asksYesNo } from './yesNoQuestion';

describe('asksYesNo', () => {
	it.each([
		'Should I post it?',
		'The draft is ready.\n\nShould I post it?',
		'The draft is ready. Shall I post it?',
		'Do you want me to open the PR?',
		'Do you want to proceed?',
		'Want me to fix it?',
		'Would you like me to run the tests?',
		'Would you like a summary?',
		'Would you like me to fix the typo, too?',
		'OK to merge?',
		'Is it okay if I delete the branch?',
		'Can I restart the server?',
		'Ready to ship?',
		'So, should I merge?',
		'Before I continue, should I commit this?',
		'One question: should I squash the commits?',
		'All green — want me to merge?',
		'**Should I post it?**',
		'_Should I post it?_',
		'***Should I post it?***  \n',
		'## Next\nShould I post it?',
		'Changes:\n- one\n- two\n\nShould I commit them?',
		'```sh\nrm -rf build\n```\n\nShould I run it?',
		'Should I run `make a || b?` now?',
		'Should I post it\nto the channel?',
		'Should I publish https://example.com/a?b=1 now?',
		'Should I open [the link](https://example.com/a?b=1)?',
		'Should I merge it or not?',
		'Do you want me to explain how it works?',
		'Dois-je publier le message ?',
		'C’est prêt. Veux-tu que je le publie\u00a0?',
		'Voulez-vous que je continue ?'
	])('accepts %j', (text) => {
		expect(asksYesNo(text)).toBe(true);
	});

	it.each([
		['no question', 'I posted it.'],
		['empty', ''],
		['open: what', 'What should I do next?'],
		['open: which', 'Which one should I use?'],
		['open: how', 'How should I name it?'],
		['open: why', 'Why should I keep it?'],
		['open: where', 'Where should I put it?'],
		['open: when', 'When should I deploy?'],
		['open: who', 'Who should I ask?'],
		['open after a lead-in', 'So, what should I do?'],
		['open behind a yes/no form', 'Would you like to tell me which account to use?'],
		['a second open question', 'Should I deploy it, and when?'],
		['alternative', 'Should I merge it or wait?'],
		['alternative with a comma', 'Should I use Postgres, or should I use SQLite?'],
		['alternative in French', 'Dois-je fusionner ou attendre ?'],
		['alternative with a slash', 'Should I use tabs / spaces?'],
		['a bare list', 'Would you like tea, coffee?'],
		['not at the end', 'Should I post it? I will wait for your answer.'],
		['followed by a paragraph', 'Should I post it?\n\nHere is the draft.'],
		['followed by code', 'Should I run this?\n\n```sh\nmake\n```'],
		['inside a fence', 'The prompt is:\n\n```\nShould I post it?\n```'],
		['inside an unclosed fence', '```\nShould I post it?'],
		['inside inline code', 'The script prints `Should I post it?`'],
		['inside a quote block', 'They wrote:\n\n> Should I post it?'],
		['lazy quote continuation', '> They wrote:\nShould I post it?'],
		['inside quotation marks', 'They wrote "Should I post it?"'],
		['a list item', 'Open points:\n- Should I post it?'],
		['an earlier listed question', '1. Is the name right?\n2. Ship it\n\nShould I continue?'],
		['two questions', 'Should I post it? Should I tag it?'],
		['an open question just before', 'What do you think? Should I post it?'],
		['a general offer', 'Can I help with anything else?'],
		['a request for a value', 'Can I have the token?'],
		['ambiguous yes', 'Do you mind if I delete it?'],
		['not a confirmation', 'Does the build pass?'],
		['reported', 'You asked me whether I should post it?'],
		['French open question', 'Que dois-je faire ?'],
		['French open question with où', 'Où dois-je le mettre ?']
	])('rejects %s', (_why, text) => {
		expect(asksYesNo(text)).toBe(false);
	});
});
