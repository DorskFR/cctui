// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it } from 'vitest';
import AutoLimitResetEditor from './AutoLimitResetEditor.svelte';

let app: Record<string, unknown> | null = null;
afterEach(() => {
	if (app) unmount(app);
	app = null;
	document.body.replaceChildren();
});

const sentence = () =>
	[...document.querySelectorAll('.knobs label')].map((label) =>
		[...label.querySelectorAll('span, input')]
			.filter((el) => el.tagName === 'INPUT' || !el.querySelector('input'))
			.map((el) => (el instanceof HTMLInputElement ? el.value : el.textContent?.trim()))
			.filter(Boolean)
			.join(' ')
	);

it('reads as a sentence with both numbers in it', () => {
	const value = $state({ enabled: true, week_used_pct: 95, week_days_left: 1 });
	app = mount(AutoLimitResetEditor, { target: document.body, props: { value, family: 'anthropic' } });
	expect(sentence()).toEqual(['When 95 % of the week is used', 'and at least 1 day of it is left']);

	const days = document.querySelector<HTMLInputElement>('#auto-limit-reset-anthropic-left');
	if (!days) throw new Error('no field for the days');
	days.value = '3';
	days.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
	expect(sentence()[1]).toBe('and at least 3 days of it are left');
});
