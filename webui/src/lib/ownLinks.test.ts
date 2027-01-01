// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { installOwnLinks } from './ownLinks';
import { renderMarkdown } from './markdown';

const PHONE = 'Mozilla/5.0 (Linux; Android 16; SM-F936B; wv) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36 cctui-android';
const BROWSER = 'Mozilla/5.0 (Linux; Android 16) AppleWebKit/537.36 Chrome/159.0.0.0 Mobile Safari/537.36';

let off = () => {};
function page(userAgent: string, markdown: string) {
	vi.stubGlobal('navigator', { ...navigator, userAgent });
	const open = vi.fn();
	off = installOwnLinks(open);
	document.body.innerHTML = renderMarkdown(markdown);
	const link = document.querySelector('a') as HTMLAnchorElement;
	const click = (init: MouseEventInit = {}) => {
		const e = new MouseEvent('click', { bubbles: true, cancelable: true, ...init });
		(link.firstElementChild ?? link).dispatchEvent(e);
		return e.defaultPrevented;
	};
	return { open, click };
}
afterEach(() => {
	off();
	vi.unstubAllGlobals();
	document.body.innerHTML = '';
});

describe('a link to cctui itself in a message', () => {
	const own = `${location.origin}/sessions/abc?tab=files#end`;

	it('opens inside the running page of the phone app, bare, with a text and in bold', () => {
		for (const text of [own, `[the session](${own})`, `[**the session**](${own})`]) {
			const { open, click } = page(PHONE, text);
			expect(click(), text).toBe(true);
			expect(open, text).toHaveBeenCalledExactlyOnceWith('/sessions/abc?tab=files#end');
			off();
		}
	});

	it('is left to a browser with tabs, and so is any other link in the app', () => {
		for (const [agent, text] of [
			[BROWSER, own],
			[PHONE, 'https://example.com/sessions/abc'],
			[PHONE, `[a file](${location.origin}/api/v1/files/1)`]
		]) {
			const { open, click } = page(agent, text);
			expect(click(), text).toBe(false);
			expect(open, text).not.toHaveBeenCalled();
			off();
		}
	});

	it('is left alone when a key asks for something else', () => {
		const { open, click } = page(PHONE, own);
		expect(click({ ctrlKey: true })).toBe(false);
		expect(open).not.toHaveBeenCalled();
	});
});
