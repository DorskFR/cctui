<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { AdapterId } from '@bindings/AdapterId';
	import { Popover } from '@dorsk/tsumikit';
	import AdapterIcon from '#lib/components/atoms/AdapterIcon.svelte';
	import { modelShort } from '#lib/format.ts';

	let {
		adapter,
		model = null,
		effort = null,
		context = null,
		cost = null,
		brief = false,
		ringOnly = false,
		box = 'md',
		label,
		open = $bindable(false),
		children,
		...rest
	}: {
		adapter: AdapterId | null;
		model?: string | null;
		effort?: string | null;
		/** `fill` is 0..1 of the window, null when the window is unknown; `text`
		 *  is what the pill prints (a percentage, else a token count). */
		context?: { fill: number | null; text: string } | null;
		cost?: string | null;
		/** Logo and context only, for a narrow header. */
		brief?: boolean;
		/** On a phone the context ring stands for the pill; the logo and the
		 *  percentage are in the popover. Without a known window it stays brief. */
		ringOnly?: boolean;
		box?: 'sm' | 'md';
		label: string;
		open?: boolean;
		children: Snippet;
		[attr: `data-${string}`]: unknown;
	} = $props();

	const R = 5.5;
	const C = 2 * Math.PI * R;
	/** Smallest arc drawn, so a nearly empty window still reads as a meter. */
	const MIN_ARC = 0.12;
	const modelText = $derived(model ? modelShort(model) : null);
	const showModel = $derived(!brief && (!!modelText || !!effort));
	const showCost = $derived(!brief && !!cost);
	const fill = $derived(context?.fill ?? null);
	const ring = $derived(ringOnly && fill !== null);
	const name = $derived(ring && context ? `${label}, ${context.text}` : label);
	const arc = $derived(fill === null ? 0 : Math.max(MIN_ARC, Math.min(1, fill)));
	const tone = $derived(fill === null ? 'ok' : fill >= 0.9 ? 'danger' : fill >= 0.7 ? 'warn' : 'ok');
</script>

<Popover
	label={name}
	placement="bottom-end"
	pill
	bind:open
	style="height:var(--box-{box});min-height:var(--box-{box});min-width:var(--box-{box});padding:0 {ring ? 'var(--sp-1)' : 'var(--sp-2)'};border-color:var(--border);background:var(--bg-elevated-2)"
	panelStyle="width: min(24rem, calc(100vw - 12px)); max-width: none; padding: var(--sp-2) var(--sp-3)"
	{...rest}
>
	{#snippet trigger()}
		<span class="pp" data-testid="provider-pill">
			{#if !ring}<AdapterIcon {adapter} size={16} />{/if}
			{#if showModel}
				<span class="pp-model" data-testid="provider-pill-model"
					>{modelText ?? ''}{#if effort}<span class="pp-effort">{`${modelText ? ' · ' : ''}${effort}`}</span>{/if}</span
				>
			{/if}
			{#if context}
				<span class="pp-ctx tone-{tone}" data-testid="provider-pill-context">
					{#if fill !== null}
						<svg class="ring" viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
							<circle cx="8" cy="8" r={R} class="track" />
							<circle cx="8" cy="8" r={R} class="arc" stroke-dasharray="{arc * C} {C}" />
						</svg>
					{/if}
					{#if !ring}<span class="pp-num">{context.text}</span>{/if}
				</span>
			{/if}
			{#if showCost}
				<span class="pp-cost pp-num" data-testid="provider-pill-cost">{cost}</span>
			{/if}
		</span>
	{/snippet}
	{@render children()}
</Popover>

<style>
	.pp {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1-5);
		min-width: 0;
		font-size: var(--fs-xs);
		line-height: 1;
		white-space: nowrap;
		color: var(--text-muted);
	}
	.pp-model {
		min-width: 0;
		max-width: 12rem;
		overflow: hidden;
		text-overflow: ellipsis;
		font-family: var(--font-mono);
		color: var(--text);
	}
	.pp-effort {
		color: var(--text-muted);
	}
	.pp-ctx {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
	}
	.pp-num {
		font-variant-numeric: tabular-nums;
	}
	.ring {
		flex: none;
		transform: rotate(-90deg);
	}
	.ring circle {
		fill: none;
		stroke-width: 2.5;
	}
	.ring .track {
		stroke: color-mix(in srgb, var(--text-muted) 35%, transparent);
	}
	.ring .arc {
		stroke: var(--accent);
		stroke-linecap: round;
	}
	.tone-warn .arc {
		stroke: var(--warn);
	}
	.tone-danger .arc {
		stroke: var(--danger);
	}
	.tone-danger .pp-num {
		color: var(--danger);
	}
</style>
