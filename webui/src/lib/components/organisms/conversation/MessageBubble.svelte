<script lang="ts" module>
	import type { Line } from './types';

	/** The role colour a badge next to the bubble takes as `--bc`. */
	export function roleColor(role: Line['role'] | string, mcp = false): string {
		if (mcp) return 'var(--role-mcp)';
		switch (role) {
			case 'user':
			case 'assistant':
			case 'thinking':
			case 'system':
			case 'peer':
			case 'poll':
			case 'context':
				return `var(--role-${role})`;
			case 'tool':
			case 'result':
				return 'var(--role-tool)';
			case 'marker':
				return 'var(--text-faint)';
			default:
				return 'var(--text-muted)';
		}
	}
</script>

<script lang="ts">
	// A message body as the conversation drawer draws it: rendered markdown, or
	// highlighted code for tool calls and results, tinted by role.
	import { Button } from '@dorsk/tsumikit';
	import { untrack } from 'svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { getBubbleExpansions } from './scroll.svelte';
	import './bubble.css';

	let {
		role,
		mcp = false,
		html,
		htmlCode,
		text,
		tinted = false,
		pending = false,
		queued = false,
		failed = false,
		cancelled = false,
		degraded = false,
		unclamped = false
	}: {
		role: Line['role'] | string;
		mcp?: boolean;
		html?: string;
		htmlCode?: string;
		text?: string;
		/** Settings › Sessions "role-tinted background". */
		tinted?: boolean;
		pending?: boolean;
		queued?: boolean;
		failed?: boolean;
		cancelled?: boolean;
		/** Runaway output was elided from this message. */
		degraded?: boolean;
		unclamped?: boolean;
	} = $props();

	const clampable = $derived(role === 'assistant' && !unclamped);
	let el = $state<HTMLElement>();
	const expansions = getBubbleExpansions();
	const seq = $derived.by(() => {
		const raw = el?.closest<HTMLElement>('[data-seq]')?.dataset.seq;
		return raw ? Number(raw) : undefined;
	});
	let localExpanded = $state(false);
	const expanded = $derived(seq !== undefined && expansions ? expansions.isOpen(seq) : localExpanded);
	function setExpanded(open: boolean) {
		if (seq !== undefined && expansions) expansions.set(seq, open);
		else localExpanded = open;
	}
	// The newest reply is drawn whole; when the next one arrives it would clamp
	// under a reader scrolled up into it, so it opens instead.
	let wasUnclamped = untrack(() => unclamped);
	$effect.pre(() => {
		const now = unclamped;
		if (wasUnclamped && !now && untrack(() => expansions?.reading() ?? false)) untrack(() => setExpanded(true));
		wasUnclamped = now;
	});
	function clampPx(): number {
		const rem = Number.parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
		return Math.min(36 * rem, 0.7 * window.innerHeight);
	}
	let overflows = $state(false);
	$effect(() => {
		void html;
		if (!clampable || !el) {
			overflows = false;
			return;
		}
		overflows = expanded ? el.scrollHeight > clampPx() + 1 : el.scrollHeight > el.clientHeight + 1;
	});
</script>

