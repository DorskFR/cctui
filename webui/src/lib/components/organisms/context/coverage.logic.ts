import type { ContextItem } from '@bindings/ContextItem';
import type { ContextMatch } from '@bindings/ContextMatch';
import type { MachineGroup } from '@bindings/MachineGroup';
import { bodyBytes, reachOf } from './context.logic';

export const MINE = '@mine';
export const ALL = '@all';
export const isBuiltin = (id: string) => id === MINE || id === ALL;

export type Machine = { id: string; owner: string; name: string; online: boolean };
export type RailOwner = { owner: string; label: string; machines: Machine[] };
export type World = { me: string | null; machines: readonly Machine[]; groups: readonly MachineGroup[] };
export type Cover = { how: 'direct' | 'group'; via: string };
export type Coverable = Pick<ContextItem, 'user_id' | 'match' | 'kind'>;

/** What an item names as its targets; both lists empty means the built-in one for its reach. */
export function targetsOf(match: ContextMatch): string[] {
	const groups = match.groups ?? [];
	if (!groups.length && !match.machines.length) return [reachOf(match) === 'all_users' ? ALL : MINE];
	return [...groups, ...match.machines];
}

export function membersOf(target: string, world: World): string[] {
	if (target === ALL) return world.machines.map((m) => m.id);
	if (target === MINE) return world.machines.filter((m) => m.owner === world.me).map((m) => m.id);
	return world.groups.find((g) => g.id === target)?.machine_ids ?? [];
}

export function coverMachine(item: Coverable, machineId: string, world: World): Cover | null {
	const machine = world.machines.find((m) => m.id === machineId);
	if (!machine) return null;
	const match = item.match;
	// "All users" shares an enforced entry only; a note is offered to its owner alone.
	const shared = item.kind === 'rule' && reachOf(match) === 'all_users';
	if (machine.owner !== item.user_id && !shared) return null;
	const groups = match.groups ?? [];
	if (!groups.length && !match.machines.length)
		return { how: 'group', via: reachOf(match) === 'all_users' ? ALL : MINE };
	if (match.machines.includes(machineId)) return { how: 'direct', via: machineId };
	for (const g of groups) {
		const known = world.groups.find((x) => x.id === g);
		const members = known ? known.machine_ids : (match.group_machines ?? []);
		if (members.includes(machineId)) return { how: 'group', via: g };
	}
	return null;
}

/** A group counts as covered when the item names it, or reaches every one of its members. */
export function coverTarget(item: Coverable, target: string, world: World): Cover | null {
	const theirs = target === MINE && item.user_id !== world.me;
	if (!theirs && targetsOf(item.match).includes(target)) return { how: 'direct', via: target };
	const isGroup = isBuiltin(target) || world.groups.some((g) => g.id === target);
	if (!isGroup) return coverMachine(item, target, world);
	const members = membersOf(target, world);
	if (!members.length) return null;
	const covers = members.map((m) => coverMachine(item, m, world));
	return covers.every(Boolean) ? { how: 'group', via: (covers[0] as Cover).via } : null;
}

export const delivered = (i: Pick<ContextItem, 'enabled' | 'kind'>) => i.enabled && i.kind !== 'prompt';

export function appliedTo<T extends Coverable & Pick<ContextItem, 'enabled'>>(
	items: readonly T[],
	target: string,
	world: World
): T[] {
	return items.filter((i) => delivered(i) && coverTarget(i, target, world));
}

/** Who owns the entries, in name order; the page only speaks of owners when there are several. */
export function ownersOf(
	items: readonly Pick<ContextItem, 'user_id'>[],
	me: string | null,
	name: (id: string) => string
): { id: string; name: string }[] {
	return [...new Set(items.map((i) => i.user_id))]
		.map((id) => ({ id, name: name(id) }))
		.sort((a, b) => Number(b.id === me) - Number(a.id === me) || a.name.localeCompare(b.name));
}

export const reachedMachines = (item: Coverable, world: World) =>
	world.machines.filter((m) => coverMachine(item, m.id, world));

export const FILTERS = ['all', 'enforced', 'free', 'prompt', 'pending', 'disabled'] as const;
export type Filter = (typeof FILTERS)[number];
type Filterable = Pick<ContextItem, 'kind' | 'enabled' | 'pending'>;

export function passes(filter: Filter, i: Filterable): boolean {
	switch (filter) {
		case 'enforced':
			return i.kind === 'rule';
		case 'free':
			return i.kind === 'memory';
		case 'prompt':
			return i.kind === 'prompt';
		case 'pending':
			return !!i.pending;
		case 'disabled':
			return !i.enabled;
		default:
			return true;
	}
}

export const filterCounts = (items: readonly Filterable[]): Record<Filter, number> =>
	Object.fromEntries(FILTERS.map((f) => [f, items.filter((i) => passes(f, i)).length])) as Record<Filter, number>;

export function matchesQuery(q: string, i: Pick<ContextItem, 'name' | 'title' | 'body'>): boolean {
	const needle = q.trim().toLowerCase();
	if (!needle) return true;
	return `${i.name}\n${i.title}\n${i.body}`.toLowerCase().includes(needle);
}

export const SORTS = ['enforced', 'slug', 'version', 'size', 'updated'] as const;
export type SortKey = (typeof SORTS)[number];
type Sortable = Pick<ContextItem, 'kind' | 'name' | 'version' | 'body' | 'updated_at'>;

const bySlug = (a: Sortable, b: Sortable) => a.name.localeCompare(b.name);
const COMPARE: Record<SortKey, (a: Sortable, b: Sortable) => number> = {
	enforced: (a, b) => Number(b.kind === 'rule') - Number(a.kind === 'rule') || bySlug(a, b),
	slug: bySlug,
	version: (a, b) => b.version - a.version || bySlug(a, b),
	size: (a, b) => bodyBytes(b.body) - bodyBytes(a.body) || bySlug(a, b),
	updated: (a, b) => b.updated_at.localeCompare(a.updated_at) || bySlug(a, b)
};

export const sortItems = <T extends Sortable>(items: readonly T[], key: SortKey): T[] =>
	[...items].sort(COMPARE[key]);

export type View = { filter: Filter; q: string; target: string | null; sort: SortKey };

export function visibleItems(items: readonly ContextItem[], view: View, world: World): ContextItem[] {
	const shown = items.filter(
		(i) =>
			passes(view.filter, i) &&
			matchesQuery(view.q, i) &&
			(!view.target || coverTarget(i, view.target, world) !== null)
	);
	return sortItems(shown, view.sort);
}

export function stepEntry(rows: readonly { id: string }[], current: string | null, step: 1 | -1): string | null {
	if (!rows.length) return null;
	const at = rows.findIndex((r) => r.id === current);
	if (at < 0) return rows[step > 0 ? 0 : rows.length - 1].id;
	return rows[at + step]?.id ?? null;
}
