import { afterAll, expect, it } from 'vitest';
import type { TokenUsage } from '@bindings/TokenUsage';
import { bustReasonKey, tokenUsageLayout, tokenUsageTitle } from './TokenUsage.logic';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

// The sum counts everything unless it is given, and shows only when there is one, or only in the
// narrow form when not asked for; cache, cost, cold and bust show only when they say something; the
// tooltip writes what shows, in that order. Every combination of nothing and something.
it('lays out what a turn used', () => {
	const fmt = { num: (n: number) => `${n}`, usd: (n: number) => `$${n}` };
	for (const tokens_in of [0, 1])
		for (const tokens_out of [0, 20])
			for (const cache_read_tokens of [0, 1])
				for (const cache_creation_tokens of [0, 4000])
					for (const cost_usd of [0, 0.5, null, NaN])
						for (const cache_bust of [undefined, { lost_tokens: 1, lost_usd: 1, reason: 'x' }])
							for (const sum of [undefined, null, 0, 9])
								for (const showSum of [undefined, true, false])
									for (const cold of [undefined, true]) {
										const usage = { tokens_in, tokens_out, cache_read_tokens, cache_creation_tokens, cost_usd, cache_bust } as TokenUsage;
										const cache = cache_read_tokens + cache_creation_tokens;
										const total = sum ?? tokens_in + tokens_out + cache;
										const layout = tokenUsageLayout(usage, { sum, showSum, cold });
										same([usage, sum, showSum, cold], layout, {
											total, cacheTotal: cache, cost: cost_usd || 0, sumMode: total === 0 ? 'never' : showSum === false ? 'compact-only' : 'always',
											showCache: cache !== 0, showCost: cost_usd === 0.5, showCold: cold === true, showBust: cache_bust !== undefined
										});
										const parts = [total && `Σ${total}`, `↑${tokens_in}`, `↓${tokens_out}`, cache && `⚡${cache}`, cost_usd && '$0.5', cold && '❄️', cache_bust && '💥'];
										same([usage, sum, cold], tokenUsageTitle(usage, layout, fmt), parts.filter(Boolean).join(' '));
									}
	same('defaults', tokenUsageLayout({ tokens_in: 1, tokens_out: 1, cache_read_tokens: 0, cache_creation_tokens: 0, cost_usd: 0 }).sumMode, 'always');
	for (const [reason, key] of [['ttl_expired', 'ttl_expired'], ['provider_miss', 'provider_miss'], ['unknown', 'unknown'], ['new', 'unknown'], ['', 'unknown']])
		same(reason, bustReasonKey(reason), key);
	settle();
});
