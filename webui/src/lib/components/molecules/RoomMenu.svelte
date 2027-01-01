<script lang="ts">
	import { Badge, Button, ConfirmModal, EmptyState, IconButton, Input, Text } from '@dorsk/tsumikit';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { Busy } from '#lib/busy.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { cctuiverseConfig, loadCctuiverseConfig } from '#lib/cctuiverseConfig.svelte.ts';
	import CctuiverseInviteModal from './CctuiverseInviteModal.svelte';
	import CctuiverseLinkChips from './CctuiverseLinkChips.svelte';
	import {
		archivableMembers,
		canCreate,
		deleteRoom,
		listRooms,
		matchByName,
		pickable,
		postReaches,
		remoteMembers,
		renameRoom,
		roomsOf,
		setRoomArchived,
		type Room
	} from '#lib/rooms.ts';

	// The one room picker: which room these sessions go in, plus the minimal
	// housekeeping (rename / archive / delete) that would otherwise need a page.
	let {
		current = null,
		session = null,
		busy = false,
		onpick,
		onadd,
		onleave,
		onclear
	}: {
		/** The room the subject is already in, so it reads as selected. */
		current?: string | null;
		/** The one session this is about: it may be in several rooms. */
		session?: string | null;
		busy?: boolean;
		/** Join a room and stay in the others. */
		onadd?: (id: string) => Promise<unknown> | void;
		/** Leave one of several rooms. */
		onleave?: (id: string) => Promise<unknown> | void;
		/** An existing room id, or a name to create-or-reuse. */
		onpick: (pick: { id: string } | { name: string }) => void;
		/** Omit to hide the clear row (a multi-selection has nothing to clear). */
		onclear?: () => void;
	} = $props();

	let rooms = $state<Room[]>([]);
	let query = $state('');
	const working = new Busy();
	let renaming = $state<string | null>(null);
	let renameTo = $state('');
	// Archiving a room archives its sessions, so it is confirmed with the count.
	let archiving = $state<Room | null>(null);
	let inviting = $state<Room | null>(null);

	const ROW = 'justify-content:flex-start;text-align:left;min-width:0;font-size:var(--fs-sm)';
	const live = $derived(pickable(rooms));
	const joined = $derived(new Set(session ? roomsOf(rooms, session).map((r) => r.id) : current ? [current] : []));
	const filtered = $derived(
		query.trim()
			? live.filter((r) => r.name.toLowerCase().includes(query.trim().toLowerCase()))
			: live
	);
	const offerCreate = $derived(canCreate(rooms, query));

	async function load() {
		try {
			rooms = await listRooms();
		} catch (e) {
			toasts.error(errMessage(e));
		}
	}

	$effect(() => {
		void load();
		void loadCctuiverseConfig();
	});

	function submit() {
		const name = query.trim();
		if (!name) return;
		const hit = matchByName(rooms, name);
		onpick(hit ? { id: hit.id } : { name });
		query = '';
	}

	// The cascade reports what it did, so a pinned session that was left running
	// is visible instead of silently surviving an "archive the room" gesture.
	async function archive(room: Room) {
		const res = await setRoomArchived(room.id, true);
		if (res.skipped_pinned > 0) {
			toasts.info(m.rooms_archive_skipped_pinned({ count: res.skipped_pinned }));
		}
	}

	async function house(action: () => Promise<unknown>) {
		await working.run(async () => {
			await action();
			await load();
		});
	}
</script>

