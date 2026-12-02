// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionOutcome } from '@bindings/SessionOutcome';
import { m } from '#lib/paraglide/messages.js';
import OutcomeCard from './OutcomeCard.svelte';

const flush = () => new Promise((r) => setTimeout(r, 0));

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => localStorage.clear());
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const outcome = (over: Partial<SessionOutcome> = {}): SessionOutcome => ({
	id: 'o-1',
	session_id: 's-1',
	status: 'result',
	headline: 'Opened PR 12',
	body: 'All checks pass.',
	evidence: ['https://example.test/pr/12', '/tmp/test.log'],
	source: 'tool',
	created_at: '2026-11-16T10:00:00Z',
	...over
});

async function render(o: SessionOutcome | null, repeated = false) {
	comp = mount(OutcomeCard, { target: document.body, props: { outcome: o, repeated } });
	await flush();
}

async function remount(o: SessionOutcome) {
	if (comp) unmount(comp);
	document.body.innerHTML = '';
	await render(o);
}

const toggle = () => document.querySelector('button[aria-expanded]') as HTMLButtonElement;
const dismiss = () =>
	document.querySelector(`button[aria-label="${m.outcome_dismiss()}"]`) as HTMLButtonElement;
const click = (b: HTMLButtonElement) => {
	b.click();
	flushSync();
};

describe('OutcomeCard', () => {
	it('starts as a one-line strip: status and headline, no body', async () => {
		await render(outcome({ body: 'Long body.\n\n'.repeat(40) }));
		expect(toggle().getAttribute('aria-expanded')).toBe('false');
		expect(document.body.textContent).toContain('Result');
		expect(document.body.textContent).toContain('Opened PR 12');
		expect(document.querySelector('[data-testid="outcome-detail"]')).toBeNull();
	});

	it('expands to the body and evidence, and remembers it across a remount', async () => {
		await render(outcome());
		click(toggle());
		const text = document.body.textContent ?? '';
		expect(text).toContain('All checks pass.');
		expect(document.querySelector('a')?.getAttribute('href')).toBe('https://example.test/pr/12');
		expect(document.querySelector('code')?.textContent).toBe('/tmp/test.log');
		await remount(outcome());
		expect(toggle().getAttribute('aria-expanded')).toBe('true');
		click(toggle());
		await remount(outcome());
		expect(toggle().getAttribute('aria-expanded')).toBe('false');
	});

	it('stays dismissed across a remount until a newer outcome arrives', async () => {
		await render(outcome());
		click(dismiss());
		expect(document.querySelector('[data-testid="outcome-strip"]')).toBeNull();
		await remount(outcome());
		expect(document.querySelector('[data-testid="outcome-strip"]')).toBeNull();
		await remount(outcome({ id: 'o-2', headline: 'Second result' }));
		expect(document.body.textContent).toContain('Second result');
		expect(toggle().getAttribute('aria-expanded')).toBe('false');
	});

	it('dismisses per session', async () => {
		await render(outcome());
		click(dismiss());
		await remount(outcome({ id: 'o-9', session_id: 's-9' }));
		expect(document.querySelector('[data-testid="outcome-strip"]')).not.toBeNull();
	});

	it('leaves the body out when the last reply already says it', async () => {
		await render(outcome(), true);
		click(toggle());
		expect(document.body.textContent).not.toContain('All checks pass.');
		expect(document.querySelector('code')?.textContent).toBe('/tmp/test.log');
	});

	it('renders nothing for an inferred outcome or none', async () => {
		await render(outcome({ status: 'ended_without_outcome', source: 'inferred' }));
		expect(document.body.textContent?.trim()).toBe('');
		if (comp) unmount(comp);
		comp = null;
		await render(null);
		expect(document.body.textContent?.trim()).toBe('');
	});
});
