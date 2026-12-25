<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { showsSession } from '#lib/onScreen.svelte.ts';
	import { ws } from '#lib/ws.svelte.ts';
	import { withUserSpan } from '#lib/telemetry.ts';
	import { liveSession } from '#lib/voice/liveSession.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { Dropzone } from '@dorsk/tsumikit';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { forksFromTranscript } from '#lib/harnesses.ts';
	import { m } from '#lib/paraglide/messages.js';
	import DrawerHeader from './conversation/DrawerHeader.svelte';
	import DrawerToolbar from './conversation/DrawerToolbar.svelte';
	import ActivityBanner from './conversation/ActivityBanner.svelte';
	import LivePrompts from './conversation/LivePrompts.svelte';
	import DrawerBanners from './conversation/DrawerBanners.svelte';
	import AutoArchiveNotice from './conversation/AutoArchiveNotice.svelte';
	import HeldMessages from './conversation/HeldMessages.svelte';
	import TaskPanel from './conversation/TaskPanel.svelte';
	import SessionEventsPanel from './conversation/SessionEventsPanel.svelte';
	import TerminalPane from './conversation/TerminalPane.svelte';
	import SignInLinkCard from './conversation/SignInLinkCard.svelte';
	import SilentStartNote from './conversation/SilentStartNote.svelte';
	import Conversation from './conversation/Conversation.svelte';
	import ConversationComposer from './conversation/ConversationComposer.svelte';
	import ConversationSearchBar from './conversation/ConversationSearchBar.svelte';
	import PluginPaneHost from './conversation/PluginPaneHost.svelte';
	import PaneOverlays from './conversation/PaneOverlays.svelte';
	import QuickReplyRow from './conversation/QuickReplyRow.svelte';
	import { PaneModel } from './conversation/paneModel.svelte';
	import { guardEscape } from './conversation/escapeGuard';
	import { livenessClass } from './conversation/liveness';
	import { openPromptCount } from './conversation/openPrompts';
	import type { ConversationChrome } from './conversation/chrome';

	let {
		session: opened,
		onclose,
		highlight = [],
		focusSeq = null,
		onNewFromScript,
		onFollowup,
		onNavigate,
		chrome = 'drawer'
	}: {
		session: SessionListItem;
		onclose?: () => void;
		highlight?: string[];
		/** Causal seq of the matched message when opened from a search hit. */
		focusSeq?: number | null;
		onNewFromScript?: (s: SessionListItem) => void;
		onFollowup?: (s: SessionListItem, instruction?: string, files?: File[]) => void;
		/** Open another session in place, e.g. a fresh fork. */
		onNavigate?: (sessionId: string) => void;
		chrome?: ConversationChrome;
	} = $props();

	const p = new PaneModel({
		get opened() {
			return opened;
		},
		get highlight() {
			return highlight;
		},
		get focusSeq() {
			return focusSeq;
		},
		get chrome() {
			return chrome;
		},
		get onclose() {
			return onclose;
		},
		get onFollowup() {
			return onFollowup;
		},
		get onNavigate() {
			return onNavigate;
		}
	});
	const { line, stream, search, sa, fork, forkSelect, pins, plugins, renderer, earlier, voice, actions } = p;
	const session = $derived(p.session);
	const id = $derived(p.id);
	const archived = $derived(p.archived);
	const lines = $derived(p.lines);
	const terminalOpen = $derived(p.terminalOpen);
	const waitingSince = $derived(session.last_message_at ? Date.parse(session.last_message_at) : null);
	const showStatusBadge = $derived(session.status === 'new' || session.status === 'archived');

	const organising = $derived(hasFeature('organising'));
	const searchable = $derived(hasFeature('transcript_search'));
	const canFork = $derived(hasFeature('machine_spawn'));
	const forksTranscript = $derived(forksFromTranscript(session.adapter_id));
	const harnessForks = $derived(
		canFork && p.harnessCaps.fork && (!archived || forksTranscript)
	);
	const harnessResumes = $derived(canFork && p.harnessCaps.resume);
	const forkable = $derived(harnessForks && forksTranscript && !archived);
	const canFollowup = $derived(
		!!onFollowup && hasFeature('automation') && hasFeature('machine_spawn')
	);
	const canTerminal = $derived(p.harnessCaps.live_view && hasFeature('terminal'));
	const followup = (instruction?: string, files?: File[]) => {
		if (canFollowup) onFollowup?.(session, instruction, files);
	};

	let pluginBeside = $state(false);

	let signInUrl = $state<string | null>(null);
	$effect(() => {
		signInUrl = null;
		return ws.onSignInLink(id, (url) => (signInUrl = url));
	});

	/** The open prompts show above the composer instead of at the transcript's end. */
	let needsYouOpen = $state(false);
	$effect(() => {
		void id;
		needsYouOpen = false;
	});
	const onrespondperm = (rid: string, allow: boolean, optionId?: string): boolean => {
		const sent = withUserSpan(
			'ui.permission.respond',
			{ 'cctui.session_id': id, 'cctui.permission.behavior': allow ? 'allow' : 'deny' },
			() => ws.respondPermission(id, rid, allow, optionId)
		);
		if (!sent) toasts.error(m.waiting_not_sent());
		return sent;
	};
	const onopenterminal = $derived(canTerminal ? () => (p.terminalOpen = true) : undefined);