<div class="menu">
	<form
		class="find"
		onsubmit={(e) => {
			e.preventDefault();
			submit();
		}}
	>
		<Input
			bind:value={query}
			size="sm"
			grow
			disabled={busy || working.on}
			placeholder={m.rooms_name_placeholder()}
			aria-label={m.rooms_name_label()}
			maxlength={60}
		/>
	</form>

	{#if offerCreate}
		<Button
			variant="ghost"
			size="sm"
			block
			style={ROW}
			disabled={busy || working.on}
			onclick={submit}
		>
			<span class="glyph" aria-hidden="true">+</span>
			<span class="rowname">{query.trim()}</span>
		</Button>
	{/if}

	{#each filtered as room (room.id)}
		<div class="row">
			{#if renaming === room.id}
				<Input
					bind:value={renameTo}
					size="sm"
					grow
					disabled={working.on}
					aria-label={m.rooms_name_label()}
					maxlength={60}
					onenter={() => {
						if (!renameTo.trim()) return;
						void house(() => renameRoom(room.id, renameTo.trim()));
						renaming = null;
					}}
					onkeydown={(e: KeyboardEvent) => {
						if (e.key === 'Escape') renaming = null;
					}}
				/>
			{:else}
				<Button
					variant={joined.has(room.id) ? 'primary' : 'ghost'}
					size="sm"
					block
					style={ROW}
					disabled={busy || working.on}
					onclick={() => onpick({ id: room.id })}
				>
					<span class="glyph" aria-hidden="true">{joined.has(room.id) ? '✓' : '◎'}</span>
					<span class="rowname">{room.name}</span>
					<Badge size="xs" title={m.rooms_post_reaches({ count: postReaches(room) })}>{m.rooms_members_of({ count: room.members.length, max: room.max_members })}</Badge>
					{#if remoteMembers(room).length > 0}
						<Badge size="xs" title={m.cctuiverse_external_title()}>
							{m.cctuiverse_external_count({ count: remoteMembers(room).length })}
						</Badge>
					{/if}
				</Button>
				{#if onadd && joined.size > 0 && !joined.has(room.id)}
					<IconButton
						icon="plus"
						label={m.rooms_also_join()}
						inline
						size={13}
						disabled={busy || working.on}
						data-room-add={room.id}
						onclick={() => house(async () => onadd?.(room.id))}
					/>
				{:else if onleave && joined.size > 1 && joined.has(room.id)}
					<IconButton
						icon="x"
						label={m.rooms_leave_one()}
						inline
						size={13}
						disabled={busy || working.on}
						data-room-leave={room.id}
						onclick={() => house(async () => onleave?.(room.id))}
					/>
				{/if}
				{#if cctuiverseConfig.enabled}
					<IconButton
						icon="link"
						label={m.cctuiverse_menu_invite_room()}
						inline
						size={13}
						disabled={working.on}
						onclick={() => (inviting = room)}
					/>
				{/if}
				<IconButton
					icon="edit"
					label={m.rooms_rename()}
					inline
					size={13}
					disabled={working.on}
					onclick={() => {
						renaming = room.id;
						renameTo = room.name;
					}}
				/>
				<IconButton
					icon="archive"
					label={m.rooms_archive()}
					inline
					size={13}
					disabled={working.on}
					onclick={() => (archiving = room)}
				/>
				<IconButton
					icon="trash"
					label={m.rooms_delete()}
					inline
					hoverDanger
					size={13}
					disabled={working.on}
					onclick={() => house(() => deleteRoom(room.id))}
				/>
			{/if}
		</div>
		{#if cctuiverseConfig.enabled}
			<div class="links">
				<CctuiverseLinkChips target={{ room: room.id }} />
			</div>
		{/if}
	{/each}

	{#if filtered.length === 0 && !offerCreate}
		<EmptyState title={m.rooms_none()} />
	{/if}

	{#if onclear && (current || joined.size > 0)}
		<Button
			variant="ghost"
			size="sm"
			block
			style={ROW}
			disabled={busy || working.on}
			onclick={onclear}
		>
			<span class="glyph" aria-hidden="true">×</span>
			<span class="rowname">{m.rooms_clear()}</span>
		</Button>
	{/if}

	<Text size="xs" tone="muted">{m.rooms_menu_hint()}</Text>
</div>

{#if inviting}
	<CctuiverseInviteModal
		target={{ room: inviting.id }}
		defaultLabel={inviting.name}
		onclose={() => (inviting = null)}
	/>
{/if}

{#if archiving}
	{@const count = archivableMembers(archiving, rooms).length}
	<ConfirmModal
		open
		tone="danger"
		title={m.rooms_archive()}
		message={count === 0
			? m.rooms_archive_confirm_empty({ room: archiving.name })
			: m.rooms_archive_confirm({ room: archiving.name, count })}
		confirmLabel={m.rooms_archive()}
		onconfirm={() => {
			const target = archiving;
			archiving = null;
			if (target) void house(() => archive(target));
		}}
		oncancel={() => (archiving = null)}
	/>
{/if}

<style>
	.menu {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		min-width: 14rem;
	}
	.find {
		display: flex;
	}
	.row {
		display: flex;
		gap: var(--sp-1);
		align-items: center;
		min-width: 0;
	}
	.links {
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-1);
		padding-left: var(--sp-4);
	}
	.glyph {
		flex: none;
		width: 1em;
		text-align: center;
	}
	.rowname {
		min-width: 0;
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}
</style>
