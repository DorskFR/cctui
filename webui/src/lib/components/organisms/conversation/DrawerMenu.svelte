<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { settings } from '#lib/settings.svelte.ts';
	import RoomMenu from '#lib/components/molecules/RoomMenu.svelte';
	import KeepaliveModal from '#lib/components/molecules/KeepaliveModal.svelte';
	import CctuiverseInviteModal from '#lib/components/molecules/CctuiverseInviteModal.svelte';
	import CctuiverseJoinModal from '#lib/components/molecules/CctuiverseJoinModal.svelte';
	import { cctuiverseConfig, loadCctuiverseConfig } from '#lib/cctuiverseConfig.svelte.ts';
	import { Button, Icon, Menu, Modal, Text, type MenuItem } from '@dorsk/tsumikit';
	import { nameOf } from '#lib/sessionName.ts';
	import HeaderLabels from './HeaderLabels.svelte';
	import SessionSettingsModal from './SessionSettingsModal.svelte';
	import type { LabelHandlers } from './headerLabels';
	import { m } from '#lib/paraglide/messages.js';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { canDetach } from '#lib/followup.ts';
	import { useSessionActions } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { errMessage } from '#lib/api.ts';

	let {
		session,
		archived,
		box,
		onrename,
		onsearch,
		oninterrupt,
		onarchive,
		oncopylink,
		oncopymarkdown,
		onexport,
		onfork,
		onfollowup,
		onforkselect,
		forkSelectActive = false,
		onsetroom,
		onclearroom,
		onpin,
		labels
	}: {
		session: SessionListItem;
		archived: boolean;
		box: 'sm' | 'md';
		onrename: () => void;
		onsearch?: () => void;
		oninterrupt: () => void;
		onarchive: () => void;
		oncopylink: () => void;
		oncopymarkdown: () => void;
		onexport: () => void;
		onfork?: () => void;
		onfollowup?: () => void;
		onforkselect?: () => void;
		forkSelectActive?: boolean;
		onsetroom?: (
			sessionId: string,
			pick: { id: string } | { name: string },
			add?: boolean
		) => void | Promise<void>;
		onclearroom?: (sessionId: string, roomId?: string) => void | Promise<void>;
		/** Omitted → no pin entry. */
		onpin?: () => void;
		/** Omitted, or without `onAttachLabel` → no labels entry. */
		labels?: LabelHandlers;
	} = $props();

	const plainTitle = $derived(nameOf(session) || session.working_dir);

	let keepaliveOpen = $state(false);
	let settingsOpen = $state(false);
	let roomOpen = $state(false);
	let labelsOpen = $state(false);
	let inviteOpen = $state(false);
	let joinOpen = $state(false);

	$effect(() => {
		void loadCctuiverseConfig();
	});

	const actions = useSessionActions();
	async function detach() {
		try {
			await actions.detach(session.id);
			toasts.ok(m.session_detached());
		} catch (e) {
			toasts.error(errMessage(e));
		}
	}

	// Only once the settings let agents answer some kind of prompt at all.
	const agentsAnswer = $derived(settings.agentAnswers.permission || settings.agentAnswers.trust);
	async function toggleAnswers() {
		try {
			await actions.setAgentAnswers(session.id, !session.answers_children);
		} catch (e) {
			toasts.error(errMessage(e));
		}
	}

	const forkAction = $derived(onforkselect ?? onfork);

	const followupItem = $derived<MenuItem | null>(
		onfollowup ? { label: m.drawer_followup_label(), icon: 'arrow-right', onselect: onfollowup } : null
	);

	// Each group opens with a non-focusable heading row; an empty group drops out.
	function group(label: string, items: MenuItem[]): MenuItem[] {
		return items.length ? [{ id: `group:${label}`, label, control: groupHeading }, ...items] : [];
	}

	const overflowItems = $derived<MenuItem[]>([
		...group(m.drawer_menu_group_organize(), [
			...(onsearch
				? [
						{
							label: m.conversation_search_label(),
							icon: 'search' as const,
							attrs: { title: m.conversation_search_title() },
							onselect: onsearch
						}
					]
				: []),
			...(onpin
				? [
						{
							label: session.pinned ? m.sessions_unpin_aria() : m.sessions_pin_aria(),
							icon: 'star' as const,
							pressed: session.pinned,
							attrs: { title: session.pinned ? m.sessions_unpin_title() : m.sessions_pin_title() },
							onselect: onpin
						}
					]
				: []),
			...(labels?.onAttachLabel
				? [{ label: m.sessions_labels_menu(), icon: 'tag' as const, onselect: () => (labelsOpen = true) }]
				: []),
			{ label: m.drawer_rename(), icon: 'edit' as const, onselect: onrename },
			...(hasFeature('child_sessions') && agentsAnswer && !archived
				? [
						{
							label: m.session_answers_children(),
							icon: 'check-circle' as const,
							pressed: session.answers_children === true,
							attrs: { title: m.session_answers_children_title() },
							onselect: toggleAnswers
						}
					]
				: []),
			...(hasFeature('child_sessions') && canDetach(session)
				? [
						{
							label: m.session_detach(),
							icon: 'external' as const,
							attrs: { title: m.session_detach_title() },
							onselect: detach
						}
					]
				: [])
		]),
		...group(m.drawer_menu_group_continue(), [
			...(followupItem && settings.preferFollowupOverFork ? [followupItem] : []),
			...(forkAction
				? [
						{
							label: m.drawer_fork_label(),
							icon: 'fork' as const,
							pressed: onforkselect ? forkSelectActive : undefined,
							attrs: { title: onforkselect ? m.drawer_fork_select_title() : m.drawer_fork_title() },
							onselect: forkAction
						}
					]
				: []),
			...(followupItem && !settings.preferFollowupOverFork ? [followupItem] : []),
			...(hasFeature('automation')
				? [
						{
							label: m.drawer_keepalive_label(),
							icon: 'recycle' as const,
							pressed: !!session.keepalive,
							onselect: () => (keepaliveOpen = true)
						}
					]
				: []),
			...(archived
				? []
				: [
						{
							label: m.session_settings_label(),
							icon: 'settings' as const,
							onselect: () => (settingsOpen = true)
						}
					])
		]),
		...group(m.drawer_menu_group_share(), [
			{
				label: m.drawer_copy_link_label(),
				icon: 'link' as const,
				attrs: { title: m.drawer_copy_link_title() },
				onselect: oncopylink
			},
			{
				label: m.drawer_copy_markdown_label(),
				icon: 'markdown' as const,
				attrs: { title: m.drawer_copy_markdown_title() },
				onselect: oncopymarkdown
			},
			{
				label: m.drawer_export_label(),
				icon: 'download' as const,
				attrs: { title: m.drawer_export_title() },
				onselect: onexport
			}
		]),
		...group(m.drawer_menu_group_collaborate(), [
			...(onsetroom && hasFeature('rooms')
				? [
						{
							label: session.room_name
								? m.rooms_badge_title({ room: session.room_name })
								: m.rooms_menu_action(),
							icon: 'grid' as const,
							attrs: { title: m.rooms_menu_label() },
							onselect: () => (roomOpen = true)
						}
					]
				: []),
			...(cctuiverseConfig.enabled && !archived
				? [
						{
							label: m.cctuiverse_menu_invite(),
							icon: 'link' as const,
							onselect: () => (inviteOpen = true)
						},
						{
							label: m.cctuiverse_menu_join(),
							icon: 'link' as const,
							onselect: () => (joinOpen = true)
						}
					]
				: [])
		]),
		...group(m.drawer_menu_group_end(), [
			...(!archived
				? [
						{
							label: m.drawer_interrupt_label(),
							icon: 'stop' as const,
							attrs: { title: m.drawer_interrupt_title() },
							onselect: oninterrupt
						}
					]
				: []),
			...(archived ? [] : [{ label: m.drawer_archive(), icon: 'archive' as const, onselect: onarchive }])
		])
	]);
