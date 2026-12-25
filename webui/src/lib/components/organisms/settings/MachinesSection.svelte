<script lang="ts">
	import { Badge, ConfirmModal, IconButton, Timestamp } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import MachineAdaptersGroup from './MachineAdaptersGroup.svelte';
	import {
		useAllMachines,
		useMachineResources,
		useMe,
		useSessions,
		useUserActions
	} from '#lib/queries/index.ts';
	import { enrolledAgain, revokeWarning, runningOn } from '../access/revokeMachine.logic';
	import { errMessage } from '#lib/api.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { ownMachines, type OwnMachine } from './machineAdapters.logic';
	import { m } from '#lib/paraglide/messages.js';

	let { isAdmin = false }: { isAdmin?: boolean } = $props();

	const me = useMe();
	const all = useAllMachines(() => isAdmin);
	const own = useMachineResources(() => !isAdmin);
	const rows = $derived(ownMachines(me.data?.user_id, isAdmin, all.data, own.data));

	const actions = useUserActions();
	let revokeTarget = $state<OwnMachine | null>(null);
	const sessions = useSessions(
		() => false,
		() => revokeTarget !== null
	);
	const entries = $derived((own.data ?? []).map((r) => ({ id: r.machine_id, name: r.name })));
	function revoke(r: OwnMachine) {
		revokeTarget = null;
		actions.revokeOwnMachine(r.id).catch((e: unknown) => toasts.error(errMessage(e)));
	}
</script>

<SettingSection id="machines" icon="▣" title={m.settings_sec_machines()} description={m.settings_machines_desc()}>
	<SettingGroup title={m.settings_machines_mine()}>
		{#each rows as r (r.id)}
			<SettingRow label={r.name} selfLabelled journey="own-machine" journeyKey={r.id}>
				<span class="state">
					<Badge size="sm" tone={r.liveness === 'online' ? 'success' : 'muted'} border>{r.liveness}</Badge>
					{#if r.lastSeen}
						<Timestamp value={r.lastSeen} mode="relative" size="xs" tone="faint" />
					{/if}
					<!-- An admin revokes machines, their own too, under Users. -->
					{#if !isAdmin}
						<IconButton
							inline
							hoverDanger
							icon="trash"
							size={14}
							label={`${m.users_revoke()}: ${r.name}`}
							title={m.users_revoke()}
							onclick={() => (revokeTarget = r)}
						/>
					{/if}
				</span>
			</SettingRow>
		{:else}
			<SettingRow label={m.settings_machines_none()} help={m.settings_machines_none_help()} selfLabelled wide />
		{/each}
	</SettingGroup>
	{#if !isAdmin}
		<MachineAdaptersGroup />
	{/if}
</SettingSection>

{#if revokeTarget}
	{@const r = revokeTarget}
	<ConfirmModal
		open
		tone="danger"
		title={`${m.users_revoke()}: ${r.name}`}
		message={revokeWarning(runningOn(sessions.data?.sessions, r.id), enrolledAgain(entries, r.id))}
		confirmLabel={m.users_revoke()}
		onconfirm={() => revoke(r)}
		oncancel={() => (revokeTarget = null)}
	/>
{/if}

<style>
	.state {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
	}
</style>
