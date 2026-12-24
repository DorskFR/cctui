<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { pushState } from '$app/navigation';
	import { page } from '$app/state';
	import { ConfirmModal, Spinner, Text, maxWidth, media } from '@dorsk/tsumikit';
	import type { ContextItem } from '@bindings/ContextItem';
	import { useContextItems, useHarnesses } from '#lib/queries/index.ts';
	import { harnessTable } from '#lib/harnesses.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import {
		appliedTo,
		filterCounts,
		isBuiltin,
		membersOf,
		ownersOf,
		stepEntry,
		visibleItems,
		type Filter,
		type SortKey
	} from './coverage.logic';
	import type { BulkAction, DetailTab, TargetColumn } from './targets.logic';
	import { useContextWorld } from './world.svelte';
	import { useContextOps } from './contextOps.svelte';
	import ContextHeader from './ContextHeader.svelte';
	import ContextRail from './ContextRail.svelte';
	import TargetBand from './TargetBand.svelte';
	import ContextTable from './ContextTable.svelte';
	import ContextMatrix from './ContextMatrix.svelte';
	import ContextDetail from './ContextDetail.svelte';

	const NEW = '__new__';
	const w = useContextWorld();
	const itemsQ = useContextItems(
		() => true,
		() => w.isAdmin
	);
	useHarnesses();
	const ops = useContextOps();
	const narrow = media(maxWidth('lg'));

	let q = $state('');
	let filter = $state<Filter>('all');
	let view = $state<'list' | 'matrix'>('list');
	let sort = $state<SortKey>('enforced');
	let target = $state<string | null>(null);
	let owner = $state<string | null>(null);
	let selected = $state<string | null>(null);
	let tab = $state<DetailTab>('content');
	let dirty = $state(false);
	let checked = $state<Set<string>>(new Set());
	let leaving = $state<{ id: string | null; tab: DetailTab } | null>(null);
	let searchEl = $state<HTMLInputElement | null>(null);
	// True while the open entry owns a history entry that Back should pop.
	let pushed = false;

	const loaded = $derived(itemsQ.data ?? []);
	const itemOwners = $derived(ownersOf(loaded, w.meId, w.ownerName));
	const items = $derived(
		owner && itemOwners.some((o) => o.id === owner) ? loaded.filter((i) => i.user_id === owner) : loaded
	);
	const rows = $derived(visibleItems(items, { filter, q, target, sort }, w.world));
	const counts = $derived(filterCounts(items));
	const current = $derived(selected && selected !== NEW ? (loaded.find((i) => i.id === selected) ?? null) : null);
	const open = $derived(selected === NEW || current !== null);
	const matrix = $derived(view === 'matrix' && !narrow.matches);
	const harnesses = $derived(harnessTable().map((h) => ({ id: h.id, label: h.label })));
	const columns = $derived([...w.groupCols, ...w.machineCols]);
	const userGroup = $derived(w.world.groups.find((g) => g.id === target) ?? null);
	const targetMachine = $derived(w.world.machines.find((x) => x.id === target) ?? null);
	const checkedItems = $derived(items.filter((i) => checked.has(i.id)));

	onMount(() => {
		const review = page.url.searchParams.get('review');
		if (review) {
			selected = review;
			tab = 'revisions';
		}
	});

	const entryInHistory = $derived(!!(page.state as { contextEntry?: boolean }).contextEntry);
	$effect(() => {
		if (!entryInHistory) untrack(onHistoryBack);
	});

	function onHistoryBack() {
		if (!pushed) return;
		pushed = false;
		if (selected === null) return;
		if (dirty) {
			remember();
			leaving = { id: null, tab };
		} else show(null, 'content');
	}
	function remember() {
		pushState('', { contextEntry: true });
		pushed = true;
	}
	function show(id: string | null, next: DetailTab) {
		const wasOpen = selected !== null;
		selected = id;
		tab = id === NEW ? 'content' : next;
		dirty = false;
		if (id !== null && !wasOpen) remember();
		else if (id === null && pushed) {
			pushed = false;
			history.back();
		}
	}
	function request(id: string | null, next: DetailTab = tab) {
		if (id === selected) return;
		if (dirty) leaving = { id, tab: next };
		else show(id, next);
	}
	function pickTarget(id: string | null) {
		target = target === id && id !== null ? null : id;
	}
	function oncheck(ids: string[], on: boolean) {
		const next = new Set(checked);
		for (const id of ids) {
			if (on) next.add(id);
			else next.delete(id);
		}
		checked = next;
	}
	async function bulk(action: BulkAction) {
		if (action === 'clear') return void (checked = new Set());
		const picked = checkedItems;
		await ops.bulk(action, picked);
		if (action === 'delete') {
			if (picked.some((i) => i.id === selected)) show(null, 'content');
			checked = new Set();
		}
	}
	async function newGroup(name: string) {
		const made = await ops.createGroup(name);
		if (made) target = made.id;
		return made !== null;
	}

	function onkey(e: KeyboardEvent) {
		if (e.metaKey || e.ctrlKey || e.altKey || e.defaultPrevented) return;
		const el = e.target as HTMLElement | null;
		if (el?.closest('input, textarea, select, [contenteditable="true"], dialog')) return;
		if (e.key === '/') {
			e.preventDefault();
			searchEl?.focus();
		} else if (e.key === 'j' || e.key === 'k') {
			const id = stepEntry(rows, current?.id ?? null, e.key === 'j' ? 1 : -1);
			if (!id) return;
			request(id);
			void tick().then(() => document.querySelector('[data-context-table] tr.on')?.scrollIntoView({ block: 'nearest' }));
		} else if (e.key === 'Escape' && open) request(null);
	}
</script>

<svelte:window onkeydown={onkey} />