</script>

{#snippet groupHeading(item: MenuItem)}
	<Text size="xs" tone="faint" weight="medium">{item.label}</Text>
{/snippet}

<Menu label={m.drawer_more_actions()} items={overflowItems} placement="bottom-end" variant="ghost" {box}>
	{#snippet trigger()}
		<span class="mtrig" data-journey="actions" title={m.drawer_more_actions()}>
			<Icon name="more" size={18} />
		</span>
	{/snippet}
</Menu>

{#if settingsOpen}
	<SessionSettingsModal
		{session}
		onkeepalive={() => {
			settingsOpen = false;
			keepaliveOpen = true;
		}}
		onclose={() => (settingsOpen = false)}
	/>
{/if}

{#if keepaliveOpen}
	<KeepaliveModal {session} onclose={() => (keepaliveOpen = false)} />
{/if}

{#if inviteOpen}
	<CctuiverseInviteModal
		target={{ session: session.id }}
		defaultLabel={plainTitle}
		onclose={() => (inviteOpen = false)}
	/>
{/if}

{#if joinOpen}
	<CctuiverseJoinModal sessionId={session.id} defaultLabel={plainTitle} onclose={() => (joinOpen = false)} />
{/if}

{#if labelsOpen && labels}
	<Modal title={m.sessions_labels_menu()} onclose={() => (labelsOpen = false)}>
		{#snippet body()}
			<div class="labels" data-testid="labels-modal"><HeaderLabels {session} handlers={labels} /></div>
		{/snippet}
		{#snippet footer()}
			<Button size="sm" variant="ghost" onclick={() => (labelsOpen = false)}>{m.common_close()}</Button>
		{/snippet}
	</Modal>
{/if}

{#if roomOpen}
	<Modal title={m.rooms_menu_label()} onclose={() => (roomOpen = false)}>
		{#snippet body()}
			<RoomMenu
				current={session.room_id ?? null}
				session={session.id}
				onadd={(id) => onsetroom?.(session.id, { id }, true)}
				onleave={(id) => onclearroom?.(session.id, id)}
				onpick={(pick) => {
					onsetroom?.(session.id, pick);
					roomOpen = false;
				}}
				onclear={session.room_id
					? () => {
							onclearroom?.(session.id);
							roomOpen = false;
						}
					: undefined}
			/>
		{/snippet}
		{#snippet footer()}
			<Button size="sm" variant="ghost" onclick={() => (roomOpen = false)}>{m.common_close()}</Button>
		{/snippet}
	</Modal>
{/if}

<style>
	.labels {
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-1);
		min-width: 0;
	}
	.mtrig {
		display: inline-flex;
		align-items: center;
		line-height: 1;
	}
</style>
