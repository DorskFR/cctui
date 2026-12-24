import type { ContextMatch } from '@bindings/ContextMatch';
import {
	useAllMachines,
	useLabels,
	useMachineGroups,
	useMachineResources,
	useMe,
	useUsers
} from '#lib/queries/index.ts';
import { hasFeature } from '#lib/features.svelte.ts';
import { m } from '#lib/paraglide/messages.js';
import { machinesByOwner, matchSummary } from './context.logic';
import { ALL, MINE, type Machine, type RailOwner, type World } from './coverage.logic';
import type { TargetColumn } from './targets.logic';

export function useContextWorld() {
	const me = useMe();
	const meId = $derived(me.data?.user_id ?? null);
	const isAdmin = $derived(me.data?.role === 'admin');
	const spawn = $derived(hasFeature('machine_spawn'));
	const resourcesQ = useMachineResources(() => true);
	const allQ = useAllMachines(() => isAdmin);
	const usersQ = useUsers(() => isAdmin);
	const groupsQ = useMachineGroups(() => spawn);
	const labelsQ = useLabels();

	const machines = $derived.by<Machine[]>(() => {
		const live = new Map((resourcesQ.data ?? []).map((r) => [r.machine_id, r.liveness === 'online' || r.connected]));
		if (!me.data) return [];
		if (isAdmin)
			return (allQ.data ?? []).map((r) => ({
				id: r.id,
				owner: r.user_id,
				name: r.display_name ?? r.name,
				online: live.get(r.id) ?? r.liveness === 'online'
			}));
		return (resourcesQ.data ?? []).map((r) => ({
			id: r.machine_id,
			owner: meId ?? '',
			name: r.display_name ?? r.name,
			online: r.liveness === 'online' || r.connected
		}));
	});
	const groups = $derived(groupsQ.data ?? []);
	const labels = $derived(labelsQ.data?.labels ?? []);
	const world = $derived<World>({ me: meId, machines, groups });

	const ownerName = (id: string) => usersQ.data?.find((u) => u.id === id)?.name ?? id.slice(0, 8);
	const owners = $derived<RailOwner[]>(
		machinesByOwner(machines, meId, ownerName).map((b) => ({
			owner: b.owner,
			label: b.mine ? m.context_page_my_machines() : m.context_page_users_machines({ name: ownerName(b.owner) }),
			machines: b.machines
		}))
	);
	const groupCols = $derived<TargetColumn[]>([
		{ id: MINE, name: m.context_page_my_machines(), kind: 'builtin' },
		...(isAdmin ? [{ id: ALL, name: m.context_page_all_machines(), kind: 'builtin' as const }] : []),
		...groups.map((g) => ({ id: g.id, name: g.name, kind: 'group' as const }))
	]);
	const machineCols = $derived<TargetColumn[]>(
		owners.flatMap((o) =>
			o.machines.map((mc) => ({
				id: mc.id,
				name: o.owner === meId ? mc.name : `${mc.name} · ${ownerName(o.owner)}`,
				kind: 'machine' as const
			}))
		)
	);

	const name = (id: string): string =>
		groupCols.find((c) => c.id === id)?.name ?? machines.find((x) => x.id === id)?.name ?? id.slice(0, 8);
	/** The name of another user who owns the entry. */
	const foreignOwner = (item: { user_id: string } | null) =>
		item && meId && item.user_id !== meId ? ownerName(item.user_id) : null;
	/** `name` as it reads on one entry: "my machines" are its owner's. */
	const nameOn = (item: { user_id: string } | null) => (id: string) => {
		const owner = id === MINE ? foreignOwner(item) : null;
		return owner ? m.context_page_users_machines({ name: owner }) : name(id);
	};
	const labelName = (id: string) => labels.find((l) => l.id === id)?.name ?? id.slice(0, 8);
	const isGroup = (id: string) => groupCols.some((c) => c.id === id);
	const words = () => ({
		mine: m.context_page_reach_mine(),
		allUsers: m.context_page_reach_all(),
		dispatches: m.context_page_only_dispatch()
	});
	const summary = (match: ContextMatch) => matchSummary(match, words(), { machine: name, group: name, label: labelName });

	return {
		get meId() {
			return meId;
		},
		get isAdmin() {
			return isAdmin;
		},
		get world() {
			return world;
		},
		get owners() {
			return owners;
		},
		get groupCols() {
			return groupCols;
		},
		get machineCols() {
			return machineCols;
		},
		get labels() {
			return labels;
		},
		get spawn() {
			return spawn;
		},
		ownerName,
		foreignOwner,
		nameOn,
		name,
		labelName,
		isGroup,
		summary
	};
}
