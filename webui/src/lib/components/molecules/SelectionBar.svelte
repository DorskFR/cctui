<script lang="ts">
	// A row of icons at a piece of selected text. The kit's Popover places itself
	// against its trigger, so the trigger is an unseen box over that text.
	import { Popover } from '@dorsk/tsumikit';
	import { flushSync, type Snippet } from 'svelte';

	let {
		label,
		rect,
		children
	}: {
		label: string;
		/** Where the selected text is right now, null when there is none in sight. */
		rect: () => DOMRect | null;
		children: Snippet;
	} = $props();

	let at = $state<DOMRect | null>(null);
	let open = $state(false);

	export function show() {
		at = rect();
		open = at !== null;
	}
	export function hide() {
		open = false;
	}

	// Capture, and at once: the Popover follows its trigger on the same event.
	function follow() {
		if (open) flushSync(show);
	}
	function onKey(e: KeyboardEvent) {
		if (!open || e.key !== 'Escape') return;
		e.preventDefault();
		e.stopPropagation();
		hide();
	}
	const box = $derived(
		`left:${at?.left ?? 0}px;top:${at?.top ?? 0}px;width:${at?.width ?? 0}px;height:${at?.height ?? 0}px`
	);
</script>

<svelte:window onscrollcapture={follow} onresize={follow} onkeydowncapture={onKey} />

<Popover
	bind:open
	{label}
	role="group"
	placement="top-start"
	bare
	sound={false}
	style="position:fixed;visibility:hidden;pointer-events:none;padding:0;border:0;min-width:0;min-height:0;{box}"
	panelStyle="padding:0;min-width:0;width:max-content"
>
	{#snippet trigger()}{/snippet}
	<!-- A press must not move the focus or drop the selection it is about. -->
	<div
		class="bar"
		role="toolbar"
		tabindex="-1"
		aria-label={label}
		data-testid="selection-bar"
		onpointerdown={(e) => e.preventDefault()}
		onmousedown={(e) => e.preventDefault()}
	>
		{@render children()}
	</div>
</Popover>

<style>
	.bar {
		display: flex;
		align-items: center;
		padding: 1px;
	}
</style>
