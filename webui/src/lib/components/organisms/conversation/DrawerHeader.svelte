<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { settings } from '#lib/settings.svelte.ts';
	import { runHeaderKey } from './headerKeys';
	import type { LabelHandlers } from './headerLabels';
	import RebindTrail from '#lib/components/molecules/RebindTrail.svelte';
	import SessionGlyphs from '#lib/components/molecules/SessionGlyphs.svelte';
	import { IconButton, Toolbar } from '@dorsk/tsumikit';
	import HeaderSubtitle from './HeaderSubtitle.svelte';
	import HeaderMeta from './HeaderMeta.svelte';
	import DrawerTitle from './DrawerTitle.svelte';
	import DrawerMenu from './DrawerMenu.svelte';
	import { ComposerFocus } from './composerFocus.svelte';
	import { nameOf } from '#lib/sessionName.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { hasFeature } from '#lib/features.svelte.ts';

	let {
		session,
		archived,
		isCodexSession,
		livenessClass,
		showStatusBadge,
		maximized = false,
		compact = false,
		onmaximize,
		onclose,
		onrename,
		onsetmodel,
		oncopylink,
		oncopymarkdown,
		onexport,
		onsearch,
		onescape,
		onescapeaction,
		shortcuts = true,
		onfork,
		onfollowup,
		onforkselect,
		forkSelectActive = false,
		oninterrupt,
		onarchive,
		onstoparchive,
		onTogglePin,
		onAccountClick,
		onsetroom,
		onclearroom,
		onthreadjump,
		...labels
	}: {
		session: SessionListItem;
		archived: boolean;
		isCodexSession: boolean;
		livenessClass: string;
		showStatusBadge: boolean;
		/** The maximize toggle appears only when the shell supplies `onmaximize`. */
		maximized?: boolean;
		/** Tile chrome: one row only — no subtitle, no provider pill, every
		 *  action but maximize behind the ⋯ menu. */
		compact?: boolean;
		onmaximize?: () => void;
		/** Omitted in a tile, which has nothing to close back to. */
		onclose?: () => void;
		onrename: (name: string) => void;
		onsetmodel: (model: string, effort: string) => void;
		oncopylink: () => void;
		oncopymarkdown: () => void;
		onexport: () => void;
		/** Open the find-in-conversation bar; omitted → no entry and no ⌘F. */
		onsearch?: () => void;
		/** First refusal on Escape: true when it was consumed (the find bar
		 *  clears or closes) and the drawer must stay open. */
		onescape?: () => boolean;
		/** What an unconsumed Escape does instead of closing: a tile has nothing
		 *  to close back to and interrupts its own session. */
		onescapeaction?: () => void;
		/** Whether this header owns the window chords. One tile at a time does. */
		shortcuts?: boolean;
		/** Omitted with `onforkselect` → no fork entry at all. */
		onfork?: () => void;
		onfollowup?: () => void;
		/** Multi-select-to-fork mode; omitted → plain fork. */
		onforkselect?: () => void;
		forkSelectActive?: boolean;
		/** Its promise settles once the interrupt is acknowledged. */
		oninterrupt: () => void | Promise<void>;
		onarchive: () => void;
		/** Stop-then-archive, fired by the ⌘/Ctrl+E chord. */
		onstoparchive: () => void;
		onTogglePin?: (s: SessionListItem) => void;
		/** Omitted → the account glyph is a read-only indicator. */
		onAccountClick?: () => void;
		onsetroom?: (sessionId: string, pick: { id: string } | { name: string }) => void;
		onclearroom?: (sessionId: string) => void;
		/** Scrolls to a session of the shown thread; false when it is not in it. */
		onthreadjump?: (sessionId: string) => boolean;
	} & LabelHandlers = $props();

	const showLabels = $derived(hasFeature('organising'));

	let renaming = $state(false);
	// svelte-ignore state_referenced_locally
	let newName = $state(nameOf(session));

	function startRename() {
		renaming = true;
		newName = nameOf(session);
	}
	function doRename() {
		const n = newName.trim();
		renaming = false;
		if (!n) return;
		onrename(n);
	}

	const COLLAPSE_BELOW = 640;
	let barWidth = $state(Infinity);
	const collapsed = $derived(compact || barWidth < COLLAPSE_BELOW);

	// One square per density for every control in the bar, so they share a
	// height and a top edge whatever glyph they carry.
	const box: 'sm' | 'md' = $derived(collapsed ? 'sm' : 'md');
	let stopping = $state(false);
	async function stop() {
		if (stopping) return;
		stopping = true;
		try {
			await oninterrupt();
		} finally {
			stopping = false;
		}
	}

	let headEl = $state<HTMLElement>();
	const composer = new ComposerFocus();
	$effect(() => (headEl ? composer.attach(headEl) : undefined));

	const ownPopover = (e: KeyboardEvent) => {
		const layer = e.target instanceof Element ? e.target.closest<HTMLElement>('[popover]') : null;
		return layer && headEl?.contains(layer) ? layer : null;
	};
	// The drawer panel closes on any Escape it sees, so a header popover closes itself first.
	function onDocKeyCapture(e: KeyboardEvent) {
		if (e.key !== 'Escape') return;
		const layer = ownPopover(e);
		if (!layer) return;
		e.preventDefault();
		layer.hidePopover();
	}

	// Window-level so the chords work wherever focus sits, including the
	// composer. `shortcuts` is what keeps N tiles from firing N times.
	function onWinKey(e: KeyboardEvent) {
		if (e.key === 'Escape' && ownPopover(e)) return;
		runHeaderKey(
			e,
			{ active: shortcuts, renaming, archived, canSearch: !!onsearch, archiveShortcut: settings.archiveShortcut },
			{ onsearch, onstoparchive, onescape, onescapeaction: onescapeaction ?? onclose }
		);
	}
