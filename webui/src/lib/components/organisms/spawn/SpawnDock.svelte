<script lang="ts">
	import type { Snippet } from 'svelte';
	import { IconButton } from '@dorsk/tsumikit';
	import { tick } from 'svelte';
	import { settings, type SpawnDockSide } from '#lib/settings.svelte.ts';
	import DockGrip from '../DockGrip.svelte';
	import { expandSpawnDock, minifySpawnDock } from '#lib/spawnDock.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		side,
		stacked = false,
		width,
		minified = false,
		offset = null,
		body,
		footer
	}: {
		side: SpawnDockSide;
		stacked?: boolean;
		width: string;
		/** Show the rail; the form stays mounted underneath so its draft survives. */
		minified?: boolean;
		/** Distance from the edge when the stats panel shares it. */
		offset?: string | null;
		body: Snippet;
		footer: Snippet;
	} = $props();

	const bodyId = $props.id();
	let dockEl = $state<HTMLElement>();
	const towardEdge = $derived(side === 'left' ? '«' : '»');
	const awayFromEdge = $derived(side === 'left' ? '»' : '«');

	async function toggle(expand: boolean) {
		if (expand) expandSpawnDock();
		else minifySpawnDock();
		await tick();
		dockEl?.querySelector<HTMLElement>('[data-dock-toggle]')?.focus();
	}
</script>

<aside
	bind:this={dockEl}
	class="dock"
	class:dock-left={side === 'left'}
	class:stacked
	class:minified
	aria-label={m.spawn_modal_title()}
	style:--spawn-dock-w={width}
	style:--spawn-dock-offset={offset ?? undefined}
>
	{#if minified}
		<div class="rail">
			<IconButton
				emoji={awayFromEdge}
				variant="ghost"
				label={m.spawn_dock_expand()}
				aria-expanded="false"
				aria-controls={bodyId}
				data-dock-toggle
				onclick={() => toggle(true)}
			/>
		</div>
	{:else}
		<DockGrip {side} onwidth={(px) => settings.setSpawnDock({ width: px })} />
		<div class="dock-head">
			<span>{m.spawn_modal_title()}</span>
			<IconButton
				emoji={towardEdge}
				variant="ghost"
				label={m.spawn_dock_minify()}
				aria-expanded="true"
				aria-controls={bodyId}
				data-dock-toggle
				onclick={() => toggle(false)}
			/>
		</div>
	{/if}
	<div class="dock-body" id={bodyId} hidden={minified} inert={minified}>
		{@render body()}
	</div>
	<div class="dock-foot" hidden={minified} inert={minified}>{@render footer()}</div>
</aside>

<style>
	/* Pinned to one edge between the header and the bottom nav, scrolling its
	   body on its own. The layout reserves the same width. */
	.dock {
		position: fixed;
		top: calc(var(--header-h) + var(--safe-top));
		bottom: var(--bottom-chrome, calc(var(--nav-h) + var(--safe-bottom)));
		right: 0;
		width: var(--spawn-dock-w);
		display: flex;
		flex-direction: column;
		background: var(--bg-elevated);
		border-left: 1px solid var(--border);
		z-index: 4;
	}
	.dock.minified {
		right: var(--spawn-dock-offset, 0);
	}
	.dock.dock-left {
		right: auto;
		left: 0;
		border-left: 0;
		border-right: 1px solid var(--border);
	}
	.dock.dock-left.minified {
		left: var(--spawn-dock-offset, 0);
	}
	.dock.stacked {
		bottom: 50%;
	}
	.rail {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--sp-2);
		padding: var(--sp-2) 0;
	}
	.dock-body[hidden],
	.dock-foot[hidden] {
		display: none;
	}
	.dock-head {
		flex: none;
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-2);
		padding: var(--sp-3) var(--sp-3) var(--sp-2);
		font-weight: var(--fw-semibold);
		border-bottom: 1px solid var(--border);
	}
	.dock-body {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		overflow-x: hidden;
		padding: var(--sp-3);
	}
	.dock-foot {
		flex: none;
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
		border-top: 1px solid var(--border);
	}
</style>
