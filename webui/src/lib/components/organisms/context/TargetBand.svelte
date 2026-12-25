<script lang="ts">
	import { Button, ConfirmModal, Input, Text } from '@dorsk/tsumikit';
	import Chip from './Chip.svelte';
	import Pill from './Pill.svelte';
	import type { ContextItem } from '@bindings/ContextItem';
	import { m } from '#lib/paraglide/messages.js';
	import { bodyBytes, formatSize, toggleIn } from './context.logic';
	import type { Machine } from './coverage.logic';
	import type { TargetKind } from './targets.logic';

	let {
		kind,
		name,
		members,
		candidates,
		applied,
		owner,
		online,
		inGroups,
		machineName,
		onrename,
		onmembers,
		ondelete
	}: {
		kind: TargetKind | 'usergroup';
		name: string;
		members: string[];
		/** Machines a user group may list. */
		candidates: readonly Machine[];
		applied: ContextItem[];
		/** "yours" or the owner's name, for a machine. */
		owner: string;
		online: boolean;
		inGroups: string[];
		machineName: (id: string) => string;
		onrename: (name: string) => Promise<boolean>;
		onmembers: (ids: string[]) => Promise<boolean>;
		ondelete: () => Promise<boolean>;
	} = $props();

	const enforced = $derived(applied.filter((i) => i.kind === 'rule').length);
	const size = $derived(formatSize(applied.reduce((s, i) => s + bodyBytes(i.body), 0)));
	const receives = $derived(m.context_page_band_receives({ count: applied.length, enforced, size }));

	let renaming = $state(false);
	let draft = $state('');
	let busy = $state(false);
	let confirming = $state(false);

	async function run(fn: () => Promise<boolean>) {
		busy = true;
		const ok = await fn();
		busy = false;
		return ok;
	}
	async function rename(value: string) {
		const next = value.trim();
		if (!next || next === name) return void (renaming = false);
		if (await run(() => onrename(next))) renaming = false;
	}
</script>

<div class="band" data-band>
	{#if renaming}
		<Input
			size="sm"
			width="14rem"
			autofocus
			bind:value={draft}
			aria-label={m.context_page_group_name()}
			disabled={busy}
			onenter={rename}
			onkeydown={(e) => {
				if (e.key === 'Escape') renaming = false;
			}}
		/>
	{:else}
		<strong class="nm" title={name}>{name}</strong>
	{/if}
	<span class="facts">
		{#if kind === 'machine'}
			{m.context_page_band_machine({ owner, state: online ? m.context_page_online() : m.context_page_offline() })} · {receives}
		{:else}
			{kind === 'usergroup' ? m.context_page_band_group({ count: members.length }) : m.context_page_band_builtin({ count: members.length })}
			· {receives}
		{/if}
	</span>
	<span class="sp"></span>
	{#if kind === 'machine'}
		{#if inGroups.length}
			<span class="chips" data-band-in>
				<span class="lead">
					<Text size="xs" tone="faint">{m.context_page_band_in()}</Text>
					<Pill kind="group" title={inGroups[0]}>{inGroups[0]}</Pill>
				</span>
				{#each inGroups.slice(1) as g (g)}<Pill kind="group" title={g}>{g}</Pill>{/each}
			</span>
		{/if}
	{:else if kind === 'usergroup'}
		<span class="chips">
			<Text size="xs" tone="faint">{m.context_page_band_members()}</Text>
			{#each candidates as mc (mc.id)}
				<Chip
					label={mc.name}
					pressed={members.includes(mc.id)}
					disabled={busy}
					onclick={() => run(() => onmembers(toggleIn(members, mc.id)))}
				/>
			{/each}
		</span>
		{#if !renaming}
			<Button size="sm" variant="ghost" onclick={() => ((draft = name), (renaming = true))}>{m.context_page_rename()}</Button>
		{/if}
		<Button size="sm" variant="ghost" hoverDanger disabled={busy} onclick={() => (confirming = true)}
			>{m.common_delete()}</Button
		>
	{:else}
		<span class="chips">
			{#each members as id (id)}<Pill kind="machine" title={machineName(id)}>{machineName(id)}</Pill>{/each}
		</span>
	{/if}
</div>

<ConfirmModal
	bind:open={confirming}
	tone="danger"
	title={m.context_page_group_delete_title({ name })}
	message={m.context_page_group_delete_message()}
	confirmLabel={m.common_delete()}
	cancelLabel={m.common_cancel()}
	{busy}
	onconfirm={async () => {
		if (await run(ondelete)) confirming = false;
	}}
/>

<style>
	.band {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-1-5) var(--sp-2);
		min-width: 0;
		padding: var(--sp-1-5) var(--sp-3);
		background: var(--bg-elevated-2);
		font-size: var(--fs-xs);
	}
	.nm {
		min-width: 0;
		max-width: 100%;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: var(--fs-sm);
	}
	.facts {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--text-muted);
	}
	.sp {
		flex: 1;
	}
	.lead {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		min-width: 0;
		max-width: 100%;
	}
	.chips {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-1);
		min-width: 0;
	}
</style>
