// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import LineActions from './LineActions.svelte';
import actionsSource from './LineActions.svelte?raw';
import lineSource from './ConversationLine.svelte?raw';
import type { Line } from './types';
import { READ_HOLD_MS, read, readAloud, type ReadGesture } from '#lib/voice/readAloud.svelte.ts';

const flush = () => new Promise((r) => setTimeout(r, 0));

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	vi.useRealTimers();
	readAloud.key = null;
	readAloud.mode = null;
	readAloud.pending = false;
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const ln: Line = { role: 'assistant', ts: 1_700_000_000_000, html: '<p>hi</p>', seq: 3 };

async function render(props: Record<string, unknown> = {}) {
	comp = mount(LineActions, {
		target: document.body,
		props: {
			ln,
			pinnable: true,
			onpin: vi.fn(),
			onsaveimage: vi.fn(),
			oncopymarkdown: vi.fn(),
			onbookmark: vi.fn(),
			...props
		}
	});
	await flush();
	return document.querySelector('.line-actions') as HTMLElement;
}

const byLabel = (root: HTMLElement, label: string) =>
	[...root.querySelectorAll('button')].find((b) => b.getAttribute('aria-label') === label) ?? null;

describe('line action cluster', () => {
	it('uses no raw buttons of its own', () => {
		expect(actionsSource).not.toContain('<button');
	});

	it('shows every action inline, with no ⋯ menu', async () => {
		const el = await render({ onquote: vi.fn(), onspeak: vi.fn() });
		for (const label of ['Pin message', 'Save as image', 'Copy as Markdown', 'Quote reply', 'Read aloud', 'Save this message to bookmarks'])
			expect(byLabel(el, label), label).not.toBeNull();
		expect(el.querySelector('[aria-haspopup="menu"]')).toBeNull();
		expect(actionsSource).not.toContain('<Menu');
	});

	it('reflects the pin and bookmark state as pressed buttons', async () => {
		const el = await render({ pinned: true, bookmarked: true });
		expect(byLabel(el, 'Unpin message')?.getAttribute('aria-pressed')).toBe('true');
		expect(byLabel(el, 'Save this message to bookmarks')?.getAttribute('aria-pressed')).toBe('true');
	});

	it('drops pin and bookmark when the line offers neither', async () => {
		const el = await render({ pinnable: false, onbookmark: undefined });
		expect([...el.querySelectorAll('button')].map((b) => b.getAttribute('aria-label'))).toEqual([
			'Save as image',
			'Copy as Markdown'
		]);
	});

	it('saves the image from the line the cluster sits in', async () => {
		const onsaveimage = vi.fn();
		const el = await render({ onsaveimage });
		byLabel(el, 'Save as image')?.click();
		expect(onsaveimage).toHaveBeenCalledWith(el, ln);
	});

	it('turns read aloud into a pressed stop while the line is read', async () => {
		const el = await render({ onspeak: vi.fn(), speaking: true });
		expect(byLabel(el, 'Read aloud')).toBeNull();
		expect(el.querySelector('button[aria-pressed="true"]')).not.toBeNull();
	});
});

describe('read aloud gestures', () => {
	const line: Line = { ...ln, key: 'k1', text: 'hello' };
	const speakBtn = (el: HTMLElement) => el.querySelector('.speak-btn') as HTMLButtonElement;

	it('reads the quick version on a tap', async () => {
		const onspeak = vi.fn();
		const el = await render({ ln: line, onspeak });
		speakBtn(el).click();
		expect(onspeak).toHaveBeenCalledWith(line, 'tap');
		expect(speakBtn(el).getAttribute('title')).toContain('long-press');
	});

	it('reads the full text on a long press, without the trailing click tapping again', async () => {
		vi.useFakeTimers();
		const onspeak = vi.fn();
		comp = mount(LineActions, {
			target: document.body,
			props: { ln: line, pinnable: false, onsaveimage: vi.fn(), oncopymarkdown: vi.fn(), onspeak }
		});
		const btn = document.querySelector('.speak-btn') as HTMLButtonElement;
		btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
		vi.advanceTimersByTime(READ_HOLD_MS - 1);
		expect(onspeak).not.toHaveBeenCalled();
		vi.advanceTimersByTime(1);
		expect(onspeak).toHaveBeenCalledWith(line, 'hold');
		btn.dispatchEvent(new PointerEvent('pointerup', { bubbles: true }));
		btn.click();
		expect(onspeak).toHaveBeenCalledTimes(1);
		btn.click();
		expect(onspeak).toHaveBeenLastCalledWith(line, 'tap');
	});

	it('treats a short press as a tap', async () => {
		vi.useFakeTimers();
		const onspeak = vi.fn();
		comp = mount(LineActions, {
			target: document.body,
			props: { ln: line, pinnable: false, onsaveimage: vi.fn(), oncopymarkdown: vi.fn(), onspeak }
		});
		const btn = document.querySelector('.speak-btn') as HTMLButtonElement;
		btn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
		vi.advanceTimersByTime(100);
		btn.dispatchEvent(new PointerEvent('pointerup', { bubbles: true }));
		btn.click();
		vi.advanceTimersByTime(READ_HOLD_MS);
		expect(onspeak.mock.calls).toEqual([[line, 'tap']]);
	});

	it('reads the full text on Shift+click', async () => {
		const onspeak = vi.fn();
		const el = await render({ ln: line, onspeak });
		speakBtn(el).dispatchEvent(new MouseEvent('click', { bubbles: true, shiftKey: true }));
		expect(onspeak).toHaveBeenCalledWith(line, 'hold');
	});

	it('shows which mode is playing', async () => {
		readAloud.key = 'k1';
		readAloud.mode = 'quick';
		const el = await render({ ln: line, onspeak: vi.fn(), speaking: true });
		expect(el.querySelector('.read-mode')?.textContent?.trim()).toBe('Summary');
		expect(speakBtn(el).dataset.readMode).toBe('quick');
		expect(speakBtn(el).getAttribute('title')).toContain('full text');
		readAloud.mode = 'full';
		await flush();
		expect(el.querySelector('.read-mode')?.textContent?.trim()).toBe('Full');
		expect(speakBtn(el).getAttribute('title')).toContain('stop');
	});

	it('shows no mode on a line that is not playing', async () => {
		readAloud.key = 'other';
		readAloud.mode = 'quick';
		const el = await render({ ln: line, onspeak: vi.fn() });
		expect(el.querySelector('.read-mode')).toBeNull();
	});
});

