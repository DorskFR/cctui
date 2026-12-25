<script lang="ts">
	import { untrack } from 'svelte';
	import { Button, ConfirmModal, IconButton, Input, SegmentedControl, Switch, Text } from '@dorsk/tsumikit';
	import DetailTabs from './DetailTabs.svelte';
	import Pill from './Pill.svelte';
	import type { ContextItem } from '@bindings/ContextItem';
	import type { ContextItemSpec } from '@bindings/ContextItemSpec';
	import type { ContextMatch } from '@bindings/ContextMatch';
	import type { ContextRevision } from '@bindings/ContextRevision';
	import SaveBar from '#lib/components/molecules/SaveBar.svelte';
	import { useContextActions, useContextRevisions } from '#lib/queries/index.ts';
	import { errMessage } from '#lib/api.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { contextProblems, newContextItem, sameSpec, slugify, toSpec, type Problem } from './context.logic';
	import type { RailOwner, World } from './coverage.logic';
	import { setEnforced, type DetailTab, type TargetColumn } from './targets.logic';
	import TargetPills from './TargetPills.svelte';
	import ContentTab from './ContentTab.svelte';
	import AppliesToTab from './AppliesToTab.svelte';
	import RevisionsTab from './RevisionsTab.svelte';

	let {
		item,
		ownerName = null,
		world,
		isAdmin,
		groups,
		owners,
		labels,
		harnesses,
		showMachines,
		showLabels,
		isGroup,
		name,
		labelName,
		summary,
		tab = $bindable('content'),
		dirty = $bindable(false),
		onclose,
		onsaved,
		ondeleted
	}: {
		item: ContextItem | null;
		/** The other user the entry belongs to. */
		ownerName?: string | null;
		world: World;
		isAdmin: boolean;
		groups: TargetColumn[];
		owners: RailOwner[];
		labels: { id: string; name: string }[];
		harnesses: { id: string; label: string }[];
		showMachines: boolean;
		showLabels: boolean;
		isGroup: (id: string) => boolean;
		name: (id: string) => string;
		labelName: (id: string) => string;
		summary: (m: ContextMatch) => string;
		tab?: DetailTab;
		dirty?: boolean;
		onclose: () => void;
		onsaved: (item: ContextItem) => void;
		ondeleted: () => void;
	} = $props();

	const actions = useContextActions();
	const revisionsQ = useContextRevisions(() => item?.id ?? null);

	const fresh = (): ContextItemSpec => (item ? toSpec(item) : newContextItem('memory'));
	let draft = $state<ContextItemSpec>(untrack(fresh));
	let baseline = $state<ContextItemSpec>(untrack(fresh));
	$effect(() => {
		const next = fresh();
		untrack(() => {
			if (sameSpec(next, baseline)) return;
			if (sameSpec(draft, baseline)) draft = structuredClone(next);
			baseline = next;
		});
	});
	$effect(() => {
		dirty = !sameSpec(draft, baseline);
	});

	let busy = $state(false);
	let error = $state<string | null>(null);
	let confirming = $state(false);
	const problems = $derived(contextProblems(draft));
	const PROBLEM: Record<Problem, () => string> = {
		title: m.l2_context_problem_title_long,
		name: m.context_page_problem_name,
		abs_path: m.context_page_problem_path,
		body: m.context_page_problem_body,
		body_size: m.context_page_problem_size
	};

	async function run<T>(fn: () => Promise<T>): Promise<T | null> {
		busy = true;
		error = null;
		try {
			return await fn();
		} catch (e) {
			error = errMessage(e);
			return null;
		} finally {
			busy = false;
		}
	}
	async function save() {
		if (problems.length || busy) return;
		const spec = $state.snapshot(draft);
		const saved = await run(() => (item ? actions.update(item.id, spec) : actions.create(spec)));
		if (!saved) return;
		baseline = toSpec(saved);
		draft = toSpec(saved);
		onsaved(saved);
	}
	function enforce(on: boolean) {
		const next = setEnforced(draft, on);
		if (next.ok) draft = next.spec;
		else if (next.reason === 'body_size') error = m.context_page_enforce_too_long();
	}
	const KINDS = $derived([
		{ value: 'memory', label: m.context_page_kind_note() },
		{ value: 'prompt', label: m.context_page_kind_prompt() }
	]);
	function pickKind(kind: string) {
		if (kind === 'prompt') draft = { ...draft, kind, must_deliver: false };
		else if (draft.kind === 'prompt') draft.kind = kind;
	}
	function onTitle(v: string) {
		const suggested = draft.name === slugify(draft.title);
		draft.title = v;
		if (!item && (!draft.name || suggested)) draft.name = slugify(v);
	}
	const restore = (rev: ContextRevision) => run(() => actions.update(item!.id, rev.spec));
	const settle = (approve: boolean) =>
		run(() => (approve ? actions.approvePending(item!) : actions.rejectPending(item!)));

	const revCount = $derived((revisionsQ.data?.length || (item ? 1 : 0)) + (item?.pending ? 1 : 0));
	const tabs = $derived([
		{ id: 'content', label: m.context_page_tab_content() },
		{ id: 'applies', label: m.context_page_tab_applies() },
		...(item ? [{ id: 'revisions', label: m.context_page_tab_revisions(), count: revCount }] : [])
	]);
</script>