{#if html}
	<div
		class="bubble {role}"
		class:mcp
		class:tinted
		class:pending
		class:queued
		class:failed
		class:cancelled
		class:clamped={clampable && !expanded}
		class:cut={overflows && !expanded}
		bind:this={el}
	>
		{@html html}
	</div>
	{#if overflows}
		<Button
			variant="link"
			size="sm"
			shrink={false}
			style="margin-top:2px;color:var(--role-assistant)"
			aria-expanded={expanded}
			data-bubble-toggle
			onclick={() => setExpanded(!expanded)}
		>
			{expanded ? m.conversation_show_less() : m.conversation_show_more()}
		</Button>
	{/if}
{:else if htmlCode}
	<pre class="bubble mono code {role}" class:mcp class:tinted class:pending class:queued class:failed class:cancelled>{@html htmlCode}</pre>
{:else if text}
	<pre class="bubble mono code {role}" class:mcp class:tinted class:pending class:queued class:failed class:cancelled>{text}</pre>
{/if}
{#if degraded}
	<span class="degraded" title={m.degraded_output_trimmed_title()}>{m.degraded_output_trimmed()}</span>
{/if}

<style>
	/* Opt-in (Settings › Sessions): the whole bubble background takes the
	   role colour, on top of the rails below. Mixed into --bg-elevated so it
	   follows light and dark themes alike; user/system go a step stronger
	   than their always-on tint so they still stand apart. */
	.bubble.tinted.assistant {
		background: color-mix(in srgb, var(--role-assistant) 11%, var(--bg-elevated));
	}
	.bubble.tinted.tool,
	.bubble.tinted.result {
		background: color-mix(in srgb, var(--role-tool) 11%, var(--bg-elevated));
	}
	.bubble.tinted.mcp {
		background: color-mix(in srgb, var(--role-mcp) 11%, var(--bg-elevated));
	}
	.bubble.tinted.user {
		background: color-mix(in srgb, var(--role-user) 22%, var(--bg-elevated));
	}
	.bubble.tinted.system {
		background: color-mix(in srgb, var(--role-system) 20%, var(--bg-elevated));
	}
	/* Uniform role tints — all via --role-* tokens. */
	.bubble.user {
		background: color-mix(in srgb, var(--role-user) 14%, var(--bg-elevated));
	}
	.bubble.assistant {
		border-left: 2px solid color-mix(in srgb, var(--role-assistant) 55%, transparent);
	}
	.bubble.assistant.clamped {
		max-height: min(36rem, 70vh);
		overflow: hidden;
	}
	.bubble.assistant.cut {
		mask-image: linear-gradient(to bottom, black calc(min(36rem, 70vh) - 4rem), transparent);
	}
	/* System/agent-directed messages (harness wake-ups, task notifications,
	   injected reminders) — purple, distinct from the green user bubbles so
	   they don't read as something the human typed. */
	.bubble.system {
		background: color-mix(in srgb, var(--role-system) 12%, var(--bg-elevated));
	}
	.bubble.peer {
		background: color-mix(in srgb, var(--role-peer) 12%, var(--bg-elevated));
	}
	.bubble.poll {
		background: color-mix(in srgb, var(--role-poll) 12%, var(--bg-elevated));
	}
	/* Optimistic reply: muted/amber until the agent acknowledges, then it
	   settles into the regular green user tint above. */
	.bubble.user.pending {
		background: color-mix(in srgb, var(--warn) 10%, var(--bg-elevated));
		opacity: 0.85;
	}
	.bubble.user.queued {
		background: color-mix(in srgb, var(--role-queued) 12%, var(--bg-elevated));
	}
	.bubble.user.cancelled {
		opacity: 0.6;
		text-decoration: line-through;
	}
	/* Failed send: the bubble goes red and a Retry control appears. */
	.bubble.user.failed {
		background: color-mix(in srgb, var(--danger) 12%, var(--bg-elevated));
		border-color: color-mix(in srgb, var(--danger) 50%, transparent);
	}
	.bubble.tool,
	.bubble.result {
		background: var(--bg-elevated-2);
		border-left: 2px solid color-mix(in srgb, var(--role-tool) 55%, transparent);
	}
	.bubble.tool.mcp {
		border-left-color: color-mix(in srgb, var(--role-mcp) 60%, transparent);
	}
	.degraded {
		display: block;
		margin-top: 2px;
		color: var(--text-faint);
		font-size: calc(var(--fs-sm) - 0.0625rem);
		font-style: italic;
	}
	.code {
		white-space: pre-wrap;
		max-height: 22rem;
		overflow: auto;
		font-size: calc(var(--fs-sm) - 0.0625rem);
	}
</style>
