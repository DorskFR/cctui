<script lang="ts">
	import type { AccountPoolView } from '@bindings/AccountPoolView';
	import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';
	import { useAccountActions, useAllAccountsUsage, useResourceShares } from '#lib/queries/index.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import AccountAvatar from '#lib/components/molecules/AccountAvatar.svelte';
	import ResourceShares from '#lib/components/molecules/ResourceShares.svelte';
	import ResetSoonChip from '#lib/components/molecules/ResetSoonChip.svelte';
	import ProviderColumn from '#lib/components/organisms/accounts/ProviderColumn.svelte';
	import { accountActions, canEditProvider } from '#lib/components/organisms/accounts/account-editor.logic.ts';
	import { exhaustedWindow } from '#lib/components/organisms/accounts/pools.logic.ts';
	import { accountHandleDrag } from '#lib/components/organisms/accounts/handleDrag.svelte.ts';
	import { providerLabel } from '#lib/providers.ts';
	import { Badge, Button, Checkbox, Icon, Menu, Select, Text, Timestamp, Tooltip, type MenuItem } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		account,
		pool = null,
		pools = [],
		enabled = true,
		managed = false,
		owned = false,
		canAddProvider = false,
		canShare = false,
		showOwner = false,
		compact = false,
		redirects = [],
		redirectTargets = [],
		onedit,
		onremove,
		onmovepool,
		onaddprovider,
		oneditprovider,
		onreauthprovider,
		onsetredirect,
		onclearredirect
	}: {
		account: OAuthAccount;
		/** The pool this account sits in, if any. */
		pool?: AccountPoolView | null;
		/** Every pool the account may be moved to; the menu is the no-drag path. */
		pools?: AccountPoolView[];
		/** Gates the lazy usage + shares fetches (the tab must be visible). */
		enabled?: boolean;
		/** Every provider is server-managed → the account is read-only. */
		managed?: boolean;
		/** The signed-in user owns the account (or is an admin); otherwise its providers and caps are read-only. */
		owned?: boolean;
		canAddProvider?: boolean;
		canShare?: boolean;
		showOwner?: boolean;
		/** Read-only gauge view (the stats dock): no drag, menu, sharing or per-provider management. Redirect chips still show, without their clear affordance. */
		compact?: boolean;
		redirects?: { id: string; family: string; targetName: string; until: string | null }[];
		redirectTargets?: { id: string; name: string; families: string[] }[];
		onedit?: () => void;
		onremove?: () => void;
		onmovepool?: (pool: AccountPoolView | null) => void;
		onaddprovider?: () => void;
		oneditprovider?: (p: AccountProvider) => void;
		onreauthprovider?: (p: AccountProvider) => void;
		onsetredirect?: (targetId: string, untilHours: number | null, families: string[]) => void;
		onclearredirect?: (ruleId: string) => void;
	} = $props();

	const a = $derived(account);

	const usage = useAllAccountsUsage(() => enabled);
	const exhausted = $derived(exhaustedWindow(usage.data, a.id));
	const usageRows = $derived((usage.data ?? []).filter((e) => e.account === a.id));
	const exhaustedLabel = $derived(
		exhausted
			? m.accounts_exhausted({
					window: `${providerLabel(exhausted.provider)} ${exhausted.window.label}`
				})
			: null
	);

	const shares = useResourceShares(
		() => 'account',
		() => a.id,
		() => canShare && enabled
	);
	const sharedWith = $derived((shares.data ?? []).map((s) => s.user_name).join(', '));
	let sharingOpen = $state(false);
	const sharedBy = $derived(!owned ? (a.user_name ?? null) : null);

	const actions = useAccountActions();
	const pooling = $derived(hasFeature('account_sharing'));
	let poolBusy = $state(false);
	async function togglePoolEligible() {
		poolBusy = true;
		try {
			await actions.update(a.id, { pool_eligible: !a.pool_eligible });
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			poolBusy = false;
		}
	}

	const meta = $derived(
		[
			showOwner && a.user_name ? m.accounts_owner_meta({ owner: a.user_name }) : null,
			pool ? m.accounts_pool_meta({ pool: pool.name }) : null
		]
			.filter(Boolean)
			.join(' · ')
	);

	const drag = accountHandleDrag({
		accountId: () => a.id,
		pool: () => pool,
		pools: () => pools,
		onmovepool: () => onmovepool
	});

	let redirectOpen = $state(false);
	let redirectTarget = $state('');
	let redirectHours = $state('');

	const availableFamilies = (t: { families: string[] }) => {
		const mine = new Set(a.providers.map((p) => p.family));
		const ruled = new Set(redirects.map((r) => r.family));
		return t.families.filter((f) => mine.has(f) && !ruled.has(f));
	};
	const openTargets = $derived(redirectTargets.filter((t) => availableFamilies(t).length > 0));
	const targetFamilies = $derived.by(() => {
		const t = openTargets.find((t) => t.id === redirectTarget);
		return t ? availableFamilies(t) : [];
	});
	let redirectFamilies = $derived<string[]>(targetFamilies);

	const allowed = $derived(accountActions(owned, canAddProvider));
	const menu = $derived<MenuItem[]>([
		...(allowed.includes('edit') ? [{ label: m.common_edit(), icon: 'edit' as const, onselect: () => onedit?.() }] : []),
		...(allowed.includes('view') ? [{ label: m.acct_shared_view(), icon: 'eye' as const, onselect: () => onedit?.() }] : []),
		...(allowed.includes('add-provider')
			? [{ label: m.accounts_add_provider(), icon: 'plus' as const, onselect: () => onaddprovider?.() }]
			: []),
		...(onsetredirect && openTargets.length > 0
			? [
					{
						label: m.accounts_redirect_button(),
						icon: 'arrow-right' as const,
						onselect: () => (redirectOpen = !redirectOpen)
					}
				]
			: []),
		...pools
			.filter((p) => p.id !== pool?.id)
			.map((p) => ({ label: m.pools_move_to({ name: p.name }), icon: 'life-buoy' as const, onselect: () => onmovepool?.(p) })),
		...(pool ? [{ label: m.pools_leave(), onselect: () => onmovepool?.(null) }] : []),
		...(owned && pooling
			? [
					{
						label: a.pool_eligible ? m.acct_footer_pool_exclude() : m.acct_footer_pool_include(),
						icon: 'life-buoy' as const,
						disabled: poolBusy,
						onselect: () => void togglePoolEligible()
					}
				]
			: []),
		...(allowed.includes('delete')
			? [{ label: m.common_delete(), icon: 'trash' as const, danger: true, onselect: () => onremove?.() }]
			: [])
	]);

	function toggleFamily(f: string) {
		redirectFamilies = redirectFamilies.includes(f)
			? redirectFamilies.filter((x) => x !== f)
			: [...redirectFamilies, f];
	}

	function submitRedirect() {
		if (!redirectTarget || redirectFamilies.length === 0) return;
		onsetredirect?.(
			redirectTarget,
			redirectHours === '' ? null : Number(redirectHours),
			redirectFamilies
		);
		redirectOpen = false;
		redirectTarget = '';
		redirectHours = '';
	}
