// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { AccountUsageEntry, LimitResetEntry } from '#lib/queries/index.ts';

const HOUR = 3_600_000;
const inHours = (h: number) => new Date(Date.now() + h * HOUR).toISOString();

const credit = (expires_at: string | null, extra: Partial<LimitResetEntry> = {}): LimitResetEntry => ({
	kind: 'codex',
	id: 'cr_1',
	title: 'Full reset (Weekly + 5 hr)',
	restores: ['five_hour', 'seven_day'],
	expires_at,
	resets_left: null,
	requires_limit: null,
	usable: true,
	unusable_reason: null,
	...extra
});

const row = (account: string, provider_id: string, limit_resets: LimitResetEntry[]): AccountUsageEntry => ({
	account,
	account_name: account,
	account_emoji: null,
	header_pin: true,
	account_id: provider_id,
	provider: 'openai',
	usage: null,
	windows: [{ key: 'weekly_all', kind: 'weekly_all', label: 'weekly', utilization: 40 }],
	age_secs: 0,
	limit_reset: null,
	limit_resets
});

const usage = { data: [] as AccountUsageEntry[] };

vi.mock('#lib/queries/index.ts', () => ({
	useAllAccountsUsage: () => usage,
	useAccounts: () => ({ data: [] }),
	useMachineResources: () => ({ data: [] }),
	usageKeys: { all: () => ['usage'], one: (id: string) => ['usage', id] }
}));
vi.mock('@tanstack/svelte-query', () => ({ useQueryClient: () => ({ setQueryData: vi.fn() }) }));
vi.mock('#lib/ws.svelte.ts', () => ({ ws: { onAccountUsage: () => () => {} } }));
vi.mock('#lib/settings.svelte.ts', () => ({ settings: { limitResetWarnDays: 7, monitoredMachines: [] } }));

const { default: UsageBattery } = await import('./UsageBattery.svelte');
const { default: HeaderStatus } = await import('#lib/components/organisms/header/HeaderStatus.svelte');
const { default: ResetSoonChip } = await import('./ResetSoonChip.svelte');

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	usage.data = [];
});

const dot = () => document.querySelector('[data-reset-warn]');

describe('the header usage badge dot', () => {
	it('shows an amber dot when any account has a reset expiring within the threshold', () => {
		usage.data = [row('a1', 'p1', [credit(inHours(24 * 30))]), row('a2', 'p2', [credit(inHours(48))])];
		comp = mount(UsageBattery, { target: document.body });
		flushSync();
		expect(dot()?.getAttribute('data-reset-warn')).toBe('soon');
	});

	it('turns the dot red within 24h', () => {
		usage.data = [row('a1', 'p1', [credit(inHours(5))])];
		comp = mount(UsageBattery, { target: document.body });
		flushSync();
		expect(dot()?.getAttribute('data-reset-warn')).toBe('imminent');
	});

	it('has no dot when resets are beyond the threshold or have no expiry', () => {
		usage.data = [row('a1', 'p1', [credit(inHours(24 * 9)), credit(null, { id: 'cr_2' })])];
		comp = mount(UsageBattery, { target: document.body });
		flushSync();
		expect(document.querySelector('.gauge')).not.toBeNull();
		expect(dot()).toBeNull();
	});

	it('shows the dot on the mobile status button too', () => {
		usage.data = [row('a1', 'p1', [credit(inHours(48))])];
		comp = mount(HeaderStatus, { target: document.body });
		flushSync();
		expect(document.querySelector('.status [data-reset-warn]')?.getAttribute('data-reset-warn')).toBe('soon');
	});
});

describe('the reset chip', () => {
	const chip = () => document.querySelector('[data-reset-soon]') as HTMLAnchorElement | null;

	it('is an amber link to the Limit resets page, naming the reset on hover', () => {
		comp = mount(ResetSoonChip, {
			target: document.body,
			props: { rows: [row('a1', 'p1', [credit(inHours(50))])] }
		});
		flushSync();
		const c = chip();
		expect(c?.getAttribute('data-reset-soon')).toBe('soon');
		expect(c?.tagName).toBe('A');
		expect(c?.getAttribute('href')).toBe('/accounts/a1/providers/p1/resets');
		expect(c?.getAttribute('title')?.split('\n')[0]).toBe('Full reset (Weekly + 5 hr)');
		expect(c?.textContent?.trim()).toMatch(/^1 reset · 2d \dh$/);
		expect(c?.getAttribute('title')).toContain('reset expires in 2d');
	});

	it('stays muted beyond the threshold but names the soonest expiry', () => {
		comp = mount(ResetSoonChip, {
			target: document.body,
			props: { rows: [row('a1', 'p1', [credit(inHours(24 * 20)), credit(null, { id: 'cr_2' })])] }
		});
		flushSync();
		expect(chip()?.getAttribute('data-reset-soon')).toBe('none');
		expect(chip()?.textContent?.trim()).toBe('2 resets · 20d');
	});

	it('quiet, is the count alone, and names the time once it presses', () => {
		const quiet = (hours: number) => {
			comp = mount(ResetSoonChip, {
				target: document.body,
				props: { quiet: true, rows: [row('a1', 'p1', [credit(inHours(hours), { resets_left: 2 })])] }
			});
			flushSync();
			const c = chip();
			const seen = [c?.textContent?.trim(), c?.getAttribute('href'), c?.getAttribute('aria-label')];
			unmount(comp);
			comp = null;
			return seen;
		};
		const page = '/accounts/a1/providers/p1/resets';
		expect(quiet(24 * 73 + 1)).toEqual(['2', page, '2 resets · 73d']);
		expect(quiet(50.5)).toEqual(['2 · 2d', page, '2 resets · 2d 2h']);
	});

	it('renders nothing without a claimable reset', () => {
		comp = mount(ResetSoonChip, { target: document.body, props: { rows: [row('a1', 'p1', [])] } });
		flushSync();
		expect(chip()).toBeNull();
	});
});
