<script lang="ts">
	import type { ApiKeyRow } from '@bindings/ApiKeyRow';
	import type { ClientKeySpec } from '@bindings/ClientKeySpec';
	import {
		Button,
		Checkbox,
		type Column,
		ConfirmModal,
		DataTable,
		Icon,
		IconButton,
		Text,
		Timestamp
	} from '@dorsk/tsumikit';
	import MachineBadge from '#lib/components/molecules/MachineBadge.svelte';
	import { useMe, useUserActions, useUserKeys } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { getLocale } from '#lib/paraglide/runtime.js';
	import ClientKeyModal from './ClientKeyModal.svelte';
	import { toolWords } from './client-tools.ts';
	import ClientKeyPurgeModal from './ClientKeyPurgeModal.svelte';
	import { purgeAfter } from './client-purge.ts';
	import KeyScopesModal from './KeyScopesModal.svelte';
	import { keyIcon, lacking, scopeCells, splitRevoked, visibleRows } from './access.logic';

	let {
		userId,
		ceiling,
		mintable,
		mintHelp,
		canMint,
		canManage,
		canRevoke = canManage,
		onsecret
	}: {
		userId: string;
		ceiling: ReadonlySet<string>;
		/** What a key minted from this sign-in can carry. */
		mintable: ReadonlySet<string>;
		mintHelp?: string;
		canMint: boolean;
		/** Edit a key's scopes: admin only. */
		canManage: boolean;
		/** Revoke a key: also a person's own ones. */
		canRevoke?: boolean;
		onsecret: (title: string, value: string) => void;
	} = $props();

	const keys = useUserKeys(() => userId);
	const me = useMe();
	const actions = useUserActions();
	const guard = (p: Promise<unknown>) => p.catch((e: unknown) => toasts.error(errMessage(e)));

	let showRevoked = $state(false);
	let mintOpen = $state(false);
	let clientOpen = $state(false);
	let editKey = $state<ApiKeyRow | null>(null);
	let purgeKey = $state<ApiKeyRow | null>(null);
	let revokeTarget = $state<ApiKeyRow | null>(null);
	let selecting = $state(false);
	let selected = $state<string[]>([]);
	let bulkTarget = $state<ApiKeyRow[] | null>(null);

	const all = $derived(keys.data ?? []);
	const groups = $derived(splitRevoked(all));
	const rows = $derived(selecting ? groups.active : visibleRows(all, showRevoked));
	const picked = $derived(rows.filter((k) => selected.includes(k.id)));
	const keyName = (k: ApiKeyRow) => k.label ?? k.key_preview ?? k.id;
	const day = (iso: string) => new Date(iso).toLocaleDateString(getLocale(), { dateStyle: 'long' });
	const isCurrent = (k: ApiKeyRow) => !!k.key_preview && k.key_preview === me.data?.token_preview;

	const columns: Column<ApiKeyRow>[] = [
		{ key: 'label', label: m.access_col_key(), role: 'title' },
		{ key: 'preview', label: m.access_col_preview(), width: '9rem', nowrap: true, role: 'detail', hideBelow: 'md' },
		{ key: 'scopes', label: m.access_col_scopes(), width: '15rem', role: 'meta' },
		{ key: 'created', label: m.users_col_created(), width: '7rem', nowrap: true, role: 'meta', hideBelow: 'sm' },
		{ key: 'used', label: m.users_col_last_used(), width: '7rem', nowrap: true, role: 'meta' },
		{ key: 'actions', label: '', width: '5rem', nowrap: true, align: 'right', role: 'actions' }
	];

	function toggle(id: string) {
		selected = selected.includes(id) ? selected.filter((s) => s !== id) : [...selected, id];
	}
	function endSelection() {
		selecting = false;
		selected = [];
	}
	function mint(label: string | null, scopes: string[]) {
		guard(
			actions
				.mintKey(userId, label, scopes)
				.then((r) =>
					onsecret(m.users_key_secret_title({ label: label ?? m.users_unlabeled_plain() }), r.key)
				)
		);
	}
	function mintClient(label: string, client: ClientKeySpec, expires: Date) {
		guard(
			actions
				.mintClientKey(userId, label, client, expires)
				.then((r) => onsecret(m.users_key_secret_title({ label }), r.key))
		);
	}
	function saveScopes(key: ApiKeyRow, scopes: string[]) {
		guard(actions.setKeyScopes(userId, key.id, scopes).then(() => toasts.ok(m.users_key_scopes_updated())));
	}
	function revoke(key: ApiKeyRow) {
		guard(actions.revokeKey(userId, key.id).then(() => toasts.ok(m.users_key_revoked())));
		revokeTarget = null;
	}
	async function revokeMany(targets: ApiKeyRow[]) {
		bulkTarget = null;
		const byId = new Map(targets.map((k) => [k.id, k]));
		try {
			const { outcomes } = await actions.revokeKeys(
				userId,
				targets.map((k) => k.id)
			);
			const failed = outcomes.filter((o) => !o.revoked);
			const done = outcomes.length - failed.length;
			if (done) toasts.ok(m.l4_keys_revoked({ count: done }));
			if (failed.length) {
				const details = failed
					.map((o) => {
						const k = byId.get(o.id);
						return `${k ? keyName(k) : o.id}: ${o.error ?? ''}`;
					})
					.join('; ');
				toasts.error(m.l4_keys_not_revoked({ failed: failed.length, total: outcomes.length, details }));
				selected = failed.map((o) => o.id);
			} else {
				endSelection();
			}
		} catch (e) {
			toasts.error(errMessage(e));
		}
	}
