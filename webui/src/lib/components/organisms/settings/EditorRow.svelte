<script lang="ts">
	// A complex editor as one summary row: the current state in the help line,
	// "Edit →" opens the editor in a sheet. While closed the editor stays mounted
	// in a hidden stash inside the row, so the settings filter still matches the
	// row on any label the editor holds.
	import type { Snippet } from 'svelte';
	import { Button, Modal } from '@dorsk/tsumikit';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let {
		label,
		help,
		info,
		title,
		action,
		server = false,
		admin = false,
		open = $bindable(false),
		size = 'lg',
		journey,
		journeyKey,
		children
	}: {
		label: string;
		/** The editor's current state, one line. */
		help?: string;
		info?: string;
		/** Sheet title; the row label by default. */
		title?: string;
		/** Button text; "Edit →" by default. */
		action?: string;
		server?: boolean;
		admin?: boolean;
		open?: boolean;
		size?: 'md' | 'lg' | 'xl';
		journey?: string;
		journeyKey?: string;
		children: Snippet;
	} = $props();
</script>

<SettingRow {label} {help} {info} {server} {admin} {journey} {journeyKey} selfLabelled inline>
	<Button
		size="sm"
		variant="default"
		aria-label={m.settings_sheet_edit_named({ name: label })}
		aria-haspopup="dialog"
		data-editor-open
		onclick={() => (open = true)}
	>
		{action ?? m.settings_sheet_edit()}
	</Button>
	{#if !open}
		<div hidden data-editor-stash>{@render children()}</div>
	{/if}
</SettingRow>

{#if open}
	<Modal title={title ?? label} {size} onclose={() => (open = false)}>
		{#snippet body()}
			<div class="sheet" data-editor-sheet>{@render children()}</div>
		{/snippet}
		{#snippet footer()}
			<Button onclick={() => (open = false)}>{m.settings_sheet_done()}</Button>
		{/snippet}
	</Modal>
{/if}

<style>
	.sheet {
		display: grid;
		gap: var(--sp-4);
		min-width: 0;
	}
</style>
