<script lang="ts">
	import type { MachineRow } from '@bindings/MachineRow';
	import {
		Badge,
		Button,
		type Column,
		ConfirmModal,
		DataTable,
		Dot,
		Field,
		IconButton,
		Modal,
		Switch,
		Text,
		Timestamp
	} from '@dorsk/tsumikit';
	import EditEntityModal from '#lib/components/molecules/EditEntityModal.svelte';
	import ResourceShares from '#lib/components/molecules/ResourceShares.svelte';
	import MachineHistoryModal from './MachineHistoryModal.svelte';
	import MachineBadge from '#lib/components/molecules/MachineBadge.svelte';
	import {
		useHiddenOwnerActions,
		useHiddenOwners,
		useMachines,
		useSessions,
		useUserActions
	} from '#lib/queries/index.ts';
	import { isHiddenOwner } from '#lib/hiddenOwners.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { splitRevoked, visibleRows } from './access.logic';
	import { enrolledAgain, revokeWarning, runningOn } from './revokeMachine.logic';

	let {
		userId,
		canManage,
		canShare
	}: { userId: string; canManage: boolean; canShare?: boolean } = $props();
	const mayShare = $derived(canShare ?? canManage);

	const HUES = [0, 30, 60, 90, 120, 150, 180, 210, 240, 270, 300, 330];

	const machines = useMachines(
		() => userId,
		() => true
	);
	const actions = useUserActions();
	const hiddenOwners = useHiddenOwners(() => canManage);
	const hiddenActions = useHiddenOwnerActions();
	const machineHidden = (mc: MachineRow) => isHiddenOwner(hiddenOwners.data?.owners, 'machine', mc.id);
	const guard = (p: Promise<unknown>) => p.catch((e: unknown) => toasts.error(errMessage(e)));

	let showRevoked = $state(false);
	let editMachine = $state<MachineRow | null>(null);
	let isolated = $state(false);
	let dropTarget = $state<MachineRow | null>(null);
	const sessions = useSessions(
		() => false,
		() => dropTarget !== null,
		() => true
	);
	const live = $derived((machines.data ?? []).filter((mc) => !mc.revoked_at));
	let historyTarget = $state<MachineRow | null>(null);
	let shareTarget = $state<MachineRow | null>(null);

	const shareActions = [
		{ value: 'use', label: m.access_share_action_use() },
		{ value: 'spawn', label: m.access_share_action_spawn() }
	];

	const shown = $derived((machines.data ?? []).filter((mc) => mc.kind !== 'ephemeral'));
	const hiddenCount = $derived((machines.data ?? []).length - shown.length);
	const groups = $derived(splitRevoked(shown));
	const rows = $derived(visibleRows(shown, showRevoked));

	const columns: Column<MachineRow>[] = [
		{ key: 'machine', label: m.users_col_machine(), role: 'title' },
		{ key: 'status', label: m.users_col_status(), width: '7rem', nowrap: true, role: 'meta' },
		{ key: 'seen', label: m.users_col_last_seen(), width: '8rem', nowrap: true, role: 'meta' },
		{ key: 'preview', label: m.access_col_preview(), width: '9rem', nowrap: true, role: 'detail', hideBelow: 'md' },
		{ key: 'kind', label: m.access_col_kind(), width: '6rem', nowrap: true, role: 'meta', hideBelow: 'sm' },
		{ key: 'actions', label: '', width: '8.5rem', nowrap: true, align: 'right', role: 'actions' }
	];

	const liveText = (mc: MachineRow) =>
		mc.revoked_at
			? m.users_badge_revoked()
			: mc.liveness === 'online'
				? m.dispatch_liveness_online()
				: mc.liveness === 'stale'
					? m.dispatch_liveness_stale()
					: m.dispatch_liveness_offline();
	const liveDot = (mc: MachineRow) =>
		mc.revoked_at || mc.liveness === 'offline'
			? 'dead'
			: mc.liveness === 'stale'
				? 'stale'
				: 'active';

	function save(mc: MachineRow, displayName: string | null, hue: number | null) {
		guard(actions.updateMachine(userId, mc.id, displayName, hue, isolated));
	}
	function toggleHidden(mc: MachineRow) {
		const name = mc.display_name || mc.name;
		guard(
			machineHidden(mc)
				? hiddenActions.unhide('machine', mc.id).then(() => toasts.ok(m.hidden_owners_unhidden_toast({ name })))
				: hiddenActions.hide('machine', mc.id, name).then(() => toasts.ok(m.hidden_owners_hidden_toast({ name })))
		);
	}
	function drop(mc: MachineRow) {
		guard(mc.revoked_at ? actions.purgeMachine(userId, mc.id) : actions.revokeMachine(userId, mc.id));
		dropTarget = null;
	}
</script>

