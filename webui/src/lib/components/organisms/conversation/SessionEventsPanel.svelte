<script lang="ts">
	import type { EventPage } from '@bindings/EventPage';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { Text } from '@dorsk/tsumikit';
	import EventRow from '../events/EventRow.svelte';
	import { qk, useSessionEvents } from '#lib/queries/index.ts';
	import { mergeLive, sessionIdOf } from '#lib/events.ts';
	import { ws } from '#lib/ws.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { sessionId, id }: { sessionId: string; id?: string } = $props();

	const events = useSessionEvents(
		() => sessionId,
		() => true
	);
	const qc = useQueryClient();
	const rows = $derived(events.data?.events ?? []);

	$effect(() =>
		ws.onEvent((ev) => {
			if (sessionIdOf(ev) !== sessionId) return;
			qc.setQueryData<EventPage>(
				qk.sessionEvents(sessionId),
				(old) => old && { ...old, events: mergeLive(old.events, ev) }
			);
		})
	);
</script>

<section class="events" {id} aria-label={m.events_panel_heading()} data-journey="session-events">
	{#if events.isPending}
		<Text size="xs" tone="faint">{m.common_loading()}</Text>
	{:else if events.isError}
		<Text size="xs" tone="danger">{m.events_panel_error()}</Text>
	{:else if rows.length === 0}
		<Text size="xs" tone="faint">{m.events_panel_empty()}</Text>
	{:else}
		<ul class="list">
			{#each rows as ev (ev.id)}
				<EventRow event={ev} compact />
			{/each}
		</ul>
	{/if}
</section>

<style>
	.events {
		flex: none;
		min-width: 0;
		max-width: 100%;
		max-height: 32vh;
		overflow-x: hidden;
		overflow-y: auto;
		overscroll-behavior: contain;
		padding: var(--sp-1) var(--sp-2);
		border-top: 1px solid var(--border-subtle, var(--border));
		font-size: var(--fs-xs);
	}
	.list {
		list-style: none;
		margin: 0;
		padding: 0;
	}
</style>
