// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import Host from './Conversation.host.test.svelte';
import { formatAnswerText } from './askAnswer';
import type { AskQuestion, Line } from './types';

const flush = () => new Promise((r) => setTimeout(r, 0));

const colour: AskQuestion = {
	header: 'Colour',
	question: 'Which colour should the banner use?',
	options: [{ label: 'Red' }, { label: 'Blue (Recommended)' }]
};
const note: AskQuestion = {
	question: 'Anything else for the banner?',
	options: [{ label: 'No' }, { label: 'Yes' }]
};

const scroll = {
	scroller: null,
	stuck: true,
	gestures: 0,
	onScroll: () => {},
	markScrollGesture: () => {},
	markUserScroll: () => {},
	holdForPrepend: () => {},
	jumpToBottom: () => {},
	followIfStuck: () => {}
};

const askLine = (key: string, qs: AskQuestion[]): Line =>
	({ key, ts: 1, role: 'tool', tool: 'AskUserQuestion', ask: qs }) as Line;
const resultLine = (key: string, text: string): Line =>
	({ key, ts: 2, role: 'result', tool: 'AskUserQuestion', text, htmlCode: `<pre>${text}</pre>` }) as Line;
const userLine = (key: string, text: string): Line =>
	({ key, ts: 3, role: 'user', text, html: `<p>${text}</p>` }) as Line;
const assistantLine = (key: string, text: string): Line =>
	({ key, ts: 4, role: 'assistant', text, html: `<p>${text}</p>` }) as Line;

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function makeStream() {
	const s = $state({
		answering: false,
		ask: null as { question: string; questions: AskQuestion[]; replayed?: true } | null,
		plan: null,
		todos: null,
		userActions: [],
		perms: [],
		resolved: new Set<string>(),
		get liveAskQuestions() {
			return this.ask?.questions ?? null;
		},
		isDupeOfLiveAsk(a: AskQuestion[]) {
			const q = a[0]?.question ?? '';
			return this.resolved.has(q) || this.ask?.questions[0]?.question === q;
		},
		retryFailed: () => {},
		answerPlan: () => {},
		tickUserAction: () => {},
		answerQuestion: () => {}
	});
	return s;
}

async function render(stream: ReturnType<typeof makeStream>, state: { lines: Line[] }) {
	comp = mount(Host, {
		target: document.body,
		props: {
			get props() {
				return {
					stream,
					scroll,
					sessionId: 's1',
					lines: state.lines,
					isLoading: false,
					archived: false,
					askPreambleHtml: null,
					planPreambleHtml: null,
					onedit: () => {},
					onrespondperm: () => {}
				};
			}
		} as never
	});
	await flush();
}

const forms = () => document.querySelectorAll('.ask:not(.record)');
const records = () => document.querySelectorAll('[data-testid="ask-record"]');
const answers = () => [...document.querySelectorAll('[data-testid="ask-answer"]')].map((e) => e.textContent?.trim());

describe('an answered question becomes one record', () => {
	it('live form, answer, then a single record with the picks and the free text, never a greyed form', async () => {
		const stream = makeStream();
		const state = $state({ lines: [assistantLine('p', 'Before I go on:')] as Line[] });
		stream.ask = { question: colour.question, questions: [colour, note] };
		await render(stream, state);
		expect(forms().length).toBe(1);
		expect(records().length).toBe(0);

		const seen: string[] = [];
		const watch = () =>
			seen.push(`${forms().length}f${records().length}r${document.querySelectorAll('.ask.done').length}d`);

		state.lines = [...state.lines, askLine('a', [colour, note])];
		flushSync();
		watch();

		const echo = formatAnswerText([colour, note], [['Blue (Recommended)'], ['Yes', 'make it wider']]);
		stream.ask = null;
		stream.resolved.add(colour.question);
		stream.answering = true;
		state.lines = [...state.lines, userLine('u', echo)];
		flushSync();
		watch();

		state.lines = [
			...state.lines.slice(0, 2),
			resultLine(
				'r',
				`Your questions have been answered: "${colour.question}"="Blue (Recommended)", "${note.question}"="Yes, make it wider". You can now continue with these answers in mind.`
			),
			state.lines[2]
		];
		stream.answering = false;
		flushSync();
		watch();
		await flush();

		expect(seen).toEqual(['1f0r0d', '0f1r0d', '0f1r0d']);
		expect(answers()).toEqual(['✓Blue (Recommended)', '✓Yes', '“make it wider”']);
		expect(document.body.textContent).not.toContain('→');
	});

	it('renders the same record after a reload, from the stored result alone', async () => {
		const stream = makeStream();
		await render(stream, {
			lines: [
				askLine('a', [colour]),
				resultLine('r', `Your questions have been answered: "${colour.question}"="Red". You can now continue with these answers in mind.`),
				assistantLine('x', 'Red it is.')
			]
		});
		expect(forms().length).toBe(0);
		expect(records().length).toBe(1);
		expect(records()[0].getAttribute('data-outcome')).toBe('answered');
		expect(answers()).toEqual(['✓Red']);
		expect(document.querySelector('pre')).toBeNull();
	});

	it('says a rejected question was skipped instead of greying the form', async () => {
		const stream = makeStream();
		await render(stream, {
			lines: [
				askLine('a', [colour]),
				resultLine('r', "The user doesn't want to proceed with this tool use. The tool use was rejected."),
				assistantLine('x', 'Stopping here.')
			]
		});
		expect(forms().length).toBe(0);
		expect(records()[0].getAttribute('data-outcome')).toBe('skipped');
		expect(records()[0].textContent).toContain('skipped');
	});

	it('keeps an unanswered question interactive while only markers follow it', async () => {
		const stream = makeStream();
		await render(stream, {
			lines: [askLine('a', [colour]), { key: 'm', ts: 5, role: 'marker', text: 'keepalive' } as Line]
		});
		expect(forms().length).toBe(1);
		expect(document.querySelector('.ask.done')).toBeNull();
	});

	it('does not bring a replayed live prompt back under its answered record', async () => {
		const stream = makeStream();
		stream.ask = { question: colour.question, questions: [colour], replayed: true };
		await render(stream, {
			lines: [
				askLine('a', [colour]),
				resultLine('r', `Your questions have been answered: "${colour.question}"="Red". You can now continue with these answers in mind.`)
			]
		});
		expect(forms().length).toBe(0);
		expect(records().length).toBe(1);
	});
});
