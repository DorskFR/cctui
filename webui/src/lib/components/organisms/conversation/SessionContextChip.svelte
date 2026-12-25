<script lang="ts">
	import { Icon, Popover } from '@dorsk/tsumikit';
	import { useSessionContext } from '#lib/queries/index.ts';
	import SessionContextPanel from './SessionContextPanel.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let {
		sessionId,
		canAttach,
		style = ''
	}: { sessionId: string; canAttach: boolean; style?: string } = $props();

	const ctx = useSessionContext(() => sessionId);
	const rules = $derived(ctx.data?.rules.length ?? 0);
	const memories = $derived(ctx.data?.memories.length ?? 0);
</script>

{#if !ctx.isError}
	<Popover
		label={m.conversation_context_aria()}
		placement="bottom-end"
		variant="toggle"
		{style}
		panelStyle="width: min(22rem, calc(100vw - 2 * var(--sp-3)))"
		data-journey="session-context"
	>
		{#snippet trigger()}
			<span class="face" style="margin-block:0">
				<Icon name="book" size={12} style="margin:0" />
				<span class="wide">{m.conversation_context_chip({ rules, memories })}</span><span class="narrow cnt"
					>{rules + memories}</span
				>
			</span>
		{/snippet}
		<SessionContextPanel {sessionId} attached={ctx.data} {canAttach} />
	</Popover>
{/if}

<style>
	.face {
		display: flex;
		align-items: center;
		gap: var(--sp-1);
	}
	.narrow {
		display: none;
	}
	@container drawer-toolbar (max-width: 1260px) {
		.wide {
			display: none;
		}
		.narrow {
			display: inline;
		}
	}
	@container drawer-toolbar (max-width: 420px) {
		.cnt {
			display: none;
		}
	}
</style>
