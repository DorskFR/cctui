import { afterAll, expect, it } from 'vitest';
import type { StorageLifecycleRules } from '@bindings/StorageLifecycleRules';
import type { StorageSessionSize } from '@bindings/StorageSessionSize';
import { asStorageOverview, bandLabel, canSave, draftFrom, draftValid, enablesAnything, fmtBytes, isExact, rulesFrom, rulesKey, sessionLabel } from './serverStorage.logic';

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

// A size in its largest unit, with one decimal below ten. Both sides of each unit's edge.
it('writes a size', () => {
	const sizes: [number, string][] = [
		[-5, '0 B'], [0, '0 B'], [1023, '1023 B'], [1024, '1.0 KB'], [1536, '1.5 KB'], [10 * 1024, '10 KB'], [1000 * 1024, '1000 KB'],
		[1024 ** 2, '1.0 MB'], [1024 ** 3, '1.0 GB'], [2.5 * 1024 ** 4, '2.5 TB'], [2000 * 1024 ** 4, '2000 TB']
	];
	for (const [n, text] of sizes) same(n, fmtBytes(n), text);
	settle();
});

const DAYS: [number, boolean][] = [[0, false], [1, true], [1.5, false], [3650, true], [3651, false], [NaN, false]];
const KB: [number, boolean][] = [[0, false], [1, true], [65_536, true], [65_537, false]];

// A draft is good when every rule that is on is within the server's limits. It can be saved when it
// is good and changes something, and turning a rule on needs a preview of exactly this draft. Every
// draft at both sides of every limit, over three stored states and three previews.
it('guards the clean-up rules', () => {
	const off: StorageLifecycleRules = { trim: { enabled: false, after_days: 7, above_bytes: 4096 }, drop: { enabled: false, after_days: 9 } };
	const stored: StorageLifecycleRules[] = [{ trim: null, drop: null }, off, { trim: { enabled: true, after_days: 1, above_bytes: 1024 }, drop: null }];
	for (const trimOn of [true, false])
		for (const dropOn of [true, false])
			for (const [trimDays, goodDays] of DAYS)
				for (const [trimKb, goodKb] of KB)
					for (const [dropDays, goodDrop] of DAYS) {
						const draft = { trimOn, trimDays, trimKb, dropOn, dropDays };
						const good = (!trimOn || (goodDays && goodKb)) && (!dropOn || goodDrop);
						same(draft, draftValid(draft), good);
						if (!good) {
							same(draft, canSave(draft, stored[0], rulesKey(rulesFrom(draft))), false);
							continue;
						}
						const rules = rulesFrom(draft);
						same(draft, rules, {
							trim: trimOn ? { enabled: true, after_days: trimDays, above_bytes: trimKb * 1024 } : null,
							drop: dropOn ? { enabled: true, after_days: dropDays } : null
						});
						same(draft, enablesAnything(rules), trimOn || dropOn);
						same(draft, rulesFrom(draftFrom(rules)), rules);
						stored.forEach((saved, i) => {
							const first = trimOn && trimDays === 1 && trimKb === 1 && !dropOn;
							const changes = i === 2 ? !first : trimOn || dropOn;
							for (const [preview, fresh] of [[null, false], ['trim:7:1024|', false], [rulesKey(rules), true]] as const)
								same([draft, i, preview], canSave(draft, saved, preview), changes && (fresh || !(trimOn || dropOn)));
						});
					}
	same('nothing stored', draftFrom(stored[0]), { trimOn: false, trimDays: 30, trimKb: 16, dropOn: false, dropDays: 180 });
	same('stored, off', draftFrom(off), { trimOn: false, trimDays: 7, trimKb: 4, dropOn: false, dropDays: 9 });
	settle();
});

// The names shown, and an answer that is no overview is none: every field missing or of another kind.
it('reads the answer', () => {
	const real: Record<string, unknown> = { database_bytes: 1, tables: [], images: {}, lifecycle: { rules: {} } };
	const other = [undefined, null, 'x', 1, [], {}];
	same('real', asStorageOverview(real), real);
	for (const v of other) same(v, asStorageOverview(v), null);
	for (const field of Object.keys(real))
		for (const v of other) {
			const ok = field === 'database_bytes' ? v === 1 : field === 'tables' ? Array.isArray(v) : field === 'images' && JSON.stringify(v) === '{}';
			same([field, v], asStorageOverview({ ...real, [field]: v }) !== null, ok);
		}
	for (const rules of other) same(rules, asStorageOverview({ ...real, lifecycle: { rules } }) !== null, JSON.stringify(rules) === '{}');
	const bands: Record<string, string> = {
		lt_1k: 'Under 1 KB', k1_10: '1 – 10 KB', k10_100: '10 – 100 KB', k100_1m: '100 KB – 1 MB', ge_1m: '1 MB and over', lt_1d: 'Last day',
		d1_7: '1 – 7 days', d7_30: '7 – 30 days', d30_90: '30 – 90 days', ge_90d: 'Over 90 days', new_band: 'new_band'
	};
	for (const [key, label] of Object.entries(bands)) same(key, bandLabel(key), label);
	for (const [name, label] of [[null, '01234567'], [' ', '01234567'], [' n ', 'n']]) same(name, sessionLabel({ name, session_id: '0123456789' } as StorageSessionSize), label);
	same('percent', [99.9, 100, 101].map(isExact), [false, true, true]);
	settle();
});
