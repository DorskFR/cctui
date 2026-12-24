<script lang="ts">
	import { DOCK_MIN_PX, maxDockWidth, type DockSide } from '#lib/dock.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { Disclosure } from '@dorsk/tsumikit';
	import { resizeHandle } from '@dorsk/tsumikit';
	import AccountUsageList from './AccountUsageList.svelte';
	import PoolUsageList from './PoolUsageList.svelte';
	import SessionTiles from '../stats/SessionTiles.svelte';
	import MachineList from '../stats/MachineList.svelte';
	import { hasFeature } from '#lib/features.svelte.ts';
	import QuotaLossList from '../stats/QuotaLossList.svelte';
	import UsageAnalyticsSection from '../overview/UsageAnalyticsSection.svelte';
	import WindowsTable from '#lib/components/molecules/WindowsTable.svelte';
	import { useTokenStats } from '#lib/queries/index.ts';
	import WindowHistory from './WindowHistory.svelte';
	import { m } from '#lib/paraglide/messages.js';

	// The stats panel pinned to one edge of the Sessions screen (Settings ›
	// Stats panel): account usage gauges, rolling token windows, the Overview
	// counts and its charts, each in a foldable section. When `stacked`, the
	// spawn form owns the top half of the same column and this panel takes the
	// bottom half at the spawn panel's width. `width` is whatever the layout
	// reserved on this edge (resolveDocks), so the two never drift apart; the
	// grip on the inner edge writes a new width back to the settings, and a
	// stacked column resizes through the spawn panel's width.
	let {
		side,
		stacked = false,
		width
	}: { side: DockSide; stacked?: boolean; width: string } = $props();

	function setWidth(px: number | undefined) {
		if (stacked) settings.setSpawnDock({ width: px });
		else settings.setStatsDock({ width: px });
	}
	let dragging = $state(false);
	const tokens = useTokenStats();
	let viewportWidth = $state(0);
	const maxPx = $derived(maxDockWidth(viewportWidth));


	const sections = $derived([
		{ key: 'pools', title: m.stats_dock_pools() },
		{ key: 'accounts', title: m.stats_dock_accounts() },
		{ key: 'tokens', title: m.home_token_usage() },
		{ key: 'overview', title: m.home_overview_title() },
		...(hasFeature('machine_spawn') ? [{ key: 'machines', title: m.header_status_machines() }] : []),
		{ key: 'history', title: m.stats_dock_window_history() },
		{ key: 'usage', title: m.home_usage_title() }
	]);

	let open = $state<Record<string, boolean>>({
		pools: true,
		accounts: true,
		tokens: true,
		overview: true,
		machines: true,
		history: false,
		usage: false
	});
</script>

<svelte:window bind:innerWidth={viewportWidth} />

<aside
	class="dock"
	class:dock-left={side === 'left'}
	class:stacked
	style:--stats-dock-w={width}
	aria-label={m.stats_dock_title()}
>
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<div
		class="grip"
		class:grip-left={side === 'left'}
		class:dragging
		role="separator"
		tabindex="0"
		aria-orientation="vertical"
		aria-valuemin={DOCK_MIN_PX}
		aria-valuemax={maxPx}
		aria-label={m.dock_resize_grip()}
		title={m.dock_resize_grip()}
		use:resizeHandle={{
			side: side,
			min: DOCK_MIN_PX,
			max: maxPx,
			onwidth: setWidth,
			onreset: () => setWidth(undefined),
			onactive: (a) => {
				dragging = a;
				document.body.classList.toggle('dock-resizing', a);
			}
		}}
	></div>
	<div class="dock-head">{m.stats_dock_title()}</div>
	<div class="dock-body">
		{#each sections as s (s.key)}
			<div class="section">
				<Disclosure bind:open={open[s.key]}>
					{#snippet header()}
						<span class="sec-title">{s.title}</span>
					{/snippet}
					<div class="section-body">
						{#if s.key === 'pools'}
							<PoolUsageList />
						{:else if s.key === 'accounts'}
							<AccountUsageList />
						{:else if s.key === 'tokens'}
							<WindowsTable windows={tokens.data} flush />
						{:else if s.key === 'overview'}
							<div class="overview"><SessionTiles size="light" /><QuotaLossList /></div>
						{:else if s.key === 'machines'}
							<MachineList />
						{:else if s.key === 'history'}
							<WindowHistory />
						{:else}
							<UsageAnalyticsSection size="light" rangeKey="7d" />
						{/if}
					</div>
				</Disclosure>
			</div>
		{/each}
	</div>
</aside>

<style>
	.overview {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	.dock {
		position: fixed;
		top: calc(var(--header-h) + var(--safe-top));
		bottom: var(--bottom-chrome, calc(var(--nav-h) + var(--safe-bottom)));
		right: 0;
		width: var(--stats-dock-w);
		display: flex;
		flex-direction: column;
		background: var(--bg-elevated);
		border-left: 1px solid var(--border);
		z-index: 4;
	}
	.dock.dock-left {
		right: auto;
		left: 0;
		border-left: 0;
		border-right: 1px solid var(--border);
	}
	/* Sharing the column with the spawn form: bottom half only. */
	.dock.stacked {
		top: 50%;
		border-top: 1px solid var(--border);
	}
	/* A 10px hit area straddling the panel's border, with a 2px line that only
	   shows on hover, focus or while dragging so the border stays quiet otherwise. */
	.grip {
		position: absolute;
		top: 0;
		bottom: 0;
		left: -5px;
		width: 10px;
		cursor: ew-resize;
		touch-action: none;
		z-index: 1;
	}
	.grip-left {
		left: auto;
		right: -5px;
	}
	/* An always-visible knob in the middle of the edge, like the kit's panel handle. */
	.grip::before {
		content: '';
		position: absolute;
		top: 50%;
		left: 3px;
		width: 4px;
		height: 2.5rem;
		margin-top: -1.25rem;
		border-radius: var(--r-pill);
		background: var(--border-strong);
	}
	.grip:hover::before,
	.grip.dragging::before {
		background: var(--accent);
	}
	.grip::after {
		content: '';
		position: absolute;
		top: 0;
		bottom: 0;
		left: 4px;
		width: 2px;
		background: var(--accent);
		opacity: 0;
		transition: opacity 0.12s var(--ease);
	}
	.grip:hover::after,
	.grip:focus-visible::after,
	.grip.dragging::after {
		opacity: 1;
	}
	.grip:focus-visible {
		outline: none;
	}
	@media (hover: none) {
		.grip::after {
			opacity: 0.35;
		}
	}
	.dock-head {
		flex: none;
		padding: var(--sp-3) var(--sp-3) var(--sp-2);
		font-weight: var(--fw-semibold);
		border-bottom: 1px solid var(--border);
	}
	.dock-body {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		overflow-x: hidden;
		padding: var(--sp-2) var(--sp-3) var(--sp-3);
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
	}
	.section {
		border-bottom: 1px solid var(--border);
		padding-bottom: var(--sp-2);
	}
	.section:last-child {
		border-bottom: 0;
	}
	.sec-title {
		font-size: var(--fs-xs);
		font-weight: var(--fw-semibold);
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--text-muted);
		user-select: none;
	}
	.section-body {
		padding-top: var(--sp-1);
	}
</style>
