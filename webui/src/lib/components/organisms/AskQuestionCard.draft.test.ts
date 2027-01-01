// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import AskQuestionCard from './AskQuestionCard.svelte';
import { settle } from './conversation/answerGuard';
import { m } from '#lib/paraglide/messages.js';
import { reactiveProps } from '#lib/components/molecules/listBoundary.props.svelte.ts';

const ask = (question: string, labels: string[]) => [
	{ question, multiSelect: false, options: labels.map((label) => ({ label })) }
];
settle.ms = 0;
let comp: ReturnType<typeof mount> | null = null;
const close = async () => {
	if (comp) await unmount(comp);
	comp = null;
	document.body.replaceChildren();
};
afterEach(close);

function open(scope: string, questions: ReturnType<typeof ask>, onsubmit = vi.fn()) {
	const props = reactiveProps({ scope, questions, interactive: true, onsubmit });
	comp = mount(AskQuestionCard, { target: document.body, props });
	flushSync();
	return props;
}
const option = (label: string) =>
	[...document.querySelectorAll<HTMLInputElement>('input[type="radio"]')].find((r) =>
		r.closest('label')?.textContent?.includes(label)
	);
const picked = (label: string) => option(label)?.checked === true;
const press = (label: string) => {
	const radio = option(label);
	if (!radio) throw new Error(`no option ${label}`);
	radio.click();
	flushSync();
};
const send = () =>
	[...document.querySelectorAll<HTMLButtonElement>('button')]
		.find((b) => b.textContent?.includes(m.ask_send_answer()))
		?.click();

describe('an answer that is not sent yet', () => {
	it('is there again when the form comes back', async () => {
		open('s1', ask('Deploy now?', ['Yes', 'No']));
		press('Yes');
		expect(picked('Yes')).toBe(true);
		await close();
		open('s1', ask('Deploy now?', ['Yes', 'No']));
		expect(picked('Yes')).toBe(true);
	});

	it('is gone once it was sent, also when the form locks in the same moment', async () => {
		const onsubmit = vi.fn();
		const props = open('s2', ask('Deploy now?', ['Yes', 'No']), onsubmit);
		onsubmit.mockImplementation(() => (props.interactive = false));
		press('Yes');
		send();
		flushSync();
		expect(onsubmit).toHaveBeenCalledTimes(1);
		await close();
		open('s2', ask('Deploy now?', ['Yes', 'No']));
		expect(picked('Yes')).toBe(false);
	});

	it('never fills in a question with other options, or another session', async () => {
		open('s3', ask('Go on?', ['Keep', 'Delete all']));
		press('Keep');
		await close();
		open('s3', ask('Go on?', ['Delete all', 'Keep']));
		expect(picked('Delete all') || picked('Keep')).toBe(false);
		await close();
		open('s4', ask('Go on?', ['Keep', 'Delete all']));
		expect(picked('Keep')).toBe(false);
	});
});