</script>

<div class="conv-pane" data-chrome={chrome}>
	{#if plugins.current && plugins.open}
		{#key plugins.current.info.id}
			<PluginPaneHost
				plugin={plugins.current.info}
				module={plugins.current.module}
				{session}
				params={plugins.open.params}
				onclose={() => plugins.close()}
				contained={chrome !== 'drawer'}
				bind:beside={pluginBeside}
			/>
		{/key}
	{/if}
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div
		class="drawer"
		class:plugin-open={plugins.current !== null}
		class:plugin-beside={plugins.current !== null && pluginBeside}
		class:plugin-instead={plugins.current !== null && plugins.open !== null && chrome !== 'drawer'}
		data-journey="conversation"
		{@attach showsSession(session.id)}
		onkeydown={guardEscape}
	>
		<Dropzone
			overlay
			multiple
			label={m.composer_drop_files()}
			disabled={!p.supportsAttachments || archived}
			onfiles={(f) => p.composer?.addFiles(f)}
			onactive={(a) => p.composer?.setDragActive(a)}
		>
			<DrawerHeader
				{session}
				{archived}
				livenessClass={livenessClass(session)}
				{showStatusBadge}
				{onclose}
				onrename={sa.rename}
				onsetmodel={sa.setModel}
				oncopylink={sa.copyLink}
				oncopymarkdown={sa.copyMarkdown}
				onexport={sa.export}
				onsearch={searchable ? () => search.openBar() : undefined}
				onescape={search.escape}
				onfork={harnessForks ? fork.openDialog : undefined}
				onfollowup={canFollowup ? () => followup() : undefined}
				onforkselect={forkable ? forkSelect.toggleMode : undefined}
				forkSelectActive={forkSelect.active}
				oninterrupt={sa.interrupt}
				onarchive={sa.archive}
				onstoparchive={sa.stopAndArchive}
				onTogglePin={organising ? p.togglePin : undefined}
				onAccountClick={() => (p.acctModalOpen = true)}
				allLabels={p.allLabels}
				onCreateLabel={(name, color) => actions.createLabel(name, color, { session_id: id })}
				onAttachLabel={organising ? actions.attachLabel : undefined}
				onDetachLabel={actions.detachLabel}
				onUpdateLabel={actions.updateLabel}
				onDeleteLabel={actions.deleteLabel}
				onsetroom={hasFeature('rooms') ? p.setRoom : undefined}
				onclearroom={hasFeature('rooms') ? p.clearRoom : undefined}
			/>

			<DrawerToolbar
				bind:view={p.view}
				autoApprove={session.auto_approve}
				ontoggleAuto={sa.toggleAutoApprove}
				{terminalOpen}
				ontoggleTerminal={canTerminal ? () => (p.terminalOpen = !terminalOpen) : undefined}
				plugins={plugins.buttons}
				pins={pins.pins}
				{lines}
				onjumpseq={organising ? (seq) => void pins.ensureSeqVisible(seq) : undefined}
				onunpin={organising ? pins.unpinSeq : undefined}
				sessionId={session.id}
				contextAttachable={!archived && p.owned}
				thread={hasFeature('automation') ? { session, onjump: p.thread.open } : undefined}
			/>

			{#if search.open && searchable}
				<ConversationSearchBar {search} />
			{/if}

			<TaskPanel sessionId={id} progress={stream.todoProgress} />
			<SessionEventsPanel sessionId={id} />

			{#if signInUrl}
				<SignInLinkCard url={signInUrl} ondismiss={() => (signInUrl = null)} />
			{/if}
			{#if terminalOpen && canTerminal}
				<TerminalPane sessionId={id} onclose={() => (p.terminalOpen = false)} />
			{/if}

			<DrawerBanners sessionId={id} needsInput={p.needsInput} {stream} bind:acctModalOpen={p.acctModalOpen} />

			<Conversation
				{stream}
				scroll={p.scroll}
				sessionId={id}
				viewKey={p.viewKey}
				{lines}
				isLoading={p.history.isLoading && lines.length === 0}
				canFetchOlder={earlier.canFetch || (p.threadShown && line.canFetchOlder)}
				fetchingOlder={earlier.fetching || line.fetching}
				onfetcholder={earlier.canFetch ? earlier.fetchEarlier : line.fetchOlder}
				anchor={p.thread.anchor}
				onopengeneration={(sid) => void p.thread.open(sid)}
				headHidden={renderer.headHidden}
				onrevealhead={p.revealHead}
				{archived}
				askPreambleHtml={renderer.askPreambleHtml}
				planPreambleHtml={renderer.planPreambleHtml}
				onedit={p.editPending}
				promptsDocked={needsYouOpen}
				scope={id}
				{onrespondperm}
				{onopenterminal}
				{forkable}
				selectMode={forkSelect.active}
				selected={forkSelect.selected}
				ontoggleselect={forkSelect.toggle}
				pinnedSeqs={pins.pinnedSeqs}
				onpin={organising ? pins.toggleLine : undefined}
				bind:jumper={pins.renderWindow}
				focusTs={p.focusTs}
				onbookmark={organising ? p.bookmarks.open : undefined}
				isBookmarked={organising ? p.bookmarks.isBookmarked : undefined}
				pluginActionsFor={(ln) => plugins.actionsFor(ln)}
				onpluginaction={(a) => plugins.openWith(a.pluginId, a.params)}
				onquote={p.quoteLine}
				onspeak={voice.caps.tts ? voice.speak : undefined}
				speakingKey={voice.speakingKey}
				sounding={voice.sounding}
				writing={liveSession.writes(id)}
			>
				{#snippet tail()}
					<SilentStartNote
						{session}
						events={p.events}
						loaded={p.history.data !== undefined && !p.history.isFetching}
						asked={signInUrl !== null || openPromptCount(stream, lines) > 0}
						onopenterminal={terminalOpen ? undefined : onopenterminal}
					/>
					{#if p.quickReplies.shown}
						<QuickReplyRow onreply={p.quickReplies.reply} />
					{/if}
				{/snippet}
			</Conversation>

			<ActivityBanner
				{stream}
				{archived}
				needsInput={p.needsInput}
				{waitingSince}
				outcome={session.latest_outcome}
				{lines}
				bind:needsYouOpen
			>
				{#snippet prompts()}
					<LivePrompts
						docked
						scope={id}
						{stream}
						{lines}
						{archived}
						askPreambleHtml={renderer.askPreambleHtml}
						planPreambleHtml={renderer.planPreambleHtml}
						{onrespondperm}
						{onopenterminal}
					/>
				{/snippet}
			</ActivityBanner>
			<HeldMessages sessionId={id} />
			<AutoArchiveNotice {session} onpin={organising ? () => p.togglePin(session) : undefined} />

			{#key p.viewKey}
				<ConversationComposer
					bind:this={p.composer}
					{session}
					{archived}
					lastAgentAt={stream.lastAgentAt}
					voiceEnabled={p.voiceEnabled}
					live={voice.live}
					onvoicelive={voice.caps.live ? voice.toggleLive : undefined}
					supportsAttachments={p.supportsAttachments}
					scroll={p.scroll}
					onsend={(body, dictated, followup) => stream.sendBody(body, dictated, followup)}
					stageFiles={(files) => actions.stageFiles(id, files)}
					onNewFromScript={() => onNewFromScript?.(session)}
					onFork={harnessForks ? fork.openDialog : undefined}
					onFollowup={canFollowup ? followup : undefined}
					onResume={harnessResumes ? sa.resume : undefined}
					onfollowupstarted={p.thread.started}
					carriesDraft={(from, to) => p.line.members.has(from) && p.line.members.has(to)}
				/>
			{/key}
		</Dropzone>
	</div>

	<PaneOverlays {p} {canFork} />
</div>

<style>
	.conv-pane {
		position: relative;
		height: 100%;
		min-height: 0;
	}
	.drawer {
		display: flex;
		flex-direction: column;
		height: 100%;
		overflow: clip;
		background: var(--bg);
		padding-top: var(--safe-top);
	}
	/* Keeps the conversation's own layers under the pane; raising the pane instead
	   would put it over the drawer's resize grip. */
	.drawer.plugin-beside {
		isolation: isolate;
	}
	.drawer.plugin-instead {
		display: none;
	}
	@media (max-width: 959px) {
		.drawer.plugin-open {
			display: none;
		}
	}
</style>
