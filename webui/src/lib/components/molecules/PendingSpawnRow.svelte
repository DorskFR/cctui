<script lang="ts">
	import { IconButton, Spinner, Text } from '@dorsk/tsumikit';
	import type { PendingSpawn } from '#lib/pendingSpawns.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { spawn, ondismiss }: { spawn: PendingSpawn; ondismiss: (commandId: string) => void } = $props();

	const title = $derived(spawn.name.trim() || spawn.workingDir);
</script>

<div class="row" data-journey="pending-spawn">
	<Spinner size={14} label={m.spawn_pending_waiting()} />
	<span class="title" title={spawn.workingDir}>{title}</span>
	<Text size="xs" tone="faint" nowrap>{m.spawn_pending_short()}</Text>
	<IconButton icon="x" size={14} label={m.spawn_pending_dismiss()} onclick={() => ondismiss(spawn.commandId)} />
</div>

<style>
	.row {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-height: 2.125rem;
		padding: 0 var(--sp-2) 0 var(--sp-3);
		border-bottom: 1px solid var(--border);
	}
	.title {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		font-weight: var(--fw-semibold);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>
