<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { Badge, Icon, Menu, Text, relativeTime, type MenuItem } from '@dorsk/tsumikit';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { useSessionThread } from '#lib/queries/index.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { threadEntries, type ThreadEntry } from './thread';

	let {
		session,
		box = 'md',
		onjump
	}: {
		session: SessionListItem;
		box?: 'xs' | 'sm' | 'md';
		/** Scrolls to a session already in the pane's thread; false → navigate. */
		onjump?: (sessionId: string) => boolean;
	} = $props();

	const thread = useSessionThread(
		() => session.id,
		() => session.next_session_id ?? null
	);
	const entries = $derived(
		threadEntries(session, thread.data?.sessions, {
			previous: m.drawer_thread_previous(),
			next: m.drawer_thread_next()
		})
	);
	const byLabel = $derived(new Map(entries.map((e) => [e.label, e])));
	const items = $derived<MenuItem[]>(
		entries.map((e) => ({
			label: e.label,
			content: row,
			attrs: e.current ? { 'aria-current': 'page' } : {},
			onselect: () => {
				if (onjump?.(e.id)) return;
				if (!e.current) void goto(sessionHref(e.id), { replace: true, state: page.state });
			}
		}))
	);
</script>

{#snippet row(item: MenuItem)}
	{@const e = byLabel.get(item.label) as ThreadEntry}
	{#if e.tree}<span class="tree" aria-hidden="true">{e.tree}</span>{/if}
	<Text weight={e.current ? 'bold' : 'normal'} truncate>{e.title}</Text>
	{#if e.at}<Badge size="xs" border={false}>{relativeTime(e.at, undefined, false, true)}</Badge>{/if}
{/snippet}

{#if entries.length > 0}
	<span class="thread" data-journey="head-thread">
		<Menu label={m.drawer_thread_menu()} {items} placement="bottom-start" {box} variant="ghost">
			{#snippet trigger()}<Icon name="list" size={box === 'xs' ? 14 : 18} />{/snippet}
		</Menu>
	</span>
{/if}

<style>
	.thread {
		display: inline-flex;
		flex: none;
	}
	.tree {
		flex: none;
		font-family: var(--font-mono);
		white-space: pre;
		color: var(--text-muted);
	}
</style>
