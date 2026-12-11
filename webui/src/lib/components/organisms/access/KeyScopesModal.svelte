<script lang="ts">
	import { untrack } from 'svelte';
	import { Button, Field, Input, Modal, Switch, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { ALL_SCOPES, type ScopeName } from './access.logic';

	const describe: Record<ScopeName, () => string> = {
		read: m.access_scope_desc_read,
		spawn: m.access_scope_desc_spawn,
		dispatch: m.access_scope_desc_dispatch,
		enroll: m.access_scope_desc_enroll,
		admin: m.access_scope_desc_admin
	};

	let {
		title,
		label: initialLabel = '',
		scopes: initialScopes = ['read'],
		ceiling,
		help: helpText,
		withLabel = false,
		saveLabel = m.common_save(),
		onsave,
		onclose
	}: {
		title: string;
		label?: string | null;
		scopes?: readonly string[];
		/** Scopes the owner may delegate; anything outside stays disabled. */
		ceiling: ReadonlySet<string>;
		help?: string;
		withLabel?: boolean;
		saveLabel?: string;
		onsave: (label: string | null, scopes: string[]) => void;
		onclose: () => void;
	} = $props();

	const help = $derived(helpText ?? m.access_key_scopes_help());
	let label = $state(untrack(() => initialLabel) ?? '');
	let picked = $state(
		new Set<ScopeName>((untrack(() => initialScopes) as ScopeName[]).filter((s) => untrack(() => ceiling).has(s)))
	);

	function toggle(s: ScopeName) {
		const next = new Set(picked);
		if (next.has(s)) next.delete(s);
		else next.add(s);
		picked = next;
	}
	function save() {
		onsave(label.trim() || null, [...picked]);
		onclose();
	}
</script>

<Modal {title} size="sm" {onclose}>
	{#snippet body()}
		{#if withLabel}
			<Field label={m.users_field_label_optional()}>
				<Input mono placeholder={m.users_label_optional_placeholder()} bind:value={label} />
			</Field>
		{/if}
		<Text as="p" size="sm" tone="faint">{help}</Text>
		<div class="scopes">
			{#each ALL_SCOPES as s (s)}
				{@const allowed = ceiling.has(s)}
				<div
					class="scope-row"
					class:out-of-ceiling={!allowed}
					title={allowed ? m.users_scope_grant({ scope: s }) : m.users_scope_not_in_ceiling()}
				>
					<span class="scope-name">
						<Text as="span" size="sm" variant="code">{s}</Text>
						<Text as="span" size="xs" tone="faint">{describe[s]()}</Text>
					</span>
					<Switch
						bind:checked={() => picked.has(s), () => toggle(s)}
						label={s}
						disabled={!allowed}
					/>
				</div>
			{/each}
		</div>
	{/snippet}
	{#snippet footer()}
		<Button onclick={onclose}>{m.common_cancel()}</Button>
		<Button variant="primary" disabled={picked.size === 0} onclick={save}>{saveLabel}</Button>
	{/snippet}
</Modal>

<style>
	.scopes {
		display: flex;
		flex-direction: column;
		margin-top: var(--sp-2);
	}
	.scope-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-3);
		padding: var(--sp-2) 0;
		border-bottom: 1px solid var(--border);
	}
	.scope-row:last-child {
		border-bottom: 0;
	}
	.out-of-ceiling {
		opacity: 0.5;
	}
	.scope-name {
		min-width: 0;
		display: flex;
		flex-direction: column;
	}
</style>