</script>

<article class="acct" class:compact class:lifted={drag.touchDragging} id={a.id} data-journey="account" data-usage-group data-journey-key={a.name}>
	<header class="head">
		{#if onmovepool && !managed && !compact}
			<span
				class="handle"
				data-journey="drag-handle"
				draggable="true"
				role="img"
				aria-label={m.pools_drag_handle()}
				title={m.pools_drag_handle()}
				ondragstart={drag.dragStart}
				ondragend={drag.dragEnd}
				onpointerdown={drag.pointerDown}
				onpointermove={drag.pointerMove}
				onpointerup={drag.pointerUp}
				onpointercancel={drag.pointerCancel}>⋮⋮</span
			>
		{/if}
		<AccountAvatar emoji={a.emoji} name={a.name} id={a.id} size={28} decorative />
		<div class="title">
			<h2 class="name"><Text as="span" size="md" weight="semibold" wrap="anywhere">{a.name}</Text></h2>
			{#if meta}
				<Text as="span" tone="faint" size="xs">{meta}</Text>
			{/if}
		</div>
		{#if exhausted && exhaustedLabel}
			<span class="exhausted">
				<span class="dot"></span>
				<Text as="span" size="xs" tone="danger">
					{exhaustedLabel}{#if exhausted.window.resets_at}{' · '}<Timestamp
							value={exhausted.window.resets_at}
							mode="relative"
							tone="inherit"
						/>{/if}
				</Text>
			</span>
		{/if}
		<ResetSoonChip rows={usageRows} />
		{#each redirects as r (r.id)}
			<Badge
				size="sm"
				removable={!!onclearredirect}
				actionLabel={m.accounts_redirect_clear()}
				onremove={() => onclearredirect?.(r.id)}
				style="border-radius:var(--r-sm);flex-wrap:wrap;white-space:normal;gap:var(--sp-2)"
			>
				<Text as="span" tone="faint" size="xs">{r.family}</Text>
				<Text as="span" size="sm">{m.accounts_redirect_to({ target: r.targetName })}</Text>
				{#if r.until}
					<Text as="span" tone="faint" size="xs">{m.accounts_until()} <Timestamp value={r.until} mode="relative" tone="inherit" /></Text>
				{/if}
			</Badge>
		{/each}
		<span class="spacer"></span>
		{#if compact}
			<!-- gauges only -->
		{:else if managed}
			<Text as="span" tone="faint" size="xs">{m.accounts_managed_readonly()}</Text>
		{:else}
			<span class="actions" data-journey="account-menu">
				<Menu label={m.accounts_more()} items={menu} placement="bottom-end" box="sm">
					{#snippet trigger()}<Icon name="more" size={16} />{/snippet}
				</Menu>
			</span>
		{/if}
	</header>

	{#if redirectOpen}
		<div class="redirect-form">
			<Text as="span" tone="muted" size="sm">{m.accounts_redirect_pick()}</Text>
			<Select bind:value={redirectTarget} aria-label={m.accounts_redirect_pick()}>
				<option value="" disabled></option>
				{#each openTargets as t (t.id)}
					<option value={t.id}>{t.name}</option>
				{/each}
			</Select>
			{#each targetFamilies as f (f)}
				<Checkbox label={f} checked={redirectFamilies.includes(f)} onchange={() => toggleFamily(f)} />
			{/each}
			<Select bind:value={redirectHours} aria-label={m.a11y_redirect_expiry()}>
				<option value="">{m.accounts_redirect_no_expiry()}</option>
				{#each ['1', '5', '24'] as h (h)}
					<option value={h}>{m.accounts_redirect_hours({ n: h })}</option>
				{/each}
			</Select>
			<Button
				size="sm"
				variant="primary"
				disabled={!redirectTarget || redirectFamilies.length === 0}
				onclick={submitRedirect}
			>
				{m.accounts_redirect_set()}
			</Button>
			<Button size="sm" onclick={() => (redirectOpen = false)}>{m.common_cancel()}</Button>
		</div>
	{/if}

	<div class="columns">
		{#each a.providers as p (p.id)}
			<div class="cell">
				<ProviderColumn
					provider={p}
					usageEnabled={enabled}
					canManage={canEditProvider(p, owned) && !compact}
					dense={compact}
					onedit={() => oneditprovider?.(p)}
					onreauth={() => onreauthprovider?.(p)}
				/>
			</div>
		{:else}
			<div class="none"><Text tone="faint" size="sm">{m.accounts_no_credentials()}</Text></div>
		{/each}
	</div>

	{#if !compact}
	<footer class="foot">
		{#if canShare}
			<Text as="span" size="xs" tone="muted">
				{#if sharedWith}
					{m.accounts_shared_with()} <Text as="span" size="xs" weight="semibold" tone="default">{sharedWith}</Text>
				{:else}
					{m.accounts_shared_none()}
				{/if}
			</Text>
			<Button variant="link" size="sm" style="font-size: var(--fs-xs)" onclick={() => (sharingOpen = !sharingOpen)}>
				{m.accounts_manage_sharing()}
			</Button>
		{:else if sharedBy}
			<Text as="span" size="xs" tone="muted" data-testid="acct-shared-by">
				{m.acct_footer_shared_by_label()} <Text as="span" size="xs" weight="semibold" tone="default">{sharedBy}</Text>
			</Text>
		{/if}
		{#if pooling && !a.pool_eligible}
			<Tooltip text={m.acct_footer_pool_excluded_help()} inline>
				{#snippet trigger()}
					<Badge size="sm" data-testid="acct-pool-excluded">{m.acct_footer_pool_excluded()}</Badge>
				{/snippet}
			</Tooltip>
		{/if}
		<span class="spacer"></span>
		<Text as="span" size="xs" tone="faint">
			{m.accounts_created()} <Timestamp value={a.created_at} mode="short-iso" tone="inherit" />
		</Text>
	</footer>
	{/if}
	{#if canShare && sharingOpen}
		<div class="sharing">
			<ResourceShares resourceType="account" id={a.id} noun={m.accounts_share_noun()} {enabled} />
		</div>
	{/if}
</article>

<style>
	.acct {
		container: acct-row / inline-size;
		display: flex;
		flex-direction: column;
		min-width: 0;
		border-radius: var(--r-lg);
		background: var(--bg-elevated);
		overflow: hidden;
	}
	.acct.lifted {
		box-shadow: var(--shadow-lg);
		outline: 2px solid var(--accent);
		opacity: 0.85;
	}
	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-2) var(--sp-3);
		padding: var(--sp-3) var(--sp-4);
		background: var(--bg-elevated-2);
		border-bottom: var(--edge-width) solid var(--surface-edge);
		min-width: 0;
	}
	.handle {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		min-width: var(--touch-target, 2.75rem);
		min-height: var(--touch-target, 2.75rem);
		margin: calc(-1 * var(--sp-2)) 0 calc(-1 * var(--sp-2)) calc(-1 * var(--sp-2));
		color: var(--text-faint);
		letter-spacing: -0.15em;
		cursor: grab;
		user-select: none;
		/* The browser would claim a pan and cancel the pointer mid-drag. */
		touch-action: none;
	}
	.handle:active {
		cursor: grabbing;
	}
	.title {
		display: flex;
		align-items: baseline;
		gap: var(--sp-2);
		min-width: 0;
	}
	.name {
		margin: 0;
		min-width: 0;
	}
	.exhausted {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
	}
	.dot {
		width: var(--sp-2);
		height: var(--sp-2);
		border-radius: var(--r-pill);
		background: var(--danger);
	}
	.spacer {
		flex: 1;
	}
	.acct.compact .head {
		gap: var(--sp-1) var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
	}
	.redirect-form {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-4);
		background: var(--bg-elevated-2);
	}
	.columns {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
	}
	.cell {
		display: grid;
		min-width: 0;
	}
	.cell:not(:nth-child(3n + 1)) {
		border-left: 1px solid var(--border);
	}
	.none {
		padding: var(--sp-3) var(--sp-4);
	}
	.foot {
		display: flex;
		align-items: center;
		gap: var(--sp-4);
		padding: var(--sp-2) var(--sp-4);
		background: var(--bg-elevated-2);
	}
	.sharing {
		padding: var(--sp-3) var(--sp-4);
		background: var(--bg-elevated-2);
	}
	@container acct-row (max-width: 66rem) {
		.columns {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
		.cell:nth-child(3n + 1) {
			border-left: 1px solid var(--border);
		}
		.cell:nth-child(2n + 1) {
			border-left: none;
		}
	}
	.actions {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
	}
	@container acct-row (max-width: 34rem) {
		.columns {
			grid-template-columns: minmax(0, 1fr);
		}
		.cell:nth-child(n) {
			border-left: none;
		}
	}
</style>
