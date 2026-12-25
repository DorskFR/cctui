import { afterAll, expect, it } from 'vitest';
import type { AccountPoolView } from '@bindings/AccountPoolView';
import type { AccountUsageEntry, OAuthAccount } from '#lib/queries/index.ts';
import { acceptsDrop, exhaustedWindow, groupAccounts, membershipAfterMove, newPoolOwner, poolOf } from './pools.logic';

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

const IDS = ['a', 'b', 'c'];
const ids = (list: { id: string }[]) => list.map((x) => x.id);
/** Members in the order wanted; the server may list them in another one. */
const pool = (id: string, members: string[], turned: boolean): AccountPoolView => {
	const list = members.map((account_id, position) => ({ account_id, position, name: '', owned: true, pool_eligible: true }));
	return { id, user_id: 'u1', name: id, strategy: 'ordered', failover: false, created_at: '', members: turned ? list.reverse() : list };
};
const orders = (of: string[]): string[][] =>
	[[], ...of.flatMap((x) => orders(of.filter((o) => o !== x)).map((rest) => [x, ...rest]))];
const account = (id: string, user_id = 'u1', pool_eligible = true) => ({ id, user_id, pool_eligible }) as OAuthAccount;

// An account is in one pool, the first that lists it; pools keep the order of their positions, and a
// member that no longer exists is left out. Moving it takes it off its pool and puts it last in the
// other; into its own pool, or out of none, nothing changes. Two pools with every ordered choice of
// three members each, doubles included, listed either way round. Assumed for the move: no doubles.
it('groups and moves pooled accounts', () => {
	for (const first of orders(IDS))
		for (const second of orders(IDS))
			for (const turned of [true, false]) {
				const pools = [pool('p1', first, turned), pool('p2', second, turned)];
				const input = JSON.stringify([first, second, turned]);
				const known = ['c', 'a'].map((id) => account(id));
				const got = groupAccounts(known, pools);
				const lives = (id: string) => id !== 'b';
				same(input, got.pooled.map((g) => [g.pool.id, ids(g.accounts)]), [
					['p1', first.filter(lives)],
					['p2', second.filter((id) => lives(id) && !first.includes(id))]
				]);
				same(input, ids(got.solo), ['c', 'a'].filter((id) => ![...first, ...second].includes(id)));
				for (const id of IDS) {
					const home = first.includes(id) ? 0 : second.includes(id) ? 1 : null;
					same([input, id], poolOf(pools, id)?.id, home === null ? undefined : pools[home].id);
					if (first.some((x) => second.includes(x))) continue;
					for (const to of [0, 1, null]) {
						const left = [first, second].map((list) => list.filter((x) => x !== id));
						const want = home === to ? [] : [
							...(home === null ? [] : [{ poolId: pools[home].id, accounts: left[home] }]),
							...(to === null ? [] : [{ poolId: pools[to].id, accounts: [...left[to], id] }])
						];
						same([input, id, to], membershipAfterMove(pools, id, to === null ? null : pools[to]), want);
					}
				}
			}
	settle();
});

// A pool takes a known account that is not in it yet and is its owner's or open to pools.
it('says where an account may be dropped', () => {
	for (const known of [true, false])
		for (const member of [true, false])
			for (const own of [true, false])
				for (const open of [true, false]) {
					const accounts = [account('z', 'u1', true), ...(known ? [account('a', own ? 'u1' : 'u2', open)] : [])];
					const target = pool('p', member ? ['b', 'a'] : ['b'], false);
					same([known, member, own, open], acceptsDrop(target, 'a', accounts), known && !member && (own || open));
				}
	settle();
});

// The first full window of the account's own rows counts. All lists of up to three of six rows.
it('finds the window that is used up', () => {
	const row = (name: string, provider: string, ...used: number[]) =>
		({ account: name, provider, windows: used.map((utilization, i) => ({ key: `${i}`, utilization })) }) as AccountUsageEntry;
	const rows = [row('a', 'p0'), row('a', 'p1', 99.9), row('a', 'p2', 99, 100, 101), row('a', 'p3', 130), row('b', 'p4', 100), row('b', 'p5', 0)];
	const full = [null, null, '1', '0', '0', null];
	const walk = (list: AccountUsageEntry[]) => {
		for (const id of ['a', 'b', 'c']) {
			const hit = list.find((r) => r.account === id && full[rows.indexOf(r)] !== null);
			const got = exhaustedWindow(list, id);
			same([id, list], got && [got.provider, got.window.key], hit ? [hit.provider, full[rows.indexOf(hit)]] : null);
		}
		if (list.length < 3) for (const r of rows) walk([...list, r]);
	};
	walk([]);
	for (const none of [null, undefined]) same(none, exhaustedWindow(none, 'a'), null);
	settle();
});

// A new pool goes to the owner of the account dropped, else to the admin if listed, else to the
// first listed; someone who sees no list names nobody.
it('says who owns a new pool', () => {
	for (const owners of [[], ['x'], ['x', 'me'], ['me', 'x']])
		for (const dropped of [null, undefined, '', 'x', 'gone'])
			for (const self of [null, undefined, '', 'me', 'ghost']) {
				const want = [dropped, owners.find((o) => o === self), owners[0]].find(Boolean);
				same([owners, dropped, self], newPoolOwner(owners.map((id) => ({ id })), dropped, self), owners.length > 0 ? want : null);
			}
	settle();
});
