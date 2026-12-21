// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { AccountUsageEntry, LimitResetEntry, OAuthAccount } from '#lib/queries/index.ts';

const grant: LimitResetEntry = {
	kind: 'codex',
	id: 'grant-1',
	title: 'Full reset',
	restores: ['five_hour'],
	expires_at: new Date(Date.now() + 2 * 24 * 3_600_000).toISOString(),
	resets_left: 3,
	requires_limit: null,
	usable: true,
	unusable_reason: null
};

const row = (providerId: string, provider: string, limit_resets: LimitResetEntry[]): AccountUsageEntry =>
	({
		account: 'acct',
		account_name: 'alpha',
		account_emoji: null,
		header_pin: false,
		account_id: providerId,
		provider,
		usage: null,
		windows: [],
		age_secs: 0,
		limit_reset: null,
		limit_resets
	}) as AccountUsageEntry;

vi.mock('#lib/queries/index.ts', () => ({
	useAllAccountsUsage: () => ({
		data: [row('p1', 'anthropic', []), row('p2', 'openai', [grant])]
	}),
	useResourceShares: () => ({ data: [] }),
	useAccountActions: () => ({ update: vi.fn(), updateProvider: vi.fn() })
}));
vi.mock('#lib/components/molecules/UsageBars.svelte', () => ({ default: () => {} }));
vi.mock('#lib/components/molecules/LimitResetButton.svelte', () => ({ default: () => {} }));
vi.mock('#lib/components/molecules/ResourceShares.svelte', () => ({ default: () => {} }));

const { default: AccountCard } = await import('./AccountCard.svelte');

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const account = {
	id: 'acct',
	name: 'alpha',
	emoji: null,
	user_name: 'owner',
	pool_eligible: true,
	providers: [
		{ id: 'p1', account_id: 'acct', provider: 'anthropic', family: 'anthropic' },
		{ id: 'p2', account_id: 'acct', provider: 'openai', family: 'openai' }
	],
	created_at: '2026-01-01T00:00:00Z'
} as unknown as OAuthAccount;

describe('AccountCard limit-reset badge', () => {
	it('shows only in the column of the provider that holds the resets, never in the header', () => {
		comp = mount(AccountCard, { target: document.body, props: { account, compact: false, owned: true } });
		flushSync();
		const head = document.querySelector('header.head') as HTMLElement;
		expect(head.querySelector('[data-reset-soon]')).toBeNull();

		const cells = [...document.querySelectorAll('.columns .cell')] as HTMLElement[];
		expect(cells).toHaveLength(2);
		expect(cells[0].querySelector('[data-reset-soon]')).toBeNull();
		const chip = cells[1].querySelector('[data-reset-soon]') as HTMLElement;
		expect(chip).not.toBeNull();
		expect(chip.textContent).toMatch(/3/);
		expect(document.querySelectorAll('[data-reset-soon]')).toHaveLength(1);
	});
});
