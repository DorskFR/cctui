import { expect, it } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

// Each figure is fetched and worked out in one place, `lib/stats`, and the views show it. A view that
// queries by itself starts the next copy: take the figure from `lib/stats`, or, for data nobody else
// shows, add the file here.
const CALLERS: Record<string, string[]> = {
	useSessionStats: ['lib/components/organisms/stats/SessionTiles.svelte', 'routes/+page.svelte'],
	useTokenStats: ['lib/components/organisms/statsdock/StatsDock.svelte', 'routes/+page.svelte'],
	useUsageAnalytics: ['lib/components/organisms/overview/UsageAnalyticsSection.svelte'],
	useCacheLoss: ['lib/components/organisms/overview/CacheLossCard.svelte'],
	useAllAccountsUsage: [
		'lib/components/molecules/UsageBars.svelte',
		'lib/components/organisms/AccountCard.svelte',
		'lib/components/organisms/accounts/AccountsBoard.svelte',
		'lib/components/organisms/presets/PresetSpawnFields.svelte',
		'lib/components/organisms/settings/ProfilesGroup.svelte',
		'lib/components/organisms/spawn/spawnForm.svelte.ts',
		'lib/components/organisms/statsdock/PoolUsageList.svelte',
		'lib/components/organisms/statsdock/WindowHistory.svelte'
	],
	useAccountUsage: [
		'lib/components/molecules/LimitResetButton.svelte',
		'lib/components/molecules/UsageBars.svelte',
		'lib/components/organisms/accounts/provider-drawer/ProviderSettings.svelte'
	],
	useAccountPoolsUsage: [
		'lib/components/organisms/accounts/AccountsBoard.svelte',
		'lib/components/organisms/statsdock/PoolUsageList.svelte'
	],
	useUsageHistory: ['lib/components/organisms/statsdock/WindowHistory.svelte'],
	useUsageLedger: ['lib/components/organisms/statsdock/WindowHistory.svelte']
};

const SRC = join(process.cwd(), 'src');
const sources = readdirSync(SRC, { recursive: true, encoding: 'utf8' })
	.map((f) => f.replaceAll('\\', '/'))
	.filter((f) => /\.(svelte|ts)$/.test(f) && !/\.test\.ts$/.test(f))
	.filter((f) => !/^lib\/(queries|stats|paraglide|bindings)\//.test(f))
	.map((file) => ({ file, text: readFileSync(join(SRC, file), 'utf8') }));

it.each(Object.entries(CALLERS))('%s has no new caller', (hook, callers) => {
	const calls = new RegExp(`\\b${hook}\\(`);
	expect(sources.filter((s) => calls.test(s.text)).map((s) => s.file).sort()).toEqual(callers);
});
