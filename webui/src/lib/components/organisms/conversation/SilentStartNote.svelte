<script lang="ts">
	import type { AgentEvent } from '@bindings/AgentEvent';
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { Button, Card, Text } from '@dorsk/tsumikit';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { useMachineResources } from '#lib/queries/index.ts';
	import { SILENT_AFTER_MS, silentSince, type StartedSession } from './silentStart';

	let {
		session,
		events,
		loaded,
		asked,
		onopenterminal
	}: {
		session: StartedSession & Pick<SessionListItem, 'machine_id'>;
		/** The transcript unfiltered: a hidden line is a sign of life too. */
		events: readonly AgentEvent[];
		loaded: boolean;
		asked: boolean;
		onopenterminal?: () => void;
	} = $props();

	const since = $derived(loaded && !asked ? silentSince(session, events) : null);
	const due = $derived(since !== null && clockNow(5_000) - since >= SILENT_AFTER_MS);
	const machines = useMachineResources(() => due);
	const connected = $derived(
		machines.data?.some((r) => r.machine_id === session.machine_id && r.connected) ?? false
	);
</script>

{#if due && connected}
	<Card tone="attention" padding="sm" gap="var(--sp-2)" role="status" data-testid="silent-start">
		<Text as="p">{m.conversation_silent_start()}</Text>
		{#if onopenterminal}
			<div class="acts">
				<Button variant="ghost" onclick={onopenterminal}>{m.trust_open_terminal()}</Button>
			</div>
		{/if}
	</Card>
{/if}

<style>
	.acts {
		display: flex;
		justify-content: flex-end;
	}
</style>