</script>

<svelte:window onkeydown={onWinKey} />
<svelte:document onkeydowncapture={onDocKeyCapture} />

<div class="dhead" class:compact class:typing={!compact && composer.collapse} bind:this={headEl} data-journey="header">
	<div class="dbar" bind:clientWidth={barWidth}>
	<Toolbar density={collapsed ? 'compact' : 'default'}>
		{#if onclose}
			<IconButton icon="chevron-left" label={m.drawer_back()} {box} onclick={onclose} />
		{/if}
		<div class="tblock">
			<div class="tline">
				<SessionGlyphs
					{session}
					{livenessClass}
					stack="never"
					showMachine={!collapsed}
					showAccountName={settings.accountNames}
					{onAccountClick}
				/>
				<RebindTrail sessionId={session.id} />
				<DrawerTitle
					{session}
					{compact}
					{renaming}
					bind:name={newName}
					onsubmit={doRename}
					onrename={startRename} />
				{#if renaming}
					<IconButton {box} variant="ghost" icon="check" label={m.common_save()} onclick={doRename} />
				{/if}
			</div>
			{#if !compact}
				<HeaderSubtitle {session} {archived} {collapsed} {showStatusBadge} {onthreadjump} />
			{/if}
		</div>
		{#if onmaximize}
			<IconButton
				{box}
				variant="ghost"
				icon={maximized ? 'grid' : 'external'}
				label={maximized ? m.tiles_restore() : m.tiles_maximize()}
				onclick={onmaximize}
			/>
		{/if}
		{#if !compact}
			<HeaderMeta {session} {archived} {isCodexSession} {box} brief={collapsed} {onsetmodel} {onfork} />
		{/if}
		{#if !archived && !compact}
			<IconButton
				{box}
				variant="ghost"
				tone="danger"
				icon="stop"
				label={m.drawer_interrupt_label()}
				title={m.drawer_interrupt_title()}
				spin={stopping}
				onclick={stop}
				data-journey="stop"
			/>
		{/if}
		<DrawerMenu
			{session}
			{archived}
			{box}
			onrename={startRename}
			{onsearch}
			{oninterrupt}
			{onarchive}
			{oncopylink}
			{oncopymarkdown}
			{onexport}
			{onfork}
			{onfollowup}
			{onforkselect}
			{forkSelectActive}
			{onsetroom}
			{onclearroom}
			onpin={onTogglePin ? () => onTogglePin?.(session) : undefined}
			labels={showLabels ? labels : undefined}
		/>
	</Toolbar>
	</div>
</div>

<style>
	.dhead {
		position: sticky;
		top: 0;
		z-index: 2;
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
		background: var(--bg-elevated);
	}
	/* Typing on a phone: the transcript gets the height back. */
	.dhead.typing {
		display: none;
	}
	/* One row, tight: a tile's header may not eat the transcript. */
	.dhead.compact {
		gap: 0;
		padding: var(--sp-1) var(--sp-2);
	}
	.dbar {
		min-width: 0;
	}
	/* The back chevron and the trailing controls centre on both lines. */
	.tblock {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: var(--sp-0-5);
	}
	.tline {
		display: flex;
		align-items: center;
		gap: var(--sp-1);
		min-width: 0;
	}
</style>
