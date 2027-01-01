// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { OAuthAccount } from '#lib/queries/index.ts';
import KitFields from './KitFields.svelte';
import { EMPTY_SPEC, type ProfileSpecForm } from './profiles';

vi.mock('#lib/queries/index.ts', () => ({
	useHarnessModels: () => ({ data: null, isLoading: false, isError: false }),
	useHarnesses: () => ({ data: null, isLoading: false, isError: false }),
	useMachineAdapters: () => ({ data: null, isLoading: false, isError: false })
}));

const acct = (id: string, provider: string): OAuthAccount =>
	({
		id,
		name: id,
		emoji: null,
		providers: [{ id: `pr-${id}`, provider, models: [], model_aliases: null }]
	}) as unknown as OAuthAccount;
// "Spark local (OpenCode)": a fireworks key, which only OpenCode runs.
const accounts = [acct('claude', 'anthropic'), acct('spark', 'fireworks'), acct('gpt', 'openai')];
const pools = [
	{ id: 'claude-pool', name: 'claude', members: [{ account_id: 'claude' }] },
	{ id: 'spark-pool', name: 'spark', members: [{ account_id: 'spark' }] }
] as never[];

let component: ReturnType<typeof mount> | undefined;
afterEach(async () => {
	if (component) await unmount(component);
	component = undefined;
	document.body.replaceChildren();
});

function render(spec: Partial<ProfileSpecForm>) {
	const draft = $state<ProfileSpecForm>({ ...EMPTY_SPEC, ...spec });
	component = mount(KitFields, {
		target: document.body,
		props: { draft, accounts, pools, usage: [], machineId: 'm1' }
	});
	flushSync();
	return draft;
}

function harnessCard(label: string): HTMLButtonElement {
	const card = [...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find((b) =>
		b.textContent?.includes(label)
	);
	if (!card) throw new Error(`no ${label} harness card`);
	return card;
}

describe('KitFields account pick follows the harness', () => {
	it('keeps an account that backs the harness', () => {
		const draft = render({ harness: 'claude-code', account_id: 'claude' });
		expect(draft.account_id).toBe('claude');
	});

	it('drops a fireworks account saved under Claude Code back to Auto', () => {
		const draft = render({ harness: 'claude-code', account_id: 'spark' });
		expect(draft.account_id).toBeNull();
	});

	it('clears the account when the harness switch makes it incompatible', () => {
		const draft = render({ harness: 'codex', account_id: 'gpt' });
		expect(draft.account_id).toBe('gpt');
		harnessCard('Claude Code').click();
		flushSync();
		expect(draft.harness).toBe('claude-code');
		expect(draft.account_id).toBeNull();
	});

	it('clears a pool none of whose members can run the harness', () => {
		const kept = render({ harness: 'claude-code', pool_id: 'claude-pool' });
		expect(kept.pool_id).toBe('claude-pool');
		harnessCard('Codex').click();
		flushSync();
		expect(kept.pool_id).toBeNull();
	});

	it('clears a fireworks-only pool under Claude Code', () => {
		const draft = render({ harness: 'claude-code', pool_id: 'spark-pool' });
		expect(draft.pool_id).toBeNull();
	});
});

describe('KitFields harness choice', () => {
	it('is a radio group of option cards whose checked card follows the draft', () => {
		const draft = render({ harness: 'codex' });
		const group = document.querySelector('[role="radiogroup"]');
		expect(group?.getAttribute('aria-label')).toBeTruthy();
		expect(harnessCard('Codex').getAttribute('aria-checked')).toBe('true');
		harnessCard('Claude Code').click();
		flushSync();
		expect(draft.harness).toBe('claude-code');
		expect(harnessCard('Claude Code').getAttribute('aria-checked')).toBe('true');
	});

	it('lays every harness on one row of equal tiles', () => {
		render({ harness: 'codex' });
		const group = document.querySelector<HTMLElement>('[role="radiogroup"]');
		const count = group?.querySelectorAll('[role="radio"]').length ?? 0;
		expect(count).toBeGreaterThan(2);
		expect(group?.style.gridTemplateColumns).toBe(`repeat(${count}, minmax(0, 1fr))`);
	});

	describe('in a real width', () => {
		const sized = (row: number) => {
			vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(row);
			vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(90);
		};
		const label = () => document.querySelector('.kit .label')?.textContent;
		afterEach(() => vi.restoreAllMocks());

		it('puts the chosen name in the label where the names do not fit', () => {
			sized(257);
			render({ harness: 'codex' });
			expect(label()).toBe('Harness · Codex');
			harnessCard('Claude Code').click();
			flushSync();
			expect(label()).toBe('Harness · Claude Code');
			expect(harnessCard('Claude Code').title).toBe('Claude Code');
		});

		it('keeps the plain label where they fit', () => {
			sized(900);
			render({ harness: 'codex' });
			expect(label()).toBe('Harness');
			expect(harnessCard('Codex').title).toBe('');
		});
	});
});
