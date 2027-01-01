// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import PlanCard from './PlanCard.svelte';
import { settle } from './conversation/answerGuard';
import { m } from '#lib/paraglide/messages.js';

settle.ms = 0;
let comp: ReturnType<typeof mount> | null = null;
const close = async () => {
	if (comp) await unmount(comp);
	comp = null;
	document.body.replaceChildren();
};
afterEach(close);

function open(scope: string, plan: string, onsubmit = vi.fn()) {
	comp = mount(PlanCard, { target: document.body, props: { scope, plan, interactive: true, onsubmit } });
	flushSync();
	return onsubmit;
}
const button = (label: string) =>
	[...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes(label));
const box = () => document.querySelector('textarea');
function type(text: string) {
	button(m.plan_refine_prompt())?.click();
	flushSync();
	const field = box() as HTMLTextAreaElement;
	field.value = text;
	field.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
}

describe('what is typed about a plan', () => {
	it('is there again when the card comes back, for that plan of that session only', async () => {
		open('s1', '# Plan A');
		type('smaller steps');
		await close();
		open('s1', '# Plan A');
		expect(box()?.value).toBe('smaller steps');
		await close();
		open('s1', '# Plan B');
		expect(box()).toBeNull();
		await close();
		open('s2', '# Plan A');
		expect(box()).toBeNull();
	});

	it('is gone once it was sent', async () => {
		const onsubmit = open('s3', '# Plan A');
		type('smaller steps');
		button(m.plan_send())?.click();
		flushSync();
		expect(onsubmit).toHaveBeenCalledWith('smaller steps', null);
		await close();
		open('s3', '# Plan A');
		expect(box()).toBeNull();
	});
});
