// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import ModeNotice from './ModeNotice.svelte';

let comp: ReturnType<typeof mount> | null = null;

afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function said(given?: string | null): string | undefined {
	comp = mount(ModeNotice, { target: document.body, props: { given } });
	flushSync();
	return document.querySelector('[data-testid="mode-notice"]')?.textContent?.trim();
}

describe('ModeNotice', () => {
	it.each([
		['ask', 'follow-ups ask too'],
		['auto', 'follow-ups run in auto too']
	])('says what a session started in %s gives on', (given, words) => {
		expect(said(given)).toContain(words);
	});

	it.each([null, undefined, 'yolo'])('says nothing for %s', (given) => {
		expect(said(given)).toBeUndefined();
	});
});
