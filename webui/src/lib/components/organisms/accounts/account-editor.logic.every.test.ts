import { afterAll, expect, it } from 'vitest';
import type { AccountModel, OAuthAccount } from '#lib/queries/index.ts';
import {
	accountActions,
	aliasObject,
	availableKinds,
	buildRateLimits,
	buildSoftLimits,
	buildUsageNotices,
	canEditProvider,
	envObject,
	fwModelList,
	modelList,
	ownsAccount
} from './account-editor.logic';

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

/** What a number field may hold, and what it means as a whole number, as dollars and as a pace. */
const FIELDS = ([
	[null, null, null, null], [undefined, null, null, null], ['', null, null, null], ['x', null, null, null],
	[NaN, null, null, null], [Infinity, null, null, null], [-3, 0, 0, null], [0, 0, 0, null], ['0', 0, 0, null],
	[0.4, 0, 0.4, 0.4], [1.5, 2, 1.5, 1.5], ['30', 30, 30, 30], [100, 100, 100, 100]
] as const).map(([raw, whole, usd, pace]) => ({ raw: raw as number | null, whole, usd, pace }));

// A percent window keeps cap, bypass and pace, a dollar window its dollar cap and bypass; blank,
// unreadable or not positive paces are no limit, a negative number is zero, and a window without any
// limit is not sent. Every triple of thirteen field values.
it('collects the soft limits', () => {
	for (const cap of FIELDS)
		for (const bypass of FIELDS)
			for (const pace of FIELDS) {
				const edit = { cap: cap.raw, capUsd: cap.raw, bypass: bypass.raw, paceCap: pace.raw };
				const percent = { cap_pct: cap.whole, bypass_minutes: bypass.whole, pace_cap: pace.pace };
				const dollars = { cap_usd: cap.usd, bypass_minutes: bypass.whole };
				const some = (o: object) => Object.values(o).some((v) => v !== null);
				same(edit, buildSoftLimits({ session: edit, usd_5h: edit }), {
					...(some(percent) ? { session: percent } : {}),
					...(some(dollars) ? { usd_5h: dollars } : {})
				});
			}
	settle();
});

// Blank or unreadable is unlimited; a notice step outside 1 to 100 is 10.
it('collects rate limits and the notice step', () => {
	for (const rpm of FIELDS)
		for (const tpm of FIELDS)
			same([rpm.raw, tpm.raw], buildRateLimits({ rpm: rpm.raw, tpm: tpm.raw }), { rpm: rpm.whole, tpm: tpm.whole });
	const steps: [number, number][] = [
		[-1, 10], [0, 10], [0.4, 10], [0.5, 1], [1, 1], [25.4, 25], [100, 100], [100.4, 100], [100.5, 10], [NaN, 10], [Infinity, 10]
	];
	for (const [step_pct, want] of steps)
		for (const enabled of [true, false])
			same(step_pct, buildUsageNotices({ enabled, step_pct }), { enabled, step_pct: want });
	settle();
});

// Rows are trimmed and one without its name is dropped (an alias also without its model); of two
// with one name the last counts; a model without a label is called by its id; a price list keeps its
// prices. Every pair of rows over four spellings.
it('collects the table rows', () => {
	const words = ['', ' ', 'a', ' a ', 'b'];
	const rows = words.flatMap((left) => words.map((right) => [left, right]));
	for (const one of rows)
		for (const two of rows) {
			const pair = [one, two];
			const trimmed = pair.map(([l, r]) => [l.trim(), r.trim()]);
			const input = JSON.stringify(pair);
			same(input, aliasObject(pair.map(([alias, model]) => ({ alias, model }))), Object.fromEntries(trimmed.filter(([l, r]) => l && r)));
			same(input, envObject(pair.map(([name, value]) => ({ name, value }))),
				Object.fromEntries(pair.filter(([l]) => l.trim()).map(([l, r]) => [l.trim(), r])));
			const models = trimmed.filter(([l]) => l).map(([l, r]) => ({ model: l, label: r === '' ? l : r }));
			same(input, modelList(pair.map(([model, label]) => ({ model, label, price: 1 }))), models);
			same(input, fwModelList(pair.map(([model, label]) => ({ model, label, price: 1 }) as unknown as AccountModel)),
				models.map((x) => ({ ...x, price: 1 })));
		}
	settle();
});

// An account takes one provider per family. Every set of the four families.
it('offers the kinds still free', () => {
	const kinds = [
		['anthropic', 'anthropic'], ['openai', 'openai'], ['anthropic-compatible', 'anthropic'],
		['openai-compatible', 'openai'], ['fireworks', 'fireworks'], ['google', 'google']
	];
	const families = ['anthropic', 'openai', 'fireworks', 'google'];
	for (let set = 0; set < 16; set++) {
		const taken = families.filter((_, i) => set & (1 << i));
		const a = { providers: taken.map((family) => ({ family })) } as OAuthAccount;
		same(taken, availableKinds(a), kinds.filter(([, family]) => !taken.includes(family)).map(([kind]) => kind));
	}
	settle();
});

// The owner or an admin may edit, nobody else; a managed provider stays locked for them too, and
// adding a provider needs a free kind.
it('says who may edit what', () => {
	for (const role of ['admin', 'user', 'agent'] as const)
		for (const user_id of ['owner', 'guest', null])
			same([role, user_id], ownsAccount({ user_id: 'owner' }, { role, user_id }), role === 'admin' || user_id === 'owner');
	same('no owner, no user', ownsAccount({ user_id: null as unknown as string }, { role: 'user', user_id: null }), false);
	for (const none of [null, undefined]) same(none, ownsAccount({ user_id: 'owner' }, none), false);
	for (const owned of [true, false])
		for (const flag of [true, false]) {
			same([owned, flag], canEditProvider({ managed: flag }, owned), owned && !flag);
			const all = ['edit', 'add-provider', 'delete'];
			same([owned, flag], accountActions(owned, flag), owned ? all.filter((a) => flag || a !== 'add-provider') : []);
		}
	settle();
});