<aside class="det" aria-label={item?.name ?? m.context_page_new()} data-detail>
	<div class="dh">
		<div class="row">
			<span class="back"><Button size="sm" onclick={onclose}>{m.context_page_back()}</Button></span>
			{#if item}
				<h2 class="slug" title={item.name} data-detail-slug>{item.name}</h2>
				{#if ownerName}<span data-owner><Pill title={m.context_page_owner_of({ name: ownerName })}>{ownerName}</Pill></span>{/if}
			{:else}
				<Input size="sm" mono grow aria-label={m.context_page_slug()} placeholder={m.context_page_slug()} bind:value={draft.name} />
			{/if}
			<span class="close"><IconButton icon="x" box="sm" variant="ghost" label={m.common_close()} onclick={onclose} /></span>
		</div>
		<div class="row">
			{#if !item}
				<SegmentedControl
					size="sm"
					options={KINDS}
					label={m.context_page_kind_label()}
					bind:value={() => (draft.kind === 'prompt' ? 'prompt' : 'memory'), pickKind}
				/>
			{/if}
			{#if draft.kind === 'prompt'}
				{#if item}<Pill>{m.context_page_prompt_template()}</Pill>{/if}
			{:else}
				<Switch size="sm" labelVisible label={m.context_page_col_enforced()} bind:checked={() => draft.kind === 'rule', enforce} />
				{#if draft.kind === 'rule'}
					<IconButton
						icon="pin"
						box="sm"
						variant="ghost"
						filled={!!draft.must_deliver}
						pressed={!!draft.must_deliver}
						label={m.context_page_must_toggle()}
						data-must-toggle
						onclick={() => (draft.must_deliver = !draft.must_deliver)}
					/>
				{/if}
			{/if}
			<Switch size="sm" labelVisible label={m.context_page_enabled()} bind:checked={draft.enabled} />
			<span class="sp"></span>
			{#if item}
				<Button size="sm" variant="ghost" hoverDanger disabled={busy} onclick={() => (confirming = true)}>{m.common_delete()}</Button>
			{/if}
		</div>
		<input
			class="title"
			aria-label={m.context_page_field_title()}
			placeholder={m.l2_context_title_optional()}
			data-detail-title
			value={draft.title}
			oninput={(e) => onTitle(e.currentTarget.value)}
		/>
		<TargetPills match={draft.match} {isGroup} {name} {labelName} wrap />
	</div>
	<DetailTabs {tabs} label={m.context_page_tabs()} bind:value={() => tab, (v) => (tab = v as DetailTab)} />
	<div class="db" class:fill={tab !== 'applies'}>
		{#if tab === 'content'}
			<ContentTab bind:body={draft.body} kind={draft.kind} {item} {ownerName} />
		{:else if tab === 'applies'}
			<AppliesToTab
				bind:match={draft.match}
				kind={draft.kind}
				owner={item?.user_id ?? world.me ?? ''}
				{world}
				{isAdmin}
				{groups}
				{owners}
				{labels}
				{harnesses}
				{showMachines}
				{showLabels}
				{name}
			/>
		{:else if item}
			<RevisionsTab
				{item}
				revisions={revisionsQ.data ?? []}
				loading={revisionsQ.isLoading}
				{busy}
				{dirty}
				{summary}
				onrestore={restore}
				onsettle={settle}
			/>
		{/if}
	</div>
	{#if error || (dirty && problems.length)}
		<div class="err">
			<Text size="sm" tone="danger" data-detail-error>{error ?? problems.map((p) => PROBLEM[p]()).join(' ')}</Text>
		</div>
	{/if}
	<div class="save">
		<SaveBar {dirty} saving={busy} invalid={problems.length > 0} onsave={save} ondiscard={item ? () => (draft = structuredClone($state.snapshot(baseline))) : onclose} />
	</div>
</aside>

<ConfirmModal
	bind:open={confirming}
	tone="danger"
	title={m.context_page_delete_title({ slug: item?.name ?? '' })}
	message={m.context_page_delete_message()}
	confirmLabel={m.common_delete()}
	cancelLabel={m.common_cancel()}
	{busy}
	onconfirm={async () => {
		const done = await run(async () => (item ? (await actions.remove(item.id), true) : false));
		confirming = false;
		if (done) {
			toasts.ok(m.context_page_deleted({ slug: item?.name ?? '' }));
			ondeleted();
		}
	}}
/>

<style>
	.det {
		display: flex;
		flex-direction: column;
		min-width: 0;
		min-height: 0;
		background: var(--bg-elevated);
		border-radius: var(--r-md);
	}
	.dh {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1-5);
		padding: var(--sp-2) var(--sp-3) var(--sp-1);
		min-width: 0;
	}
	.row {
		display: flex;
		align-items: center;
		gap: var(--sp-3);
		min-width: 0;
	}
	.slug {
		flex: 1;
		min-width: 0;
		margin: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: var(--font-mono);
		font-size: var(--fs-md);
		font-weight: var(--fw-semibold);
	}
	.title {
		all: unset;
		box-sizing: border-box;
		width: 100%;
		margin-left: calc(-1 * var(--sp-1));
		padding: var(--sp-0-5) var(--sp-1);
		border-radius: var(--r-xs);
		box-shadow: inset 0 0 0 1px transparent;
		color: var(--text-muted);
		font-size: var(--fs-sm);
		text-overflow: ellipsis;
	}
	.title:hover {
		box-shadow: inset 0 0 0 1px var(--border);
	}
	.title:focus-visible {
		box-shadow: inset 0 0 0 1px var(--accent);
		color: var(--text);
	}
	.sp {
		flex: 1;
	}
	.back {
		display: none;
	}
	.db {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		flex: 1;
		min-height: 0;
		overflow: auto;
		padding: var(--sp-3);
	}
	.err,
	.save {
		padding: 0 var(--sp-3) var(--sp-2);
	}
	@media (max-width: 63.999rem) {
		.det {
			position: fixed;
			inset: 0;
			z-index: var(--z-drawer);
			border-radius: 0;
			padding-top: var(--safe-top);
			padding-bottom: var(--safe-bottom);
		}
		.back {
			display: inline-flex;
		}
		.close {
			display: none;
		}
	}
</style>
