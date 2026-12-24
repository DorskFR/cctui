import { afterAll, expect, it } from 'vitest';
import type { AutoFollowupOverride } from '@bindings/AutoFollowupOverride';
import type { AutoFollowupThreshold } from '@bindings/AutoFollowupThreshold';
import { clampAutoFollowup, clampOverride, clampThreshold, enabledOf, isInherit, pickOf, sameOverride } from './autoFollowup';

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

/** A stored value, and what it is worth as tokens and as a percent of the window. */
const VALUES: [unknown, number | null, number | null][] = [
	[1, 1, 1], [100, 100, 100], [101, 101, null], [150_000, 150_000, null], [0, null, null], [-1, null, null], [0.4, null, null], [99.6, 100, 100], [100.4, 100, 100],
	[100.5, 101, null], [NaN, null, null], [Infinity, null, null], ['5', null, null], [null, null, null], [undefined, null, null]
];
const DEFAULT = { unit: 'tokens', value: 150_000 };
const threshold = (unit: unknown, tokens: number | null, percent: number | null) => {
	const value = unit === 'tokens' ? tokens : unit === 'percent' ? percent : null;
	return value === null ? null : { unit, value };
};

// Tokens above zero or 1 to 100 percent, the server's limits, in whole numbers; anything else is no
// threshold, so the setting falls back to its default and a session's own choice to the setting. It is
// on only when stored so. Every value, unit and switch.
it('reads what is stored', () => {
	for (const [value, tokens, percent] of VALUES)
		for (const unit of ['tokens', 'percent', 'odd', undefined])
			for (const enabled of [true, false, null, undefined, 'yes']) {
				const stored = { unit, value };
				const want = threshold(unit, tokens, percent);
				same(stored, clampThreshold(stored), want);
				same([enabled, stored], clampAutoFollowup({ enabled, threshold: stored }), { enabled: enabled === true, threshold: want ?? DEFAULT });
				same([enabled, stored], clampOverride({ enabled, threshold: stored }), { enabled: typeof enabled === 'boolean' ? enabled : null, threshold: want });
			}
	for (const none of [null, undefined, 'x', 7, {}, []]) {
		same(none, clampThreshold(none), null);
		same(none, clampAutoFollowup(none), { enabled: false, threshold: DEFAULT });
		same(none, clampOverride(none), { enabled: null, threshold: null });
	}
	settle();
});

// A choice that sets nothing inherits, and two are the same when they set the same. Every pair.
it('compares the choices of sessions', () => {
	const limits = [null, { unit: 'tokens', value: 5 }, { unit: 'percent', value: 5 }, { unit: 'tokens', value: 6 }] as (AutoFollowupThreshold | null)[];
	const all: (AutoFollowupOverride | null | undefined)[] = [null, undefined, ...[null, true, false].flatMap((enabled) => limits.map((t) => ({ enabled, threshold: t && { ...t } })))];
	const text = (o: (typeof all)[number]) => JSON.stringify(o ?? { enabled: null, threshold: null });
	for (const a of all) {
		same(a, isInherit(a), text(a) === text(null));
		for (const b of all) same([a, b], sameOverride(a, b), text(a) === text(b));
	}
	for (const [enabled, pick] of [[null, 'inherit'], [true, 'on'], [false, 'off']] as const) same(pick, [pickOf(enabled), enabledOf(pick)], [pick, enabled]);
	settle();
});
