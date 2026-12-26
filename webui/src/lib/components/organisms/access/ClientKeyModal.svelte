<script lang="ts">
	import type { ClientKeySpec } from '@bindings/ClientKeySpec';
	import { Button, Field, Input, Modal, Select, Text, Textarea } from '@dorsk/tsumikit';
	import { useMachines, useProfiles } from '#lib/queries/index.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { badTool, toolList, toolWords } from './client-tools.ts';
	import { PURGE_HOURS, purgeAfter } from './client-purge.ts';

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
	let toolText = $state('');
	let purge = $state('');

	const dir = $derived(folder.trim().replace(/(.)\/$/, '$1'));
	const badFolder = $derived(dir !== '' && !/^\/[^/]/.test(dir));
	const tools = $derived(toolList(toolText));
	const wrongTool = $derived(badTool(tools));
	const ready = $derived(!!label.trim() && !!profile && !!machine && !!dir && !badFolder && !wrongTool);

	function save() {
		if (!ready) return;
		const ends = new Date(Date.now() + Number(days) * 86_400_000);
		const spec: ClientKeySpec = { profile_id: profile, machine_id: machine, working_dir: dir };
		const extras = {
			...(tools.length ? { allowed_tools: tools } : {}),
			...(purge ? { delete_after_hours: Number(purge) } : {})
		};
		onsave(label.trim(), { ...spec, ...extras }, ends);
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
			<Field
				label={m.client_tools()}
				hint={m.client_tools_help()}
				error={wrongTool ? m.client_tools_bad({ tool: wrongTool }) : undefined}
			>
				<Textarea mono rows={2} placeholder="mcp__kestrel__turn" bind:value={toolText} />
			</Field>
			{#if tools.length && !wrongTool}
				<Text as="p" size="sm" tone="warn" data-part="tools-in-words"
					>{m.client_tools_says({ tools: tools.map(toolWords).join(', ') })}</Text
				>
			{/if}
			<Field label={m.client_key_expiry()}>
				<Select bind:value={days}>
					{#each DAYS as d (d)}<option value={String(d)}>{m.client_key_days({ count: d })}</option>{/each}
				</Select>
			</Field>
			<Field label={m.client_purge_field()} hint={m.client_purge_new_help()}>
				<Select bind:value={purge}>
					<option value="">{m.client_purge_never()}</option>
					{#each PURGE_HOURS as h (h)}<option value={String(h)}>{purgeAfter(h)}</option>{/each}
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
