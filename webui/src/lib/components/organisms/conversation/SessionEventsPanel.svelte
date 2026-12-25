<script lang="ts">
	import type { EventPage } from '@bindings/EventPage';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { Disclosure, Text } from '@dorsk/tsumikit';
	import EventRow from '../events/EventRow.svelte';
	import StripHeader from './StripHeader.svelte';
	import { qk, useSessionEvents } from '#lib/queries/index.ts';
	import { mergeLive, sessionIdOf } from '#lib/events.ts';
	import { ws } from '#lib/ws.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { sessionId }: { sessionId: string } = $props();

	let open = $state(false);
	const events = useSessionEvents(
		() => sessionId,
		() => open
	);
	const qc = useQueryClient();
	const rows = $derived(events.data?.events ?? []);
	const last = $derived(rows[0] ?? null);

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

<div class="events" data-journey="session-events">
	<Disclosure chevron="start" size="compact" bind:open>
		{#snippet header()}
			<StripHeader
				title={m.events_panel_heading()}
				count={open && rows.length ? rows.length : undefined}
				now={open && rows.length ? undefined : last?.summary}
			/>
		{/snippet}
		{#if open}
			{#if events.isPending}
				<div class="pad"><Text size="xs" tone="faint">{m.common_loading()}</Text></div>
			{:else if events.isError}
				<div class="pad"><Text size="xs" tone="danger">{m.events_panel_error()}</Text></div>
			{:else if rows.length === 0}
				<div class="pad"><Text size="xs" tone="faint">{m.events_panel_empty()}</Text></div>
			{:else}
				<ul class="list">
					{#each rows as ev (ev.id)}
						<EventRow event={ev} compact />
					{/each}
				</ul>
			{/if}
		{/if}
	</Disclosure>
</div>

<style>
	.events {
		flex: none;
		min-width: 0;
		max-width: 100%;
		border-bottom: 1px solid var(--border-subtle, var(--border));
		font-size: var(--fs-xs);
		overflow: hidden;
	}
	.list {
		list-style: none;
		margin: 0;
		padding: 0 var(--sp-2) var(--sp-2) var(--sp-2);
		max-height: 32vh;
		overflow-y: auto;
		overflow-x: hidden;
	}
	.pad {
		padding: 0 var(--sp-3) var(--sp-2);
	}
</style>
