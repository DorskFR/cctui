<script lang="ts">
	import { CapBar, Input, Text, Timestamp } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { SLOT } from '#lib/components/atoms/InlineCode.svelte';
	import NumberInText from '#lib/components/molecules/NumberInText.svelte';
	import type { UsagePace } from '#lib/queries/index.ts';
	import { countdown, paceState, wallInMs } from '#lib/stats/accounts.ts';
	import {
		capFromBar,
		capToBar,
		isDenseWidth,
		paceOk,
		resetIn,
		resetInShort,
		USAGE_LABEL_W,
		USAGE_READOUT_W,
		usdPct,
		usdReadout
	} from './cap-bar.logic';
	import { UsageReadout } from './usage-readout.svelte';

	const uid = $props.id();

	// One usage window as a cap bar: consumption fill, draggable cap, readout.
	// The same component renders the read-only usage view (`oncapchange`
	// commits the drag) and the editor (`editable` adds the bypass input).
	let {
		label,
		utilization = null,
		amountUsd = null,
		resets = null,
		cap = $bindable(null),
		capUsd = $bindable(null),
		bypass = $bindable(null),
		paceCap = $bindable(null),
		editable = false,
		usd = false,
		pace = null,
		note = null,
		dense = null,
		oncapchange
	}: {
		label: string;
		/** 0–100 (may exceed); null ⇒ not currently reported. */
		utilization?: number | null;
		amountUsd?: number | null;
		resets?: string | null;
		cap?: number | null;
		capUsd?: number | null;
		bypass?: number | null;
		/** Max burn rate as a multiple of the window's linear budget; % windows only. */
		paceCap?: number | null;
		editable?: boolean;
		/** Dollar window: spend against a $ cap instead of % of a quota. */
		usd?: boolean;
		pace?: UsagePace | null;
		/** Extra reading appended to the row's tooltip (a pool's projection). */
		note?: string | null;
		/** Density decided by the list the row sits in; null ⇒ measured per row. */
		dense?: boolean | null;
		/** Commits a dragged cap; absent (and not `editable`) ⇒ the bar is read-only. */
		oncapchange?: (cap: number | null) => void;
	} = $props();

	const pct = $derived(
		usd
			? usdPct(amountUsd, capUsd)
			: utilization === null
				? null
				: Math.max(0, Math.min(100, Math.round(utilization)))
	);
	const now = Date.now();
	const resetText = $derived(usd || pct === null ? null : resetIn(resets, now));
	const resetShort = $derived(usd || pct === null ? null : resetInShort(resets, now));
	const readonly = $derived(usd || (!editable && !oncapchange));

	// One line per window: label | track | "69% · in 3h" with a live relative
	// Timestamp. Pace and the full countdown live in the row's tooltip; only a
	// burn (flame) earns a glyph.
	const readoutText = $derived.by(() => {
		if (usd) return usdReadout(amountUsd, capUsd) ?? m.softlimit_not_reported();
		if (pct === null) return m.softlimit_not_reported();
		return `${pct}%`;
	});
	const showReset = $derived(!usd && pct !== null && resetShort !== null);

	// The readout column is as wide as the widest readout stacked with this row,
	// so every track in a list ends at one x; when label, readout and a usable
	// track don't fit, the row stacks label and readout above a full-width track.
	// Measured rather than a media query — the stats panel is drag-resizable.
	let width = $state(0);
	let root = $state<HTMLElement | null>(null);
	let readoutEl = $state<HTMLElement | null>(null);
	const column = new UsageReadout();
	$effect(() => (root && readoutEl ? column.track(root, readoutEl) : undefined));
	const isDense = $derived(dense ?? isDenseWidth(width, column.px, column.rem));
	const readoutWidth = $derived(isDense ? 'auto' : column.px ? `${column.px}px` : USAGE_READOUT_W);

	let barCap: number | null = $derived(capToBar(cap));
	const tooltipPct = $derived(capToBar(cap));
	function commit(next: number | null) {
		const value = capFromBar(next);
		cap = value;
		oncapchange?.(value);
	}

	const paceKind = $derived(usd ? null : paceState(pace));
	const expectedPct = $derived(
		paceKind && pace ? Math.max(0, Math.min(100, Math.round(pace.expected_pct))) : null
	);
	const wallMs = $derived(paceKind ? wallInMs(pace, resets, now) : null);
	const rowTitle = $derived.by(() => {
		const parts: string[] = [];
		if (resetText) parts.push(m.capbar_caption_resets({ time: resetText }));
		if (paceKind && expectedPct !== null) {
			parts.push(
				paceKind === 'leaf'
					? m.usage_battery_pace_leaf()
					: paceKind === 'flame'
						? m.usage_battery_pace_flame()
						: m.usage_battery_pace_neutral(),
				m.usage_battery_pace_expected({ expected: expectedPct })
			);
			if (wallMs !== null) parts.push(m.usage_battery_pace_wall({ time: countdown(wallMs) }));
		}
		if (note) parts.push(note);
		return parts.join(' · ');
	});
</script>

{#snippet readoutSnippet()}
	<span class="readout" bind:this={readoutEl}>
		{readoutText}{#if showReset && resets}{' ·\u00a0'}<Timestamp
				value={resets}
				mode="relative"
				tone="inherit"
			/>{/if}{#if paceKind === 'flame'}<span class="flame">🔥</span>{/if}
	</span>
{/snippet}

<div class="soft-limit" bind:this={root} bind:clientWidth={width} title={rowTitle || undefined}>
	<CapBar
		{label}
		layout={isDense ? 'stacked' : 'row'}
		value={pct ?? 0}
		bind:cap={barCap}
		step={5}
		warnAt={75}
		labelWidth={USAGE_LABEL_W}
		{readoutWidth}
		readout={readoutSnippet}
		{readonly}
		style="--track-edge: transparent"
		tooltip={readonly
			? m.capbar_tooltip_readonly({ pct: tooltipPct })
			: m.capbar_tooltip({ pct: tooltipPct })}
		onchange={commit}
	/>

	{#if editable}
		<div class="controls">
			{#if usd}
				<label class="ctrl">
					<Text as="span" tone="faint" size="xs">{m.softlimit_cap_usd_label()}</Text>
					<Input type="number" step="0.01" size="sm" mono width="6rem" bind:value={capUsd} placeholder="e.g. 5.00" />
				</label>
			{/if}
			{#if !usd}
				<NumberInText
					id="{uid}-pace"
					text={m.softlimit_pace({ field: SLOT })}
					min="1"
					max="100"
					step="0.1"
					width="5rem"
					bind:value={paceCap}
					invalid={!paceOk(paceCap)}
					placeholder="e.g. 1.5"
				/>
			{/if}
			<NumberInText
				id="{uid}-bypass"
				text={m.softlimit_bypass({ field: SLOT })}
				width="5rem"
				bind:value={bypass}
				placeholder="e.g. 30"
			/>
		</div>
	{/if}
</div>

<style>
	.soft-limit {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		min-width: 0;
	}
	.readout {
		display: inline-flex;
		align-items: center;
		white-space: nowrap;
	}
	.flame {
		margin-inline-start: var(--sp-1);
	}
	/* The editor's fields sit under the bar, flush right. */
	.controls {
		display: flex;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: var(--sp-1) var(--sp-3);
	}
	.ctrl {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
</style>
