<script lang="ts">
	import { Button, ConfirmModal, Input, Kbd, Select, Text, type SelectOption } from '@dorsk/tsumikit';
	import Segments from './Segments.svelte';
	import PageHead from '#lib/components/molecules/PageHead.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { FILTERS, type Filter } from './coverage.logic';
	import type { BulkAction, TargetColumn } from './targets.logic';

	let {
		q = $bindable(),
		filter = $bindable(),
		view = $bindable(),
		owner = $bindable(null),
		searchEl = $bindable(null),
		owners = [],
		counts,
		checked,
		narrow,
		targets,
		busy,
		onnew,
		onbulk,
		onaddtarget,
		oncleartargets
	}: {
		q: string;
		filter: Filter;
		view: 'list' | 'matrix';
		/** The user whose entries are shown; null is everyone. */
		owner?: string | null;
		searchEl?: HTMLInputElement | null;
		/** Users with entries here; one alone needs no filter. */
		owners?: { id: string; name: string }[];
		counts: Record<Filter, number>;
		checked: number;
		/** A phone-sized screen: no matrix, no keyboard hint, filters scroll sideways. */
		narrow: boolean;
		/** Groups and machines a checked row can be given. */
		targets: TargetColumn[];
		busy: boolean;
		onnew: () => void;
		onbulk: (action: BulkAction) => Promise<void> | void;
		onaddtarget: (target: TargetColumn) => void;
		oncleartargets: () => Promise<boolean>;
	} = $props();

	const LABEL: Record<Filter, () => string> = {
		all: m.context_page_filter_all,
		enforced: m.context_page_filter_enforced,
		free: m.context_page_filter_free,
		prompt: m.context_page_filter_prompts,
		pending: m.context_page_filter_pending,
		disabled: m.context_page_filter_disabled
	};
	const filters = $derived(FILTERS.map((f) => ({ value: f, label: LABEL[f](), count: counts[f] })));
	const views = $derived([
		{ value: 'list', label: m.context_page_view_list() },
		{ value: 'matrix', label: m.context_page_view_matrix() }
	]);
	const targetOptions = $derived<SelectOption[]>([
		{ value: '', label: m.context_page_bulk_add_target() },
		...targets.map((t) => ({
			value: t.id,
			label: t.name,
			group: t.kind === 'machine' ? m.context_page_machines() : m.context_page_groups()
		}))
	]);
	let pick = $state('');
	let deleting = $state(false);
	let clearing = $state(false);
</script>

<PageHead title={m.context_page_title()} info={m.context_page_info()}>
	<div class="search">
		<Input
			icon="search"
			type="search"
			size="sm"
			grow
			bind:el={searchEl}
			bind:value={q}
			aria-label={m.context_page_search()}
			placeholder={m.context_page_search()}
			onkeydown={(e) => {
				if (e.key === 'Escape') (e.currentTarget as HTMLInputElement).blur();
			}}
		/>
		{#if !narrow}<Kbd keys="/" size="sm" />{/if}
	</div>
	<Segments scroll={narrow} options={filters} label={m.context_page_filter_label()} bind:value={() => filter, (v) => (filter = v as Filter)} />
	{#if owners.length > 1}
		<Select
			size="sm"
			width="auto"
			options={[{ value: '', label: m.context_page_owner_all() }, ...owners.map((o) => ({ value: o.id, label: o.name }))]}
			aria-label={m.context_page_owner_filter()}
			data-owner-filter
			bind:value={() => owner ?? '', (v) => (owner = v || null)}
		/>
	{/if}
	{#if checked}
		<div class="bulk" data-bulk>
			<Text size="sm" tone="muted">{m.context_page_selected({ count: checked })}</Text>
			{#if targets.length}
				<Select
					size="sm"
					width="auto"
					options={targetOptions}
					disabled={busy}
					aria-label={m.context_page_bulk_add_target()}
					bind:value={pick}
					onchange={() => {
						const t = targets.find((x) => x.id === pick);
						pick = '';
						if (t) onaddtarget(t);
					}}
				/>
			{/if}
			<Button size="sm" disabled={busy} onclick={() => (clearing = true)}>{m.context_page_bulk_clear_targets()}</Button>
			<Button size="sm" disabled={busy} onclick={() => onbulk('enforce')}>{m.context_page_bulk_enforce()}</Button>
			<Button size="sm" disabled={busy} onclick={() => onbulk('unenforce')}>{m.context_page_bulk_unenforce()}</Button>
			<Button size="sm" disabled={busy} onclick={() => onbulk('disable')}>{m.context_page_bulk_disable()}</Button>
			<Button size="sm" variant="ghost" hoverDanger disabled={busy} onclick={() => (deleting = true)}>{m.common_delete()}</Button>
			<Button size="sm" variant="ghost" onclick={() => onbulk('clear')}>{m.context_page_bulk_clear()}</Button>
		</div>
	{:else}
		{#if !narrow}
			<Segments options={views} label={m.context_page_view_label()} bind:value={() => view, (v) => (view = v as 'list' | 'matrix')} />
		{/if}
		<Button size="sm" variant="primary" onclick={onnew}>{m.context_page_new()}</Button>
	{/if}
</PageHead>

<ConfirmModal
	bind:open={deleting}
	tone="danger"
	title={m.context_page_bulk_delete_title({ count: checked })}
	message={m.context_page_delete_message()}
	confirmLabel={m.common_delete()}
	cancelLabel={m.common_cancel()}
	{busy}
	onconfirm={async () => {
		await onbulk('delete');
		deleting = false;
	}}
/>

<ConfirmModal
	bind:open={clearing}
	title={m.context_page_bulk_clear_targets_title({ count: checked })}
	message={m.context_page_bulk_clear_targets_message()}
	confirmLabel={m.context_page_bulk_clear_targets()}
	cancelLabel={m.common_cancel()}
	{busy}
	onconfirm={async () => {
		await oncleartargets();
		clearing = false;
	}}
/>

<style>
	.search {
		display: flex;
		align-items: center;
		gap: var(--sp-1);
		flex: 0 1 18rem;
		min-width: 10rem;
	}
	.bulk {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-1-5);
	}
</style>