{#snippet colMachine(mc: MachineRow)}
	<span class="lead">
		<MachineBadge name={mc.display_name || mc.name} id={mc.id} hue={mc.hue} />
		{#if machineHidden(mc)}
			<Badge tone="muted" size="xs" style="flex:none" data-journey="hidden-chip">{m.hidden_owners_chip()}</Badge>
		{/if}
	</span>
{/snippet}
{#snippet colStatus(mc: MachineRow)}
	<span class="live">
		<Dot status={liveDot(mc)} />
		<Text size="xs" tone="muted">{liveText(mc)}</Text>
	</span>
{/snippet}
{#snippet colSeen(mc: MachineRow)}
	<Timestamp value={mc.last_seen_at} mode="relative" size="xs" tone="faint" />
{/snippet}
{#snippet colPreview(mc: MachineRow)}
	<span class="mono faint">{mc.key_preview ?? '••••'}</span>
{/snippet}
{#snippet colKind(mc: MachineRow)}
	<Text size="xs" tone="faint">{mc.kind}</Text>
{/snippet}
{#snippet colActions(mc: MachineRow)}
	<span class="row-actions">
		<IconButton
			inline
			icon="clock"
			size={14}
			label={m.events_machine_history_title({ machine: mc.display_name || mc.name })}
			title={m.events_machine_history_button()}
			onclick={() => (historyTarget = mc)}
		/>
		{#if canManage && !mc.revoked_at}
			<Switch
				size="sm"
				bind:checked={() => !machineHidden(mc), () => toggleHidden(mc)}
				label={m.settings_visibility_switch_named({ name: mc.display_name || mc.name })}
				title={m.settings_visibility_title()}
				data-journey="hide-machine"
				data-visibility="machine"
				data-target={mc.id}
			/>
		{/if}
		{#if mayShare && mc.kind !== 'dispatch' && !mc.revoked_at}
			<IconButton
				inline
				icon="share"
				size={14}
				label={m.access_share_machine()}
				title={m.access_share_machine()}
				onclick={() => (shareTarget = mc)}
			/>
		{/if}
		{#if canManage && mc.kind !== 'dispatch'}
			{#if !mc.revoked_at}
				<IconButton
					inline
					icon="edit"
					size={14}
					label={m.users_edit_machine()}
					title={m.users_edit_machine()}
					onclick={() => {
						isolated = mc.isolated ?? false;
						editMachine = mc;
					}}
				/>
			{/if}
			<IconButton
				inline
				hoverDanger
				icon="trash"
				size={14}
				label={mc.revoked_at ? m.users_purge() : m.users_revoke()}
				title={mc.revoked_at ? m.users_purge() : m.users_revoke()}
				onclick={() => (dropTarget = mc)}
			/>
		{/if}
	</span>
{/snippet}

<section class="tbl">
	<div class="bar">
		<Text size="xs" tone="faint"
			>{m.access_counts({ active: groups.active.length, revoked: groups.revoked.length })}</Text
		>
		<div class="spacer"></div>
		{#if hiddenCount > 0}
			<Text size="xs" tone="faint">{m.users_machines_hidden({ count: hiddenCount })}</Text>
		{/if}
		{#if groups.revoked.length}
			<Button variant="link" size="sm" onclick={() => (showRevoked = !showRevoked)}>
				{showRevoked ? m.access_hide_revoked() : m.access_show_revoked()}
			</Button>
		{/if}
	</div>
	<DataTable
		{columns}
		{rows}
		rowKey={(mc) => mc.id}
		responsive="stack"
		style="border: 0; border-radius: 0"
		loading={machines.isLoading}
		loadingLabel={m.common_loading()}
		empty={m.users_machines_empty()}
		rowClass={(mc) => (mc.revoked_at ? 'row-dim' : undefined)}
		layout="fixed"
		cellSnippets={{
			machine: colMachine,
			status: colStatus,
			seen: colSeen,
			preview: colPreview,
			kind: colKind,
			actions: colActions
		}}
	/>
</section>

{#if editMachine}
	{@const mc = editMachine}
	<EditEntityModal
		title={m.users_edit_machine()}
		fieldLabel={m.users_field_display_name()}
		name={mc.display_name}
		placeholder={mc.name}
		hint={m.users_machine_hint()}
		color
		hue={mc.hue}
		hues={HUES}
		onsave={(name, hue) => save(mc, name, hue)}
		onclose={() => (editMachine = null)}
	>
		{#snippet more()}
			<Field hint={m.users_machine_isolated_hint()}>
				<Switch
					bind:checked={isolated}
					label={m.users_machine_isolated()}
					labelVisible
					data-journey="machine-isolated"
				/>
			</Field>
		{/snippet}
	</EditEntityModal>
{/if}

{#if historyTarget}
	<MachineHistoryModal machine={historyTarget} onclose={() => (historyTarget = null)} />
{/if}

{#if shareTarget}
	{@const mc = shareTarget}
	<Modal
		title={m.access_share_machine_title({ machine: mc.display_name || mc.name })}
		size="md"
		onclose={() => (shareTarget = null)}
	>
		{#snippet body()}
			<ResourceShares resourceType="machine" id={mc.id} noun={m.access_share_machine_noun()} actions={shareActions} />
		{/snippet}
	</Modal>
{/if}

{#if dropTarget}
	{@const mc = dropTarget}
	<ConfirmModal
		open
		tone="danger"
		title={mc.revoked_at ? m.users_purge() : m.users_revoke()}
		message={mc.revoked_at
			? m.users_confirm_purge_machine()
			: revokeWarning(runningOn(sessions.data?.sessions, mc.id), enrolledAgain(live, mc.id))}
		confirmLabel={mc.revoked_at ? m.users_purge() : m.users_revoke()}
		onconfirm={() => drop(mc)}
		oncancel={() => (dropTarget = null)}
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
	.bar {
		display: flex;
		align-items: center;
		gap: var(--sp-3);
		padding: var(--sp-3) var(--sp-4);
		border-bottom: 1px solid var(--border);
	}
	.spacer {
		flex: 1;
	}
	.lead {
		min-width: 0;
		display: flex;
		align-items: center;
		gap: var(--sp-2);
	}
	.live {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		min-width: 0;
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
</style>
