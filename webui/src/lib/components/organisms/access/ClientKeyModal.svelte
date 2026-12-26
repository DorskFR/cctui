<script lang="ts">
	import type { ClientKeySpec } from '@bindings/ClientKeySpec';
	import { Button, Field, Input, Modal, Select, Text } from '@dorsk/tsumikit';
	import { useMachines, useProfiles } from '#lib/queries/index.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		userId,
		onsave,
		onclose
	}: {
		/** The signed-in person: a key is bound to a profile of its owner. */
		userId: string;
		onsave: (label: string, client: ClientKeySpec, expires: Date) => void;
		onclose: () => void;
	} = $props();

	const DAYS = [30, 90, 365];

	const profiles = useProfiles();
	const machines = useMachines(
		() => userId,
		() => true
	);
	const hosts = $derived((machines.data ?? []).filter((h) => h.kind === 'persistent' && !h.revoked_at));

	let label = $state('');
	let profile = $state('');
	let machine = $state('');
	let folder = $state('');
	let days = $state('90');

	const dir = $derived(folder.trim().replace(/(.)\/$/, '$1'));
	const badFolder = $derived(dir !== '' && !/^\/[^/]/.test(dir));
	const ready = $derived(!!label.trim() && !!profile && !!machine && !!dir && !badFolder);

	function save() {
		if (!ready) return;
		const ends = new Date(Date.now() + Number(days) * 86_400_000);
		onsave(label.trim(), { profile_id: profile, machine_id: machine, working_dir: dir }, ends);
		onclose();
	}
</script>

<Modal title={m.client_key_title()} size="sm" {onclose}>
	{#snippet body()}
		<div class="fields">
			<Text as="p" size="sm" tone="muted">{m.client_key_help()}</Text>
			<Field label={m.client_key_name()}>
				<Input placeholder={m.client_key_name_placeholder()} bind:value={label} />
			</Field>
			<Field label={m.client_key_profile()} hint={m.client_key_profile_help()}>
				<Select bind:value={profile}>
					<option value="" disabled>{m.client_key_choose()}</option>
					{#each profiles.data ?? [] as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
				</Select>
			</Field>
			<Field label={m.client_key_machine()}>
				<Select bind:value={machine}>
					<option value="" disabled>{m.client_key_choose()}</option>
					{#each hosts as h (h.id)}<option value={h.id}>{h.display_name ?? h.name}</option>{/each}
				</Select>
			</Field>
			<Field
				label={m.client_key_folder()}
				hint={m.client_key_folder_help()}
				error={badFolder ? m.client_key_folder_bad() : undefined}
			>
				<Input mono placeholder="/home/me/project" bind:value={folder} />
			</Field>
			<Field label={m.client_key_expiry()}>
				<Select bind:value={days}>
					{#each DAYS as d (d)}<option value={String(d)}>{m.client_key_days({ count: d })}</option>{/each}
				</Select>
			</Field>
		</div>
	{/snippet}
	{#snippet footer()}
		<Button onclick={onclose}>{m.common_cancel()}</Button>
		<Button variant="primary" disabled={!ready} onclick={save}>{m.client_key_make()}</Button>
	{/snippet}
</Modal>

<style>
	.fields {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
</style>
