import { afterAll, expect, it } from 'vitest';
import { asksYesNo } from './yesNoQuestion';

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

/** Pieces of a message; `true` means that a bare "Yes" still answers it. */
type Piece = [text: string, yes: boolean];

const LEADS = ['', 'So, ', 'All green — ', 'It is ready. ', 'One thing: '];
const QUESTIONS = [
	'should I post it', 'Do you want me to open the PR', 'would you like me to run `make a || b?`', 'Is it okay if I delete the branch',
	'can I restart 日本', 'Ready to ship', 'dois-je publier le résumé', 'Veux-tu que je continue'
];
const TAILS: Piece[] = [
	['?', true], [' ?', true], [' now?', true], [' or not?', true],
	[' or wait?', false], [', or wait?', false], [' (or wait)?', false], [' / wait?', false], [', and when?', false], [' and why?', false],
	['—or wait?', false], ['—and when?', false], [' (and why)?', false], [', and for how long?', false], [' and to whom?', false], [', et à quelle heure ?', false],
	['.', false], ['? Thanks.', false], ['? Tag it?', false], ['"?', false], ['?"', false]
];
const WRAPS: [open: string, close: string, yes: boolean][] = [
	['', '', true], ['**', '**', true], ['_', '_', true], ['> ', '', false], ['- ', '', false], ['`', '`', false]
];
const BEFORE: Piece[] = [
	['', true], ['Done: é 🎉.\n\n', true], ['## Next\n', true], ['```sh\nrm a?\n```\n\n', true], ['> Is it?\n\n', true], ['Changes:\n- one\n- two\n\n', true],
	['See `a?` and https://e.com/?q=1 now.\n\n', true],
	['What changed?\n\n', false], ['1. Is the name right?\n2. Ship it\n\n', false], ['> They wrote:\n', false], ['```\n', false],
	['Which name do you like? I took one.\n\n', false], ['(Is the name right?)\n\n', false]
];
const AFTER: Piece[] = [['', true], [' \n\n', true], ['\n\nHere is the draft.', false], ['\n\n```sh\nmake\n```', false], ['\n> a quote', false]];

// The shortcut is offered when the message closes on one yes/no question: every lead-in, question, ending
// and emphasis, on its own line.
it('knows a yes/no question', () => {
	for (const lead of LEADS)
		for (const q of QUESTIONS)
			for (const [tail, yes] of TAILS)
				for (const [open, close, plain] of WRAPS) {
					const text = open + lead + q + tail + close;
					same(text, asksYesNo(text), yes && plain);
				}
	settle();
});

// It is offered only if nothing else is asked and nothing follows; a quote, a list or code does not ask.
// Every question with two good and two bad endings, every frame, everything before and after it, with
// both kinds of line end.
it('looks at the whole message', () => {
	for (const [before, alone] of BEFORE)
		for (const [after, closing] of AFTER)
			for (const [open, close, plain] of WRAPS)
				for (const q of QUESTIONS)
					for (const [tail, yes] of TAILS.slice(2, 6)) {
						const text = before + open + q + tail + close + after;
						const want = alone && closing && plain && yes;
						same(text, asksYesNo(text), want);
						same([text, 'crlf'], asksYesNo(text.replaceAll('\n', '\r\n')), want);
					}
	settle();
});

// The rest: open questions, offers and requests for a thing get no shortcut (FAULT 3: also when they are
// polite), a question over two lines does, and so does one of 300 letters but not of 301.
it('knows the rest', () => {
	const none = ['', '?', '??', 'Which one should I use?', 'What next, should I post it?', 'Can I help with anything else?', 'Can I have the token?', 'Can I have, for now, the token?',
		'Can I please have the token?', 'Could I just get a key?', 'Do you mind if I go?', 'Should I?!', 'Would you like tea, coffee?', 'He asked "should I go?"'];
	for (const text of none) same(text, asksYesNo(text), false);
	for (const text of ['Should I post it\nto the channel?', 'Can I helpfully add a test?', 'Would you like a summary?', 'Should I stop it, so the show can go on?', 'Can I please restart it?'])
		same(text, asksYesNo(text), true);
	for (const size of [299, 300, 301]) same(size, asksYesNo(`Should I ${'é'.repeat(size - 10)}?`), size <= 300);
	settle();
});

// Forty ways a coding agent ends a message. The first list is what an owner answers with one word; in
// the second a bare yes picks something he was not asked, or hands over nothing. Japanese gets no
// shortcut, but its question mark counts.
it('knows how agents close', () => {
	const yes = [
		'The fix is in and the tests pass. Should I open a PR?', 'Want me to go ahead and fix the other two as well?', 'Do you want me to commit this and push?',
		'Would you like me to walk you through how it works?', 'Should I also update the docs while I am at it?', 'Shall I clean up the old branch—and tag the release?',
		'Should I remove the fallback (and its tests)?', 'Do you want me to re-run the flaky test before merging?', 'OK to force-push the rebased branch?',
		'Is it okay if I drop the column?', 'Can I delete the `tmp/` folder?', 'Ready for me to deploy?', 'Should I wait until CI is green, then merge?',
		'Should I look at what else uses it?', 'The build is green.\n\n- lint: ok\n- tests: ok\n\nShould I merge?', 'Do you want me to look into why the cache misses?',
		'Dois-je ouvrir la PR maintenant ?', 'Veux-tu que je corrige aussi la doc ?', 'Est-ce que je peux supprimer la branche ?', 'Souhaitez-vous que je relance les tests ?',
		'Tout est vert. Puis-je fusionner ?'
	];
	const no = [
		"Should I create the project, and what's the name?", 'Should I merge and/or deploy?', 'Should I deploy now, or after the freeze?', 'Do you want me to keep the old API or drop it?',
		'Should I roll back—or wait for the next build?', 'Would you like me to change anything?', 'Want me to make any changes?', 'Can I help?',
		'Which name do you prefer? I went with the first one.\n\nShould I push?', 'What is the port?—I assumed 80.\n\nShould I go on?',
		'Puis-je avoir le jeton ?', 'Est-ce que je peux te demander un accès ?', 'Dois-je en supprimer une, et laquelle ?', 'Dois-je fusionner et/ou déployer ?', 'Veux-tu que je change quelque chose ?',
		'マージしてもいいですか？', 'PRを作成しますか?', '名前はこれでいいですか？次に進みます。\n\nShould I push?', 'mainにマージしますか、それとも待ちますか？'
	];
	for (const text of yes) same(text, asksYesNo(text), true);
	for (const text of no) same(text, asksYesNo(text), false);
	const table = '| check | state |\n|---|---|\n| lint | ? |\n\nShould I run it again?';
	same(table, asksYesNo(table), true);
	settle();
});
