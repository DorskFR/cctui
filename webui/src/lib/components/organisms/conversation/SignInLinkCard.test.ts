// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';

const { copyText } = vi.hoisted(() => ({ copyText: vi.fn(async () => undefined) }));
vi.mock('#lib/clipboard.ts', () => ({ copyText }));

import SignInLinkCard from './SignInLinkCard.svelte';

const URL_ = 'https://claude.com/cai/oauth/authorize?code=true&code_challenge=Xk3vQ9pLm2RtYw8ZbNc4HdFg7JsKe1UaVo6IqTxyPz0&state=abc';

let comp: ReturnType<typeof mount> | null = null;

afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	copyText.mockClear();
});

function render(url: string, ondismiss = () => {}): HTMLElement {
	comp = mount(SignInLinkCard, { target: document.body, props: { url, ondismiss } });
	flushSync();
	return document.body;
}

describe('SignInLinkCard', () => {
	it('opens the unredacted link in a new tab without an opener', () => {
		const body = render(URL_);
		const open = body.querySelector<HTMLAnchorElement>('[data-testid="signin-link-card"] a');
		expect(open?.getAttribute('href')).toBe(URL_);
		expect(open?.getAttribute('target')).toBe('_blank');
		expect(open?.getAttribute('rel')).toBe('noopener noreferrer');
		expect(body.textContent).toContain('claude.com');
		expect(body.textContent).toContain('Paste the code you get here');
	});

	it('copies the whole link', () => {
		const body = render(URL_);
		const copy = [...body.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Copy');
		copy?.click();
		expect(copyText).toHaveBeenCalledWith(URL_, 'Sign-in link copied');
	});

	it('dismisses', () => {
		const ondismiss = vi.fn();
		const body = render(URL_, ondismiss);
		body.querySelector<HTMLButtonElement>('button[aria-label="Dismiss the sign-in link"]')?.click();
		expect(ondismiss).toHaveBeenCalledOnce();
	});

	it('renders nothing for a non-http link', () => {
		const body = render('javascript:alert(1)');
		expect(body.querySelector('[data-testid="signin-link-card"]')).toBeNull();
	});
});