</script>

{#snippet colLabel(k: ApiKeyRow)}
	<span class="lead">
		{#if selecting}
			<span class="pick" data-part="pick">
				<Checkbox
					label={m.l4_select_key({ key: keyName(k) })}
					labelHidden
					size="sm"
					checked={selected.includes(k.id)}
					onchange={() => toggle(k.id)}
				/>
			</span>
		{/if}
		<span class="glyph" title={k.kind}><Icon name={keyIcon(k.kind)} size={15} /></span>
		{#if k.kind === 'machine'}
			<span class="badge" title={k.label ?? k.id}>
				<MachineBadge name={k.label ?? k.id} id={k.id} hue={null} />
			</span>
		{:else}
			{@const name = k.label ?? m.users_unlabeled()}
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<span class="nm" data-part="key-label" title={name} tabindex="0">{name}</span>
		{/if}
	</span>
	{#if k.kind === 'client'}{@render binding(k)}{/if}
{/snippet}
{#snippet colPreview(k: ApiKeyRow)}
	<span class="mono faint">{k.key_preview ?? '••••'}</span>
{/snippet}
{#snippet colScopes(k: ApiKeyRow)}
	{#if k.kind !== 'client'}{@render scopeList(k)}{/if}
{/snippet}
{#snippet binding(k: ApiKeyRow)}
	<span class="bound" data-part="client-key">
		{#if k.client}
			<Text size="xs" tone="muted"
				>{m.client_key_bound({ profile: k.client.profile_name, machine: k.client.machine_name })}</Text
			>
			<Text size="xs" tone="muted" variant="code">{k.client.working_dir}</Text>
			{#if k.client.allowed_tools?.length}
				<Text size="xs" tone="muted" title={k.client.allowed_tools.join('\n')}
					>{m.client_tools_says({ tools: k.client.allowed_tools.map(toolWords).join(', ') })}</Text
				>
			{/if}
		{/if}
		{#if !k.revoked_at && !k.client?.usable}
			<Text size="xs" tone="warn">{m.client_key_unusable()}</Text>
		{:else if k.expires_at}
			<Text size="xs" tone="muted">{m.client_key_ends({ date: day(k.expires_at) })}</Text>
		{/if}
		{#if k.client && !k.revoked_at && !selecting}
			{@const after = k.client.delete_after_hours}
			<Button variant="link" size="sm" style="font-size: var(--fs-xs); align-self: flex-start" data-journey="client-key-purge" onclick={() => (purgeKey = k)}>
				{after === undefined
					? m.client_purge_line_never()
					: k.client.delete_confirmed
						? m.client_purge_line_on({ after: purgeAfter(after) })
						: m.client_purge_line_waits({ after: purgeAfter(after) })}
			</Button>
		{/if}
	</span>
{/snippet}
{#snippet scopeList(k: ApiKeyRow)}
	{@const gaps = k.revoked_at ? [] : lacking(k.scopes, ceiling)}
	<span class="scopes">
		{#each scopeCells(k.scopes) as s (s.name)}
			{@const lacks = gaps.includes(s.name)}
			<span
				class:missing={!s.granted}
				class:lacks
				data-scope={s.name}
				data-lacks={lacks || undefined}
				title={lacks ? m.access_scope_key_lacks({ scope: s.name }) : undefined}>{s.name}</span
			>
		{/each}
	</span>
{/snippet}
{#snippet colCreated(k: ApiKeyRow)}
	<Timestamp value={k.created_at} mode="short-iso" mono size="xs" tone="faint" />
{/snippet}
{#snippet colUsed(k: ApiKeyRow)}
	{#if k.last_used_at}
		<Timestamp value={k.last_used_at} mode="relative" size="xs" tone="faint" />
	{:else}
		<Text size="xs" tone="faint">{m.users_never_used()}</Text>
	{/if}
{/snippet}
{#snippet colActions(k: ApiKeyRow)}
	{#if (canManage || canRevoke) && !k.revoked_at}
		<span class="row-actions">
			{#if canManage && k.kind !== 'client'}
				<IconButton
					inline
					icon="edit"
					size={14}
					label={m.access_edit_scopes()}
					title={m.access_edit_scopes()}
					onclick={() => (editKey = k)}
				/>
			{/if}
			{#if canRevoke}
				<IconButton
					inline
					hoverDanger
					icon="trash"
					size={14}
					label={m.users_revoke_key()}
					title={m.users_revoke_key()}
					onclick={() => (revokeTarget = k)}
				/>
			{/if}
		</span>
	{/if}
{/snippet}

<section class="tbl">
	{#if selecting}
		<div class="selbar" role="group" aria-label={m.l4_selection_bar()} data-part="selection-bar">
			<Checkbox
				label={m.l4_select_all_keys()}
				labelHidden
				size="sm"
				checked={rows.length > 0 && picked.length === rows.length}
				indeterminate={picked.length > 0 && picked.length < rows.length}
				onchange={(e) => (selected = e.currentTarget.checked ? rows.map((k) => k.id) : [])}
			/>
			<Text size="sm" aria-live="polite">{m.l4_selected_count({ count: picked.length })}</Text>
			<div class="spacer"></div>
			<Button
				variant="danger"
				size="sm"
				data-journey="revoke-selected"
				disabled={picked.length === 0}
				onclick={() => (bulkTarget = picked)}>{m.l4_revoke_selected({ count: picked.length })}</Button
			>
			<Button size="sm" variant="ghost" onclick={endSelection}>{m.l4_done()}</Button>
		</div>
	{:else}
		<div class="bar">
			<Text size="xs" tone="faint"
				>{m.access_counts({ active: groups.active.length, revoked: groups.revoked.length })}</Text
			>
			<div class="spacer"></div>
			{#if groups.revoked.length}
				<Button variant="link" size="sm" onclick={() => (showRevoked = !showRevoked)}>
					{showRevoked ? m.access_hide_revoked() : m.access_show_revoked()}
				</Button>
			{/if}
			{#if canRevoke && groups.active.length}
				<Button size="sm" data-journey="select-keys" onclick={() => (selecting = true)}
					>{m.l4_select_keys()}</Button
				>
			{/if}
			{#if canMint && userId === me.data?.user_id && hasFeature('profiles')}
				<Button size="sm" data-journey="mint-client-key" onclick={() => (clientOpen = true)}
					>{m.client_key_new()}</Button
				>
			{/if}
			{#if canMint}
				<Button variant="primary" size="sm" data-journey="mint-key" onclick={() => (mintOpen = true)}
					>{m.users_mint_key()}</Button
				>
			{/if}
		</div>
	{/if}
	<DataTable
		{columns}
		{rows}
		rowKey={(k) => k.id}
		onrowclick={selecting ? (k) => toggle(k.id) : undefined}
		responsive="stack"
		style="border: 0; border-radius: 0"
		loading={keys.isLoading}
		loadingLabel={m.common_loading()}
		empty={m.access_keys_empty()}
		rowClass={(k) => (k.revoked_at ? 'row-dim' : undefined)}
		layout="fixed"
		cellSnippets={{
			label: colLabel,
			preview: colPreview,
			scopes: colScopes,
			created: colCreated,
			used: colUsed,
			actions: colActions
		}}
	/>
</section>

{#if mintOpen}
	<KeyScopesModal
		title={m.access_mint_key_title()}
		withLabel
		ceiling={mintable}
		help={mintHelp}
		saveLabel={m.users_mint_key()}
		onsave={mint}
		onclose={() => (mintOpen = false)}
	/>
{/if}

{#if clientOpen}
	<ClientKeyModal {userId} onsave={mintClient} onclose={() => (clientOpen = false)} />
{/if}

{#if purgeKey}
	<ClientKeyPurgeModal {userId} key={purgeKey} canManage={canRevoke} onclose={() => (purgeKey = null)} />
{/if}

{#if editKey}
	{@const k = editKey}
	<KeyScopesModal
		title={m.access_edit_scopes()}
		scopes={k.scopes}
		{ceiling}
		onsave={(_l, scopes) => saveScopes(k, scopes)}
		onclose={() => (editKey = null)}
	/>
{/if}

{#if bulkTarget}
	{@const picked = bulkTarget}
	<ConfirmModal
		open
		tone="danger"
		title={m.l4_confirm_title({ count: picked.length })}
		confirmLabel={m.users_revoke()}
		onconfirm={() => revokeMany(picked)}
		oncancel={() => (bulkTarget = null)}
	>
		<div class="bulk" data-part="bulk-confirm">
			<Text size="sm">{m.l4_confirm_lead()}</Text>
			<ul class="names">
				{#each picked as k (k.id)}<li>{keyName(k)}</li>{/each}
			</ul>
			{#each picked.filter(isCurrent) as k (k.id)}
				<Text size="sm" tone="danger" data-warn="current">{m.l4_warn_current({ key: keyName(k) })}</Text>
			{/each}
			{#each picked.filter((k) => k.kind === 'machine') as k (k.id)}
				<Text size="sm" tone="warn" data-warn="machine">{m.l4_warn_machine({ key: keyName(k) })}</Text>
			{/each}
		</div>
	</ConfirmModal>
{/if}

{#if revokeTarget}
	{@const k = revokeTarget}
	<ConfirmModal
		open
		tone="danger"
		title={m.users_revoke_key()}
		message={m.users_confirm_revoke_key({ key: k.label ?? k.key_preview ?? k.id })}
		confirmLabel={m.users_revoke()}
		onconfirm={() => revoke(k)}
		oncancel={() => (revokeTarget = null)}
	/>
{/if}

<style>
	.row-actions {
		display: inline-flex;
		align-items: center;
		justify-content: flex-end;
		gap: var(--sp-1);
	}
	.tbl {
		border-radius: var(--r-md);
		background: var(--bg-elevated);
		overflow: hidden;
	}
	.selbar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-2);
		padding: var(--sp-3) var(--sp-4);
		border-bottom: 1px solid var(--border);
	}
	.bar {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--sp-3);
		padding: var(--sp-3) var(--sp-4);
		border-bottom: 1px solid var(--border);
	}
	.spacer {
		flex: 1;
	}
	.pick {
		flex: none;
		display: flex;
	}
	.glyph {
		flex: none;
		display: grid;
		place-items: center;
		color: var(--text-faint);
	}
	.lead {
		min-width: 0;
		display: flex;
		align-items: center;
		gap: var(--sp-2);
	}
	.badge {
		min-width: 0;
		display: inline-flex;
	}
	/* Two lines, then the rest on hover (title) or on tap/focus. */
	/* Stacked cards size the title cell from its content: a zero intrinsic
	   width lets it share the first row with the actions and wrap inside. */
	@container (max-width: 47.999rem) {
		.lead {
			contain: inline-size;
		}
	}
	.nm {
		flex: 1 1 auto;
		min-width: 0;
		font-weight: var(--fw-medium);
		overflow: hidden;
		overflow-wrap: anywhere;
		display: -webkit-box;
		-webkit-box-orient: vertical;
		-webkit-line-clamp: 2;
		line-clamp: 2;
		border-radius: var(--r-sm);
	}
	.nm:focus {
		-webkit-line-clamp: unset;
		line-clamp: unset;
	}
	.bulk {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
	.names {
		margin: 0;
		padding-inline-start: var(--sp-4);
		max-height: 12rem;
		overflow: auto;
		overflow-wrap: anywhere;
		font-size: var(--fs-sm);
	}
	.mono {
		font-family: var(--font-mono);
		font-size: var(--fs-xs);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.faint {
		color: var(--text-faint);
	}
	.bound {
		display: flex;
		flex-direction: column;
		margin-top: var(--sp-1);
		font-weight: var(--fw-normal, 400);
		overflow-wrap: anywhere;
		white-space: normal;
	}
	.scopes {
		display: inline-flex;
		gap: var(--sp-2);
		white-space: nowrap;
	}
	.scopes .missing {
		color: var(--text-faint);
		text-decoration: line-through;
	}
	.scopes .lacks {
		color: var(--warn);
		text-decoration-style: dashed;
	}
</style>