<div class="page" class:detail={open} class:norail={!w.spawn} data-journey="context">
	<ContextHeader
		bind:q
		bind:filter
		bind:view
		bind:owner
		bind:searchEl
		owners={itemOwners}
		{counts}
		checked={checked.size}
		narrow={narrow.matches}
		targets={columns.filter((c) => !isBuiltin(c.id))}
		busy={ops.busy}
		onnew={() => request(NEW, 'content')}
		onbulk={bulk}
		onaddtarget={(t: TargetColumn) => ops.addTarget(checkedItems, t)}
		oncleartargets={() => ops.clearTargets(checkedItems)}
	/>
	<div class="body">
		{#if w.spawn}
			<ContextRail
				total={items.length}
				{target}
				groups={w.groupCols}
				owners={w.owners}
				count={(id) => appliedTo(items, id, w.world).length}
				onpick={pickTarget}
				oncreate={newGroup}
				narrow={narrow.matches}
			/>
		{/if}
		<section class="mid" aria-label={m.context_page_entries()}>
			{#if target}
				{@const machineOwner = targetMachine?.owner}
				<TargetBand
					kind={userGroup ? 'usergroup' : targetMachine ? 'machine' : 'builtin'}
					name={w.name(target)}
					members={membersOf(target, w.world)}
					candidates={w.isAdmin ? w.world.machines : w.world.machines.filter((x) => x.owner === w.meId)}
					applied={appliedTo(items, target, w.world)}
					owner={machineOwner === w.meId ? m.context_page_yours() : w.ownerName(machineOwner ?? '')}
					online={!!targetMachine?.online}
					inGroups={w.groupCols.filter((g) => membersOf(g.id, w.world).includes(target ?? '')).map((g) => g.name)}
					machineName={w.name}
					onrename={(name) => (userGroup ? ops.saveGroup(userGroup, { name }) : Promise.resolve(false))}
					onmembers={(ids) => (userGroup ? ops.saveGroup(userGroup, { machine_ids: ids }) : Promise.resolve(false))}
					ondelete={async () => {
						const ok = userGroup ? await ops.deleteGroup(userGroup) : false;
						if (ok) target = null;
						return ok;
					}}
				/>
			{/if}
			{#if itemsQ.isLoading}
				<div class="msg"><Spinner /></div>
			{:else if itemsQ.error}
				<div class="msg"><Text tone="danger">{errMessage(itemsQ.error)}</Text></div>
			{:else if matrix}
				<ContextMatrix
					{rows}
					{columns}
					world={w.world}
					selected={current?.id ?? null}
					{target}
					name={w.name}
					onopen={(id) => request(id)}
					onpick={pickTarget}
					ontoggle={ops.toggleCell}
				/>
			{:else}
				<ContextTable
					{rows}
					bind:sort
					selected={current?.id ?? null}
					{checked}
					{target}
					world={w.world}
					compact={open}
					isGroup={w.isGroup}
					name={w.name}
					labelName={w.labelName}
					owner={w.foreignOwner}
					nameOn={w.nameOn}
					onopen={(id) => request(id)}
					{oncheck}
					onenforce={(item: ContextItem, on: boolean) => ops.enforced(item, on)}
				/>
			{/if}
		</section>
		{#if open}
			{#key selected}
				<ContextDetail
					item={current}
					ownerName={w.foreignOwner(current)}
					world={w.world}
					isAdmin={w.isAdmin}
					groups={w.groupCols}
					owners={w.owners}
					labels={w.labels}
					{harnesses}
					showMachines={w.spawn}
					showLabels={hasFeature('organising')}
					isGroup={w.isGroup}
					name={w.nameOn(current)}
					labelName={w.labelName}
					summary={w.summary}
					bind:tab
					bind:dirty
					onclose={() => request(null)}
					onsaved={(item) => {
						if (selected === NEW) show(item.id, 'content');
					}}
					ondeleted={() => show(null, 'content')}
				/>
			{/key}
		{/if}
	</div>
</div>

<ConfirmModal
	open={leaving !== null}
	tone="danger"
	title={m.account_page_unsaved_title()}
	message={m.account_page_unsaved_message()}
	confirmLabel={m.account_page_unsaved_leave()}
	cancelLabel={m.account_page_unsaved_stay()}
	onconfirm={() => {
		const to = leaving;
		leaving = null;
		if (to) show(to.id, to.tab);
	}}
	oncancel={() => (leaving = null)}
/>

<style>
	.page {
		flex: 1;
		min-height: 0;
		display: flex;
		flex-direction: column;
		padding: var(--sp-2) var(--sp-3);
	}
	.body {
		flex: 1;
		min-height: 0;
		display: grid;
		grid-template-columns: 13.5rem minmax(0, 1fr);
		grid-template-rows: minmax(0, 1fr);
		gap: var(--sp-2);
	}
	.detail .body {
		grid-template-columns: 13.5rem minmax(0, 1fr) minmax(24rem, 42%);
	}
	.norail .body {
		grid-template-columns: minmax(0, 1fr);
	}
	.norail.detail .body {
		grid-template-columns: minmax(0, 1fr) minmax(24rem, 42%);
	}
	.mid {
		display: flex;
		flex-direction: column;
		min-width: 0;
		min-height: 0;
		overflow: hidden;
		border-radius: var(--r-md);
	}
	.msg {
		display: grid;
		place-items: center;
		padding: var(--sp-6);
	}
	@media (max-width: 63.999rem) {
		.page {
			padding: var(--sp-2);
		}
		.body,
		.detail .body,
		.norail .body,
		.norail.detail .body {
			grid-template-columns: minmax(0, 1fr);
			grid-template-rows: auto minmax(0, 1fr);
		}
		.norail .body {
			grid-template-rows: minmax(0, 1fr);
		}
	}
</style>
