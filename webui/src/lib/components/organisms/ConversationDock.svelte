<script lang="ts">
	// The conversation pinned to one edge of the Sessions screen (Settings ›
	// Sessions › Always-visible conversation panel), in place of the overlay
	// drawer. The list stays clickable beside it: picking another row swaps the
	// pane in place. `width` is whatever the layout reserved on this edge
	// (resolveDocks), so the two never drift apart; the grip on the inner edge
	// writes a new width back to the settings. With nothing open it keeps its
	// column and says so, rather than collapsing and reflowing the list.
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { Button, Text } from '@dorsk/tsumikit';
	import ConversationPane from './ConversationPane.svelte';
	import { crashText } from '#lib/crash.ts';
	import DockGrip from './DockGrip.svelte';
	import type { DockSide } from '#lib/dock.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		side,
		width,
		session,
		onclose,
		highlight = [],
		focusSeq = null,
		onNewFromScript,
		onFollowup,
		onNavigate
	}: {
		side: DockSide;
		width: string;
		/** The open session, or `null` for the empty column. */
		session: SessionListItem | null;
		onclose: () => void;
		highlight?: string[];
		focusSeq?: number | null;
		onNewFromScript?: (s: SessionListItem) => void;
		onFollowup?: (s: SessionListItem, instruction?: string, files?: File[]) => void;
		onNavigate?: (sessionId: string) => void;
	} = $props();
</script>

<aside
	class="dock"
	class:dock-left={side === 'left'}
	style:--conv-dock-w={width}
	aria-label={m.settings_group_conversation()}
	data-journey="conversation-dock"
>
	<DockGrip {side} onwidth={(px) => settings.setConversationDock({ width: px })} />
	{#if session}
		<!-- One pane per session: switching rows remounts it, so per-pane state
		     (terminal, plugin pane, scroll anchor) never leaks to the next one. -->
		{#key session.id}
			<svelte:boundary onerror={(e) => console.error('conversation dock crashed', e)}>
				<ConversationPane
					chrome="dock"
					{session}
					{onclose}
					{highlight}
					{focusSeq}
					{onNewFromScript}
					{onFollowup}
					{onNavigate}
				/>
				{#snippet failed(error, reset)}
					<div class="crashed" role="alert">
						<Text weight="medium">{m.conversation_crashed()}</Text>
						<pre class="crash-message">{crashText(error)}</pre>
						<Button onclick={reset}>{m.common_retry()}</Button>
					</div>
				{/snippet}
			</svelte:boundary>
		{/key}
	{:else}
		<div class="empty">
			<Text tone="muted">{m.conversation_dock_empty()}</Text>
		</div>
	{/if}
</aside>

<style>
	.dock {
		position: fixed;
		top: calc(var(--header-h) + var(--safe-top));
		bottom: var(--bottom-chrome, calc(var(--nav-h) + var(--safe-bottom)));
		right: 0;
		width: var(--conv-dock-w);
		display: flex;
		flex-direction: column;
		background: var(--bg);
		border-left: 1px solid var(--border);
		z-index: 4;
	}
	.dock.dock-left {
		right: auto;
		left: 0;
		border-left: 0;
		border-right: 1px solid var(--border);
	}
	.empty {
		flex: 1;
		display: flex;
		align-items: center;
		justify-content: center;
		padding: var(--sp-4);
		text-align: center;
	}
	.crashed {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: var(--sp-3);
		padding: var(--sp-4);
	}
	.crash-message {
		margin: 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		font-size: var(--fs-xs);
		color: var(--text-muted);
	}
</style>
