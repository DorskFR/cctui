// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';

const queries = vi.hoisted(() => [] as { queryKey: readonly unknown[]; enabled?: boolean }[]);

vi.mock('@tanstack/svelte-query', () => ({
	createQuery: (opts: () => { queryKey: readonly unknown[]; enabled?: boolean }) => {
		queries.push(opts());
		return {};
	},
	useQueryClient: () => ({ invalidateQueries: vi.fn(), setQueryData: vi.fn() })
}));

import { useServiceTokens } from './accounts';
import accountSummary from '#lib/components/organisms/accounts/account-page/AccountSettingsSummary.svelte?raw';
import accountSubPage from '#lib/components/organisms/accounts/account-page/AccountSubPage.svelte?raw';
import { subPageOpen } from '#lib/components/organisms/accounts/account-page/summary.logic.ts';

afterEach(() => {
	queries.length = 0;
	setCapabilitiesForTest(null);
});

describe('service tokens query', () => {
	it('asks nothing without service tokens', () => {
		setCapabilitiesForTest({ features: [], switchable: ['service_tokens'] });
		useServiceTokens(() => 'a1');
		expect(queries.at(-1)?.enabled).toBe(false);
	});

	it('lists an account’s tokens with service tokens on', () => {
		setCapabilitiesForTest({ features: ['service_tokens'], switchable: ['service_tokens'] });
		useServiceTokens(() => 'a1');
		expect(queries.at(-1)).toMatchObject({ queryKey: ['service-tokens', 'a1'], enabled: true });
	});

	it('mounts the account page section only with service tokens on', () => {
		expect(accountSubPage).toMatch(/subPageOpen\(sub, \{ owned, managed, tokens: hasFeature\('service_tokens'\) \}\)/);
		expect(accountSubPage).toMatch(/\{#if open\}/);
		const owner = { owned: true, managed: false };
		expect(subPageOpen('tokens', { ...owner, tokens: true })).toBe(true);
		expect(subPageOpen('tokens', { ...owner, tokens: false })).toBe(false);
		expect(subPageOpen('tokens', { owned: true, managed: true, tokens: true })).toBe(false);
		expect(accountSummary).toMatch(/showTokens = \$derived\(!managed && hasFeature\('service_tokens'\)\)/);
		expect(accountSummary).toMatch(/\{#if showTokens\}/);
	});
});
