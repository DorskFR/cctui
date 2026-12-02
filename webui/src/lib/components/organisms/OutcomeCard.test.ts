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

const AT = Date.parse('2026-11-16T10:00:00Z');
const outcome = (over: Partial<SessionOutcome> = {}): SessionOutcome => ({
	id: 'o-1',
	session_id: 's-1',
	status: 'result',
	headline: 'Opened PR 12',
	body: 'All checks pass.',
	evidence: ['https://example.test/pr/12', '/tmp/test.log'],
	source: 'tool',
	created_at: new Date(AT).toISOString(),
	...over
});

type Lines = { role: string; text?: string; ts: number }[];
const reply = (text: string, ts = AT - 1_000) => ({ role: 'assistant', text, ts });

async function render(o: SessionOutcome | null, extra: { variant?: 'strip' | 'inline'; lines?: Lines } = {}) {
	comp = mount(OutcomeCard, { target: document.body, props: { outcome: o, ...extra } });
	await flush();
}

async function remount(o: SessionOutcome) {
	if (comp) unmount(comp);
	document.body.innerHTML = '';
	await render(o);
}

const strip = () => document.querySelector('[data-testid="outcome-strip"]');
const inline = () => document.querySelector('[data-testid="outcome-inline"]');
const dismiss = () =>
	document.querySelector(`button[aria-label="${m.outcome_dismiss()}"]`) as HTMLButtonElement;
const click = (b: HTMLButtonElement) => {
	b.click();
	flushSync();
};

describe('OutcomeCard strip', () => {
	it('is a one-line summary: status and headline, no body or evidence', async () => {
		await render(outcome({ body: 'Long body.\n\n'.repeat(40) }));
		expect(strip()?.textContent).toContain('Result');
		expect(strip()?.textContent).toContain('Opened PR 12');
		expect(document.body.textContent).not.toContain('Long body.');
		expect(document.querySelector('button[aria-expanded]')).toBeNull();
		expect(document.querySelector('code')).toBeNull();
	});

	it('stays dismissed across a remount until a newer outcome arrives', async () => {
		await render(outcome());
		click(dismiss());
		expect(strip()).toBeNull();
		await remount(outcome());
		expect(strip()).toBeNull();
		await remount(outcome({ id: 'o-2', headline: 'Second result' }));
		expect(strip()?.textContent).toContain('Second result');
	});

	it('dismisses per session', async () => {
		await render(outcome());
		click(dismiss());
		await remount(outcome({ id: 'o-9', session_id: 's-9' }));
		expect(strip()).not.toBeNull();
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

describe('OutcomeCard inline', () => {
	it('shows the full outcome: headline, body and evidence', async () => {
		await render(outcome({ body: 'All checks pass.\n\nThe report is attached.' }), {
			variant: 'inline',
			lines: [{ role: 'user', text: 'ship it', ts: AT - 60_000 }, reply('Working on it.')]
		});
		const card = inline();
		expect(card?.textContent).toContain('Result');
		expect(card?.textContent).toContain('Opened PR 12');
		expect(card?.querySelector('[data-testid="outcome-body"]')?.textContent).toContain(
			'The report is attached.'
		);
		expect(card?.querySelector('a')?.getAttribute('href')).toBe('https://example.test/pr/12');
		expect(card?.querySelector('code')?.textContent).toBe('/tmp/test.log');
		expect(strip()).toBeNull();
	});

	it('leaves the body out when the last reply already says it', async () => {
		await render(outcome(), { variant: 'inline', lines: [reply('Done. **All checks pass.**')] });
		expect(inline()).not.toBeNull();
		expect(inline()?.querySelector('[data-testid="outcome-body"]')).toBeNull();
		expect(inline()?.textContent).toContain('Opened PR 12');
		expect(inline()?.querySelector('code')?.textContent).toBe('/tmp/test.log');
	});

	it('still shows after the strip is dismissed', async () => {
		await render(outcome());
		click(dismiss());
		if (comp) unmount(comp);
		await render(outcome(), { variant: 'inline', lines: [reply('Done.')] });
		expect(inline()).not.toBeNull();
	});

	it('steps aside once a newer prompt starts another turn', async () => {
		await render(outcome(), {
			variant: 'inline',
			lines: [reply('Done.'), { role: 'user', text: 'one more thing', ts: AT + 30_000 }]
		});
		expect(inline()).toBeNull();
	});

	it('renders nothing for an inferred outcome', async () => {
		await render(outcome({ status: 'ended_without_outcome', source: 'inferred' }), {
			variant: 'inline',
			lines: [reply('Done.')]
		});
		expect(document.body.textContent?.trim()).toBe('');
	});
});
