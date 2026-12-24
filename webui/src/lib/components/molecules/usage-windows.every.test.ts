import { expect, it } from 'vitest';
import type { SoftLimitConfig, UsageWindow } from '#lib/queries/index.ts';
import { editorWindowKeys, isUsdKey, mergeUsageWindows, windowLabelFromKey } from './usage-windows';

const USD = ['session_usd', 'usd_5h', 'usd_7d', 'usd_monthly'];
/** Key, its own short name, and whether it is one cctui knows. */
const KEYS: [string, string, boolean][] = [
	['session', '5h', true], ['weekly_all', '7d', true], ['weekly_model:fable', 'fable', true],
	['session_usd', 'Session', true], ['usd_5h', '5h', true], ['usd_7d', '7d', true],
	['usd_monthly', 'Monthly', true], ['daily', 'daily', false], ['x_weekly_model:', 'x_weekly_model:', false]
];
const LIMITS: SoftLimitConfig[] = [
	{}, { cap_pct: 0 }, { cap_pct: 80, bypass_minutes: 0 }, { cap_usd: 2.5, bypass_minutes: 30 }, { pace_cap: 1.5 }
];
const pace = { elapsed_fraction: 0.5, expected_pct: 50, ratio: 1.4 };

// Usage first in server order, then the windows that only have a limit; every number of both sides is
// carried over, and a known key always reads by its short name, others by what the server says. All
// ordered pairs of nine keys, each reported, limited, both or neither, with five kinds of limit.
it('joins usage and limits, one row per window', () => {
	let cases = 0;
	const wrong: string[] = [];
	const same = (input: unknown, got: unknown, want: unknown) => {
		cases++;
		const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
		if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
	};
	for (const [key, name] of KEYS) {
		same(key, windowLabelFromKey(key), name);
		same(key, isUsdKey(key), USD.includes(key));
	}
	for (const a of KEYS)
		for (const b of KEYS)
			for (let on = 0; a !== b && on < 16; on++)
				for (const limit of LIMITS)
					for (const label of ['', 'Server name']) {
						const pair = [a, b];
						const reported = pair.filter((_, i) => on & (1 << i));
						const limited = pair.filter((_, i) => on & (4 << i));
						const full = label !== '';
						const windows: UsageWindow[] = reported.map(([key]) => ({
							key, kind: 'k', label, utilization: 0,
							...(full ? { amount_usd: 0, resets_at: 'later', pace } : {})
						}));
						const limits = limited.length || full ? Object.fromEntries(limited.map(([k]) => [k, limit])) : null;
						const row = ([key, name, known]: (typeof KEYS)[number], seen: boolean) => {
							const l = limited.some(([k]) => k === key) ? limit : {};
							return {
								key,
								label: seen && full && !known ? label : name,
								utilization: seen ? 0 : null,
								amountUsd: seen && full ? 0 : null,
								resets: seen && full ? 'later' : null,
								cap: l.cap_pct ?? null,
								capUsd: l.cap_usd ?? null,
								bypass: l.bypass_minutes ?? null,
								paceCap: l.pace_cap ?? null,
								observed: seen,
								usd: USD.includes(key),
								pace: seen && full ? pace : null
							};
						};
						const only = limited.filter((k) => !reported.includes(k));
						same([windows, limits], mergeUsageWindows(windows, limits), {
							observed: reported.map((k) => row(k, true)),
							unobserved: only.map((k) => row(k, false))
						});

						if (limit !== LIMITS[0]) continue;
						for (const family of [undefined, 'anthropic', 'fireworks', 'google'])
							for (const probed of [true, false]) {
								const metered = family === 'fireworks' || family === 'google';
								const always = [...(metered ? [] : ['session', 'weekly_all']), ...(metered || probed ? USD : [])];
								const want = [...new Set([...always, ...reported.map(([k]) => k), ...limited.map(([k]) => k)])];
								same([windows, limits, family, probed], editorWindowKeys(windows, limits, family, probed),
									want.map((key) => {
										const known = KEYS.find(([k]) => k === key) ?? a;
										return { key, label: row(known, reported.includes(known)).label };
									}));
							}
					}
	same('not probed', editorWindowKeys([], null).map((k) => k.key), ['session', 'weekly_all']);
	expect(wrong).toEqual([]);
	console.info(`akashi: {"cases": ${cases}, "complete": true}`);
});
