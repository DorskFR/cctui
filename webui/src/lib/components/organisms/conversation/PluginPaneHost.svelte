<script lang="ts">
	// Mounts an enabled plugin's pane against the left edge of the conversation
	// drawer: a fixed column on wide screens, the whole drawer below the mobile
	// breakpoint. A docked or tiled conversation gives the pane its own place. The resize grip sits on the pane's free (left) edge; the
	// drawer's own grip owns the shared edge on the right.
	import { browser } from '$app/env';
	import { setContext } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { resizeHandle, Text } from '@dorsk/tsumikit';
	import { clampDockWidth, DOCK_MIN_PX, maxDockWidth, storedDockWidth } from '#lib/dock.ts';
	import { composerFor } from '#lib/plugins/composerBridge.svelte.ts';
	import { hostContext, hostUser } from '#lib/plugins/hostContext.ts';
	import { useMe } from '#lib/queries/index.ts';
	import {
		HOST_CONTEXT_KEY,
		type CctuiPluginModule,
		type HostContext,
		type PluginInfo,
		type PluginSession
	} from '#lib/plugins/types.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { plugin, module, session, params = {}, onclose, contained = false, beside = $bindable(false)

	/** Validated bundle; its `sessionPane` is what gets mounted. */
	/** From the message action that opened the pane; empty from the header. */
	 }: { 
		plugin: PluginInfo;
		module: CctuiPluginModule;
		session: PluginSession;
		params?: Record<string, string>;
		onclose: () => void;
		/** Fill the conversation's place instead of standing next to it. */
		contained?: boolean;
		/** Set once the pane sits next to an overlay drawer; stays false in a
		 *  docked or tiled conversation. */
		beside?: boolean;
	} = $props();

	const DEFAULT_PX = 480;
	const widthKey = $derived(`cctui_plugin_pane_width:${plugin.id}`);
	const composer = $derived(composerFor(session.id));
	const Pane = $derived(module.sessionPane);
	const me = useMe();
	// svelte-ignore state_referenced_locally
	setContext<HostContext>(HOST_CONTEXT_KEY, {
		...hostContext({ pluginId: plugin.id }),
		get user() {
			return hostUser(me.data);
		}
	});

	let width = $derived(browser && storedDockWidth(localStorage.getItem(widthKey)) || DEFAULT_PX);
	function setWidth(px: number | undefined) {
		width = clampDockWidth(px) ?? DEFAULT_PX;
		if (px === undefined) localStorage.removeItem(widthKey);
		else localStorage.setItem(widthKey, String(width));
	}
	let dragging = $state(false);
	let viewportWidth = $state(0);
	const maxPx = $derived(maxDockWidth(viewportWidth));

	let host = $state<HTMLElement>();
	let drawerWidth = $state(0);
	// Measured, not read from the kit: the panel reports its width only while it
	// is dragged, not when it opens at a stored one.
	$effect(() => {
		const drawer = host?.closest<HTMLElement>('[role="dialog"]');
		if (!drawer) return;
		const observer = new ResizeObserver(() => {
			drawerWidth = drawer.getBoundingClientRect().width;
			beside = true;
		});
		observer.observe(drawer, { box: 'border-box' });
		return () => observer.disconnect();
	});

	// Same breakpoint as the drawer's fullWidthBelow: under it the pane takes
	// the whole drawer, so there is nothing to resize.
	const narrowQuery = new MediaQuery('(max-width: 959px)');
	const narrow = $derived(contained || narrowQuery.current);
</script>

<svelte:window bind:innerWidth={viewportWidth}></svelte:window>

<aside
	bind:this={host}
	class="host"
	class:narrow
	class:beside={beside && !narrow}
	style:--plugin-pane-w="{width}px"
	style:--plugin-pane-min-w="{DOCK_MIN_PX}px"
	style:--drawer-current-w="{drawerWidth}px"
	aria-label={plugin.name}
	data-journey="plugin-pane"
	data-plugin={plugin.id}
>
	{#if Pane}
		<Pane
			session={session}
			composer={composer}
			params={params}
			onclose={onclose}
		/>
	{:else}
		<div class="pad"><Text size="sm" tone="danger">{m.plugins_pane_failed()}</Text></div>
	{/if}
	{#if !narrow}
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<div
			class="grip"
			class:dragging
			role="separator"
			tabindex="0"
			aria-orientation="vertical"
			aria-valuemin={DOCK_MIN_PX}
			aria-valuemax={maxPx}
			aria-valuenow={width}
			aria-label={m.dock_resize_grip()}
			title={m.dock_resize_grip()}
			use:resizeHandle={{
				side: 'right',
				min: DOCK_MIN_PX,
				max: maxPx,
				onwidth: setWidth,
				onreset: () => setWidth(undefined),
				onactive: (a) => dragging = a
			}}
		></div>
	{/if}
</aside>

<style>
	.host {
		position: fixed;
		top: 0;
		bottom: 0;
		background: var(--bg);
		box-shadow: var(--shadow-lg);
	}
	/* Flush against the drawer's outer edge. When the drawer leaves less than the
	   minimum width, the pane overlaps it rather than shrink to a sliver.
	   Percentages, not 100vw, which would include the reserved scrollbar gutter. */
	.host.beside {
		z-index: 1;
		right: min(var(--drawer-current-w), calc(100% - var(--plugin-pane-min-w)));
		width: min(
			var(--plugin-pane-w),
			max(var(--plugin-pane-min-w), calc(100% - var(--drawer-current-w)))
		);
	}
	.host.narrow {
		position: relative;
		right: auto;
		width: 100%;
		height: 100%;
		box-shadow: none;
	}
	.pad {
		padding: var(--sp-3);
	}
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
</style>
