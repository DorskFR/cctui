import { afterAll, expect, it } from 'vitest';
import type { ProviderIndicator, ProviderStatus } from '#lib/queries/index.ts';
import { degraded, familyLabel, indicatorTone, isDegraded, severityLabel, worstIndicator } from './provider-status.logic';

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

/** Every indicator, mildest first, with its colour and word; the first two show nothing. */
const INDICATORS: [ProviderIndicator, string | null, string][] = [
	['unknown', null, ''], ['none', null, ''], ['minor', 'warn', 'degraded'], ['major', 'danger', 'partial outage'], ['critical', 'danger', 'major outage']
];

// Only a degraded family shows, and the worst decides the colour. All lists of up to three over two families.
it('shows the worst incident', () => {
	const pool = INDICATORS.flatMap(([indicator], rank) => ['anthropic', 'openai'].map((family) => ({ s: { family, indicator } as ProviderStatus, rank })));
	const walk = (list: typeof pool) => {
		const statuses = list.map((x) => x.s);
		const bad = list.filter((x) => x.rank > 1);
		same(statuses, degraded(statuses), bad.map((x) => x.s));
		same(statuses, worstIndicator(statuses), bad.length ? INDICATORS[Math.max(...bad.map((x) => x.rank))][0] : null);
		if (list.length < 3) for (const x of pool) walk([...list, x]);
	};
	walk([]);
	same('not loaded', [degraded(undefined), worstIndicator(undefined)], [[], null]);
	for (const [indicator, tone, word] of INDICATORS) {
		same(indicator, [isDegraded(indicator), indicatorTone(indicator)], [tone !== null, tone]);
		if (word) same(indicator, severityLabel(indicator), word);
	}
	same('none', indicatorTone(null), null);
	same('names', ['anthropic', 'openai', 'odd'].map(familyLabel), ['Claude', 'Codex', 'odd']);
	settle();
});