describe('read aloud feedback', () => {
	const line: Line = { ...ln, key: 'k1', text: 'hello' };
	const speakBtn = () => document.querySelector('.speak-btn') as HTMLButtonElement;
	const busy = () => document.querySelector('[aria-busy="true"]');

	function delayedSpeech() {
		let fail!: (e: unknown) => void;
		const speak = vi.fn(
			(_mode: string, _onend: () => void) =>
				new Promise<'started' | 'stopped'>((_res, rej) => {
					fail = rej;
				})
		);
		const onspeak = (l: Line, gesture: ReadGesture = 'tap') =>
			read(l.key as string, gesture, { quickFirst: true, summarizes: true }, speak).catch(() => {});
		return { speak, onspeak, fail: (e: unknown) => fail(e) };
	}

	it('shows a busy speak button between the tap and the first audio, and goes idle on failure', async () => {
		const speech = delayedSpeech();
		await render({ ln: line, onspeak: speech.onspeak });
		expect(busy()).toBeNull();
		speakBtn().click();
		await flush();
		expect(speech.speak).toHaveBeenCalledTimes(1);
		expect(busy()?.contains(speakBtn())).toBe(true);
		expect(speakBtn().dataset.pending).toBe('quick');
		expect(speakBtn().getAttribute('aria-label')).toBe('Cancel reading');
		expect(speakBtn().getAttribute('title')).toContain('cancel');
		expect(document.querySelector('.read-mode')?.textContent?.trim()).toBe('Summarizing…');
		speech.fail(new Error('tts down'));
		await flush();
		expect(busy()).toBeNull();
		expect(speakBtn().getAttribute('aria-label')).toBe('Read aloud');
		expect(document.querySelector('.read-mode')).toBeNull();
	});

	it('cancels the pending read on a second tap', async () => {
		const speech = delayedSpeech();
		await render({ ln: line, onspeak: speech.onspeak });
		speakBtn().click();
		await flush();
		expect(busy()).not.toBeNull();
		speech.speak.mockImplementation(() => Promise.resolve('stopped'));
		speakBtn().click();
		await flush();
		expect(speech.speak).toHaveBeenLastCalledWith('quick', expect.any(Function));
		expect(busy()).toBeNull();
	});

	it('presents the Summary/Full mode as status text, not a control', async () => {
		readAloud.key = 'k1';
		readAloud.mode = 'quick';
		const el = await render({ ln: line, onspeak: vi.fn(), speaking: true });
		const tag = el.querySelector('.read-mode') as HTMLElement;
		expect(tag.tagName).toBe('SPAN');
		expect(tag.getAttribute('role')).toBe('status');
		expect(tag.closest('button')).toBeNull();
		expect(tag.getAttribute('title')).toBe('Reading a summary; tap the read-aloud button again for the full text');
		const css = actionsSource.slice(actionsSource.indexOf('<style>'));
		const rule = css.slice(css.indexOf('.read-mode {'), css.indexOf('}', css.indexOf('.read-mode {')));
		expect(rule).toContain('color: var(--text-muted);');
		expect(rule).not.toContain('--role-assistant');
		expect(rule).toContain('cursor: default;');
	});
});

describe('line action reveal', () => {
	it('fades the cluster until the line is hovered or focused, on hover pointers', () => {
		const css = lineSource.slice(lineSource.indexOf('<style>'));
		expect(css).toMatch(/@media \(hover: hover\) \{\s*\.line:not\(:hover, :focus-within\) \.acts:not\(\.keep\) \{\s*opacity: 0;/);
	});

	it('shows it on touch only for the tapped line', () => {
		const css = lineSource.slice(lineSource.indexOf('<style>'));
		expect(css).toMatch(/@media \(hover: none\) \{\s*\.line:not\(:focus-within\) \.acts:not\(\.keep\) \{\s*display: none;/);
		expect(lineSource).toContain('tabindex="-1"');
	});
});
