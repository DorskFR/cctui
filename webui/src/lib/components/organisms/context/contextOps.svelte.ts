import { useQueryClient } from '@tanstack/svelte-query';
import type { ContextItem } from '@bindings/ContextItem';
import type { MachineGroup } from '@bindings/MachineGroup';
import { endpoints, qk, useContextActions, useMachineGroupActions, writableSpec } from '#lib/queries/index.ts';
import { errMessage } from '#lib/api.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { m } from '#lib/paraglide/messages.js';
import { bulkRequest, bulkResult, toSpec, type BulkOp } from './context.logic';
import { isBuiltin } from './coverage.logic';
import { setEnforced, toggleTarget, type BulkAction, type TargetColumn } from './targets.logic';

export function useContextOps() {
	const qc = useQueryClient();
	const actions = useContextActions();
	const groups = useMachineGroupActions();
	let busy = $state(false);

	async function attempt(fn: () => Promise<unknown>): Promise<boolean> {
		try {
			await fn();
			return true;
		} catch (e) {
			toasts.error(errMessage(e));
			return false;
		}
	}

	function enforced(item: ContextItem, on: boolean) {
		const next = setEnforced(toSpec(item), on);
		if (!next.ok) {
			if (next.reason === 'body_size') toasts.error(m.context_page_enforce_too_long());
			return Promise.resolve(false);
		}
		return attempt(() => actions.update(item.id, next.spec));
	}

	function toggleCell(item: ContextItem, col: TargetColumn) {
		if (isBuiltin(col.id)) return Promise.resolve(false);
		const spec = { ...toSpec(item), match: toggleTarget(item.match, col.id, col.kind) };
		return attempt(() => actions.update(item.id, spec));
	}

	async function bulk(action: Exclude<BulkAction, 'clear'>, picked: ContextItem[]) {
		busy = true;
		const failed: string[] = [];
		for (const item of picked) {
			try {
				if (action === 'delete') {
					await endpoints.deleteContextItem(item.id);
					continue;
				}
				let spec = toSpec(item);
				if (action === 'disable') spec = { ...spec, enabled: false };
				else {
					if (item.kind === 'prompt') continue;
					const next = setEnforced(spec, action === 'enforce');
					if (!next.ok) throw new Error(m.context_page_enforce_too_long());
					spec = next.spec;
				}
				await endpoints.updateContextItem(item.id, { spec: writableSpec(spec) });
			} catch (e) {
				failed.push(`${item.name}: ${errMessage(e)}`);
			}
		}
		await qc.invalidateQueries({ queryKey: qk.context });
		busy = false;
		report(picked.length - failed.length, failed);
		return failed.length === 0;
	}

	async function edit(picked: ContextItem[], change: BulkOp) {
		busy = true;
		const ok = await attempt(async () => {
			const out = bulkResult(await actions.bulk(bulkRequest(picked.map((i) => i.id), change)));
			const name = (id: string) => picked.find((i) => i.id === id)?.name ?? id.slice(0, 8);
			report(out.updated, out.failed.map((f) => `${name(f.id)}: ${f.error}`));
		});
		busy = false;
		return ok;
	}

	const addTarget = (picked: ContextItem[], target: TargetColumn) =>
		edit(picked, { op: 'add', key: target.kind === 'group' ? 'groups' : 'machines', values: [target.id] });
	const clearTargets = (picked: ContextItem[]) => edit(picked, { op: 'clear_machines' });

	function report(updated: number, failed: string[]) {
		if (failed.length) toasts.error(m.context_page_bulk_failed({ updated, failed: failed.length, detail: failed.join('; ') }));
		else toasts.ok(m.context_page_bulk_done({ count: updated }));
	}

	const createGroup = async (name: string): Promise<MachineGroup | null> => {
		let made: MachineGroup | null = null;
		await attempt(async () => (made = await groups.create({ name, machine_ids: [] })));
		return made;
	};
	const saveGroup = (g: MachineGroup, patch: { name?: string; machine_ids?: string[] }) =>
		attempt(() => groups.update(g.id, { name: patch.name ?? g.name, machine_ids: patch.machine_ids ?? g.machine_ids }));
	const deleteGroup = (g: MachineGroup) => attempt(() => groups.remove(g.id));

	return {
		get busy() {
			return busy;
		},
		enforced,
		toggleCell,
		bulk,
		addTarget,
		clearTargets,
		createGroup,
		saveGroup,
		deleteGroup
	};
}
