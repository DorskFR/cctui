// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
type Options = NonNullable<Parameters<typeof import('html-to-image').toPng>[1]>;

type Seen = {
	maxHeight: string;
	overflow: string;
	mask: string;
	toggleShown: boolean;
	toggleKept: boolean;
	bubbleKept: boolean;
	height: number | undefined;
};
const seen: Seen[] = [];

vi.mock('html-to-image', () => ({
	toPng: vi.fn(async (node: HTMLElement, opts: Options) => {
		const bubble = node.querySelector<HTMLElement>('.bubble') as HTMLElement;
		const toggle = node.querySelector<HTMLElement>('[data-bubble-toggle]') as HTMLElement;
		seen.push({
			maxHeight: bubble.style.maxHeight,
			overflow: bubble.style.overflow,
			mask: bubble.style.getPropertyValue('mask-image'),
			toggleShown: toggle.style.display !== 'none',
			toggleKept: opts.filter?.(toggle) ?? true,
			bubbleKept: opts.filter?.(bubble) ?? true,
			height: opts.height
		});
		return 'data:image/png;base64,';
	})
}));

const ok = vi.fn();
const error = vi.fn();
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: (...a: unknown[]) => ok(...a), error: (...a: unknown[]) => error(...a) } }));

const { saveLineImage } = await import('./lineActions');

afterEach(() => {
	seen.length = 0;
	ok.mockReset();
	error.mockReset();
	document.body.innerHTML = '';
});

function collapsedLine() {
	document.body.innerHTML = `
		<div class="conv"><div class="line assistant" data-seq="5">
			<div class="bubble assistant clamped cut"><p>long</p></div>
			<button data-bubble-toggle aria-expanded="false">Show more</button>
			<div class="line-actions"><button class="save">img</button></div>
		</div></div>`;
	const line = document.querySelector('.line') as HTMLElement;
	Object.defineProperty(line, 'scrollHeight', { configurable: true, get: () => 1800 });
	return {
		line,
		bubble: document.querySelector('.bubble') as HTMLElement,
		toggle: document.querySelector('[data-bubble-toggle]') as HTMLElement,
		from: document.querySelector('.save') as HTMLElement
	};
}

describe('saveLineImage on a collapsed message', () => {
	it('exports the bubble unclamped, full height, without the expand control', async () => {
		const { from } = collapsedLine();
		await saveLineImage(from, { role: 'assistant', ts: 1, html: '<p>long</p>', seq: 5 });
		expect(error).not.toHaveBeenCalled();
		expect(ok).toHaveBeenCalledOnce();
		expect(seen).toHaveLength(1);
		const [s] = seen;
		expect(s.maxHeight).toBe('none');
		expect(s.overflow).toBe('visible');
		expect(s.mask).toBe('none');
		expect(s.toggleShown).toBe(false);
		expect(s.toggleKept).toBe(false);
		expect(s.bubbleKept).toBe(true);
		expect(s.height).toBe(1800 + 32);
	});

	it('leaves the on-screen bubble collapsed afterwards', async () => {
		const { from, bubble, toggle } = collapsedLine();
		await saveLineImage(from, { role: 'assistant', ts: 1, html: '<p>long</p>', seq: 5 });
		expect(bubble.classList.contains('clamped')).toBe(true);
		expect(bubble.getAttribute('style') ?? '').toBe('');
		expect(toggle.style.display).toBe('');
		expect(toggle.getAttribute('aria-expanded')).toBe('false');
	});
});
