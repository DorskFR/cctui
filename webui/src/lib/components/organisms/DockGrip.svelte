<script lang="ts">
	// The resize grip on a docked panel's inner edge. The panel writes the width
	// it reports to the settings; a double click hands back `undefined`.
	import { resizeHandle } from '@dorsk/tsumikit';
	import { DOCK_MIN_PX, maxDockWidth, type DockSide } from '#lib/dock.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { side, onwidth }: { side: DockSide; onwidth: (px: number | undefined) => void } = $props();

	let dragging = $state(false);
	let viewportWidth = $state(0);
	const maxPx = $derived(maxDockWidth(viewportWidth));
</script>

<svelte:window bind:innerWidth={viewportWidth} />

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
		side,
		min: DOCK_MIN_PX,
		max: maxPx,
		onwidth,
		onreset: () => onwidth(undefined),
		onactive: (a) => {
			dragging = a;
			document.body.classList.toggle('dock-resizing', a);
		}
	}}
></div>

<style>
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
</style>
