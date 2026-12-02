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
		box?: 'sm' | 'md';
		label: string;
		open?: boolean;
		children: Snippet;
		[attr: `data-${string}`]: unknown;
	} = $props();

	const R = 5;
	const C = 2 * Math.PI * R;
	const modelText = $derived(model ? modelShort(model) : null);
	const showModel = $derived(!brief && (!!modelText || !!effort));
	const showCost = $derived(!brief && !!cost);
	const fill = $derived(context?.fill ?? null);
	const tone = $derived(fill === null ? 'ok' : fill >= 0.9 ? 'danger' : fill >= 0.7 ? 'warn' : 'ok');
</script>

<Popover
	{label}
	placement="bottom-end"
	pill
	bind:open
	style="height:var(--box-{box});min-height:var(--box-{box});padding:0 var(--sp-2);border-color:var(--border);background:var(--bg-elevated-2)"
	panelStyle="min-width: min(19rem, calc(100vw - 2 * var(--sp-3))); max-width: min(26rem, calc(100vw - 2 * var(--sp-3)))"
	{...rest}
>
	{#snippet trigger()}
		<span class="pp" data-testid="provider-pill">
			<AdapterIcon {adapter} size={16} />
			{#if showModel}
				<span class="pp-model" data-testid="provider-pill-model"
					>{modelText ?? ''}{#if effort}<span class="pp-effort">{`${modelText ? ' · ' : ''}${effort}`}</span>{/if}</span
				>
			{/if}
			{#if context}
				<span class="pp-ctx tone-{tone}" data-testid="provider-pill-context">
					{#if fill !== null}
						<svg class="ring" viewBox="0 0 14 14" width="14" height="14" aria-hidden="true">
							<circle cx="7" cy="7" r={R} class="track" />
							<circle cx="7" cy="7" r={R} class="arc" stroke-dasharray="{fill * C} {C}" />
						</svg>
					{/if}
					<span class="pp-num">{context.text}</span>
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
		stroke-width: 2;
	}
	.ring .track {
		stroke: var(--border);
	}
	.ring .arc {
		stroke: var(--text-muted);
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
