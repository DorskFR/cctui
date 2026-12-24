// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { createRawSnippet, flushSync, mount, tick, unmount } from 'svelte';
import ProviderPill from './ProviderPill.svelte';
import pillSource from './ProviderPill.svelte?raw';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const details = createRawSnippet(() => ({ render: () => '<div data-testid="pill-details">claude-opus-5-5 · 1M window</div>' }));

function render(props: Record<string, unknown> = {}) {
	comp = mount(ProviderPill, {
		target: document.body,
		props: {
			adapter: 'claude_code',
			model: 'claude-opus-5-5',
			effort: 'high',
			context: { fill: 0.28, text: '28%' },
			cost: '$2.38',
			label: 'Session details',
			children: details,
			'data-journey': 'head-details',
			...props
		}
	});
	flushSync();
	return document.querySelector('[data-journey="head-details"]') as HTMLElement;
}

const byId = (id: string) => document.querySelector(`[data-testid="${id}"]`);

describe('ProviderPill', () => {
	it('shows logo, short model, effort, context and cost in one trigger', () => {
		const trigger = render();
		expect(trigger.tagName).toBe('BUTTON');
		expect(trigger.getAttribute('aria-label')).toBe('Session details');
		expect(trigger.querySelector('.adapter')).not.toBeNull();
		expect(byId('provider-pill-model')?.textContent).toBe('opus-5-5 · high');
		expect(byId('provider-pill-context')?.textContent?.trim()).toBe('28%');
		expect(byId('provider-pill-context')?.querySelector('svg.ring')).not.toBeNull();
		expect(byId('provider-pill-cost')?.textContent).toBe('$2.38');
	});

	it('draws the ring arc as the context fill', () => {
		render({ context: { fill: 0.5, text: '50%' } });
		const arc = document.querySelector('svg.ring .arc') as SVGCircleElement;
		const [dash, gap] = (arc.getAttribute('stroke-dasharray') ?? '').split(' ').map(Number);
		expect(dash / gap).toBeCloseTo(0.5, 5);
	});

	it.each([
		[0, 0.02],
		[0.03, 0.03],
		[0.05, 0.05]
	])('draws the true arc at low fill: %d', (fill, shown) => {
		render({ context: { fill, text: '3%' } });
		const arc = document.querySelector('svg.ring .arc') as SVGCircleElement;
		const [dash, gap] = (arc.getAttribute('stroke-dasharray') ?? '').split(' ').map(Number);
		expect(dash / gap).toBeCloseTo(shown, 5);
		expect(byId('provider-pill-context')?.textContent?.trim()).toBe('3%');
	});

	it('pins the panel width to the viewport so late content cannot push it off screen', () => {
		const trigger = render();
		const panel = document.getElementById(trigger.getAttribute('popovertarget') ?? '') as HTMLElement;
		const style = panel.getAttribute('style') ?? '';
		expect(style).toContain('max-width: none');
		expect(style).toContain('padding: var(--sp-2) var(--sp-3)');
		// happy-dom drops min() from inline styles; the e2e measures the width in Chromium.
		expect(pillSource).toContain('panelStyle="width: min(24rem, calc(100vw - 12px));');
	});

	it('warns as the window fills', () => {
		render({ context: { fill: 0.95, text: '95%' } });
		expect(byId('provider-pill-context')?.classList.contains('tone-danger')).toBe(true);
	});

	it('prints a token count without a ring when the window is unknown', () => {
		render({ context: { fill: null, text: '160k' } });
		expect(byId('provider-pill-context')?.textContent?.trim()).toBe('160k');
		expect(document.querySelector('svg.ring')).toBeNull();
	});

	it.each([
		[0.01, 'tone-ok', 14.75],
		[0.05, 'tone-ok', 16.25],
		[0.2, 'tone-ok', 27.5],
		[0.75, 'tone-warn', 68.75],
		[0.95, 'tone-danger', 83.75],
		[1.4, 'tone-danger', 87.5]
	])('fills the logo and the edge on a phone: %d, %s', (fill, tone, level) => {
		const trigger = render({ adapter: 'claude-code', brief: true, ringOnly: true, context: { fill, text: 'x%' } });
		expect(trigger.getAttribute('aria-label')).toBe('Session details, x%');
		const style = document.querySelector('.glass .ink')?.getAttribute('style') ?? '';
		expect(style).toContain('var(--c-amber)');
		expect(document.querySelector('.edge')?.classList.contains(tone)).toBe(true);
		expect(Number(/inset\(([\d.]+)%/.exec(style)?.[1])).toBeCloseTo(100 - level, 1);
		expect(document.querySelector('svg.ring')).toBeNull();
	});

	it.each([
		['claude-code', '--c-amber'],
		['codex', '--c-blue']
	])('gives the edge the colour of the logo until it warns: %s', (adapter, colour) => {
		for (const [fill, tone] of [
			[0.26, 'tone-ok'],
			[0.69, 'tone-ok'],
			[0.7, 'tone-warn'],
			[0.9, 'tone-danger']
		] as const) {
			render({ adapter, ringOnly: true, context: { fill, text: 'x%' } });
			const edge = document.querySelector('.edge') as HTMLElement;
			expect(document.querySelector('.glass .ink')?.getAttribute('style')).toContain(`color: var(${colour})`);
			expect(edge.style.getPropertyValue('--ink')).toBe(`var(${colour})`);
			expect(edge.style.getPropertyValue('--edge')).toBe('');
			expect([...edge.classList].filter((c) => c.startsWith('tone-'))).toEqual([tone]);
			if (comp) unmount(comp);
			comp = null;
		}
		// happy-dom does not resolve scoped CSS.
		expect(pillSource).toMatch(/\.edge \{[^}]*--edge: var\(--ink\);/);
		expect(pillSource).toMatch(/\.edge\.tone-warn \{\s*--edge: var\(--warn\);/);
		expect(pillSource).toMatch(/\.edge\.tone-danger \{\s*--edge: var\(--danger\);/);
	});

	it('keeps only the logo and context when brief', () => {
		render({ brief: true });
		expect(document.querySelector('.adapter')).not.toBeNull();
		expect(byId('provider-pill-context')).not.toBeNull();
		expect(byId('provider-pill-model')).toBeNull();
		expect(byId('provider-pill-cost')).toBeNull();
	});

	it('drops what the session does not have', () => {
		render({ model: null, effort: null, context: null, cost: null });
		expect(byId('provider-pill-model')).toBeNull();
		expect(byId('provider-pill-context')).toBeNull();
		expect(byId('provider-pill-cost')).toBeNull();
	});

	it('opens a popover holding the details', async () => {
		const trigger = render();
		const panel = document.getElementById(trigger.getAttribute('popovertarget') ?? '') as HTMLElement & {
			showPopover: () => void;
			hidePopover: () => void;
		};
		expect(panel).not.toBeNull();
		const fire = (newState: 'open' | 'closed') =>
			panel.dispatchEvent(Object.assign(new Event('toggle'), { newState }));
		panel.showPopover = () => fire('open');
		panel.hidePopover = () => fire('closed');
		expect(byId('pill-details')).toBeNull();

		trigger.click();
		panel.showPopover();
		await tick();
		flushSync();
		expect(trigger.getAttribute('aria-expanded')).toBe('true');
		expect(byId('pill-details')?.textContent).toContain('1M window');
	});
});
