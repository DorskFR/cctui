// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { createRawSnippet, flushSync, mount, tick, unmount } from 'svelte';
import ProviderPill from './ProviderPill.svelte';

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

	it('warns as the window fills', () => {
		render({ context: { fill: 0.95, text: '95%' } });
		expect(byId('provider-pill-context')?.classList.contains('tone-danger')).toBe(true);
	});

	it('prints a token count without a ring when the window is unknown', () => {
		render({ context: { fill: null, text: '160k' } });
		expect(byId('provider-pill-context')?.textContent?.trim()).toBe('160k');
		expect(document.querySelector('svg.ring')).toBeNull();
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
