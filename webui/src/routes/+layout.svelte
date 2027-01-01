<script lang="ts">
	import '#lib/styles/app.css';
	import { apiBase } from '#lib/config.ts';
	import { bootCapabilities, onCapabilities, workspaceSupported } from '#lib/workspaceSupport.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import HeadlessServerNotice from '#lib/components/organisms/HeadlessServerNotice.svelte';
	import MaintenanceScreen from '#lib/components/organisms/MaintenanceScreen.svelte';
	import { ReconnectToast } from '#lib/reconnectToast.ts';
	import { now } from '#lib/clock.svelte.ts';
	import { untrack } from 'svelte';
	import { backendHealth } from '#lib/backendHealth.svelte.ts';
	import '@dorsk/tsumikit/looks/depth.css';
	import '@dorsk/tsumikit/looks/tactile.css';
	import { QueryClient } from '@tanstack/svelte-query';
	import { PersistQueryClientProvider } from '@tanstack/svelte-query-persist-client';
	import { createAsyncStoragePersister } from '@tanstack/query-async-storage-persister';
	import { get as idbGet, set as idbSet, del as idbDel } from 'idb-keyval';
	import { qk } from '#lib/queries/index.ts';
	import { purgeQueryCache, shouldPersistQuery } from '#lib/queries/persist.ts';
	import { attachmentStore } from '#lib/attachmentStore.ts';
	import type { SessionListResponse } from '@bindings/SessionListResponse';
	import { page } from '$app/state';
	import { auth } from '#lib/auth.svelte.ts';
	import { serverDrafts } from '#lib/serverDrafts.ts';
	import { settings, sessionListWidthSize } from '#lib/settings.svelte.ts';
	import { locale } from '#lib/locale.svelte.ts';
	import { attention } from '#lib/attention.svelte.ts';
	import { ws } from '#lib/ws.svelte.ts';
	import { goto, beforeNavigate, refreshAll } from '$app/navigation';
	import { sessionFailureToast } from '#lib/sessionFailureToast.ts';
	import Header from '#lib/components/organisms/Header.svelte';
	import MainNav from '#lib/components/organisms/MainNav.svelte';
	import SpawnModal from '#lib/components/organisms/SpawnModal.svelte';
	import { pluginSpawn } from '#lib/plugins/spawnRequest.svelte.ts';
	import Login from '#lib/components/organisms/Login.svelte';
	import FeedbackPanel from '#lib/components/organisms/FeedbackPanel.svelte';
	import ShareTargetsHost from '#lib/components/organisms/ShareTargetsHost.svelte';
	import LiveVoiceHost from '#lib/components/organisms/LiveVoiceHost.svelte';
	import { liveSession } from '#lib/voice/liveSession.svelte.ts';
	import type { VersionInfo } from '@bindings/VersionInfo';
	import { installCodeCopy } from '#lib/codecopy.ts';
	import { installImageLightbox } from '#lib/imagelightbox.ts';
	import { installOwnLinks } from '#lib/ownLinks.ts';
	import { Container, Toaster, setLabels } from '@dorsk/tsumikit';
	import { dockLayout } from '#lib/spawnDock.svelte.ts';
	import { shell } from '#lib/shell.svelte.ts';
	import SlowLoadLine from '#lib/components/molecules/SlowLoadLine.svelte';
	import { mountJourneys } from '#lib/journey.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { children } = $props();

	// The kit's own strings are English unless given; functions follow a language change.
	setLabels({
		cancel: () => m.common_cancel(),
		close: () => m.common_close(),
		copied: () => m.common_copied(),
		copy: () => m.common_copy(),
		remove: () => m.common_remove()
	});
	const START_PATIENCE_MS = 4000;
	let workspaceAvailable = $state<boolean | null>(null);

	// A deploy replaced the content-hashed chunks this tab knows, so the next
	// navigation loads the new version, once the device has it. Not while live
	// voice runs, which a page load would end.
	shell.watch();
	beforeNavigate(({ willUnload, to, shallow, type }) => {
		if (shallow && type === 'goto') return;
		if (shell.fresh && !liveSession.active && !willUnload && to?.url) location.href = to.url.href;
	});

	// A plugin's full page and the Context page manage their own full-height layout, so they render outside the width-capped Container and
	// without content padding.
	const isApp = $derived(page.url.pathname.startsWith('/apps/'));
	const isContext = $derived(/^\/context\/?$/.test(page.url.pathname));
	const isFullPage = $derived(isApp || isContext);

	// Every route renders in the --content-wide column; only the session list's
	// width is user-settable (Settings › Session list), and the cap only bites
	// above it, so a phone is unaffected whatever is picked.
	const contentSize = $derived(
		(page.url.pathname.startsWith('/sessions')
			? sessionListWidthSize(settings.sessionListWidth)
			: undefined) ?? 'var(--content-wide)'
	);
	const topNav = $derived(settings.nav === 'top');

	// Published on the document element so --bottom-chrome (app.css) resolves
	// for fixed panels wherever they sit in the tree.
	$effect(() => {
		document.documentElement.dataset.nav = topNav ? 'top' : 'bottom';
	});

	// Docked panels (Settings › New session / Stats panel): the Sessions screen
	// pins the spawn form and/or the stats panel to an edge, so the content
	// reserves that edge for them. The panels themselves are rendered by the
	// Sessions page (position: fixed); this padding is what keeps the centered
	// list out from under them.
	const docks = $derived(page.url.pathname.startsWith('/sessions') ? dockLayout() : null);

	// One delegated listener for every code-block copy button.
	$effect(() => {
		installCodeCopy();
	});

	$effect(() => installOwnLinks((href) => void goto(href)));

	// One delegated listener for every inline agent-posted image.
	$effect(() => {
		installImageLightbox();
	});

	const queryClient = new QueryClient({
		defaultOptions: {
			queries: { retry: 1, staleTime: 5_000, refetchOnWindowFocus: false }
		}
	});
	ws.bindQueryClient(queryClient);
	const serverVersion = () => queryClient.getQueryData<VersionInfo>(qk.version)?.version;

	const reconnectToast = new ReconnectToast(() => backendHealth.retryNow());
	$effect(() => {
		const view = {
			outage: backendHealth.outage,
			nextRetryAt: backendHealth.nextRetryAt,
			probing: backendHealth.probing
		};
		const at = view.outage === 'reconnecting' ? now() : 0;
		untrack(() => reconnectToast.sync(view, at));
	});
	$effect(() => () => reconnectToast.clear());

	$effect(() =>
		backendHealth.onRecover(() => {
			void queryClient.invalidateQueries();
			ws.resumeCheck();
		})
	);

	// Persist the heavyweight caches to IndexedDB so a reload paints from disk
	// and revalidates as a delta/304 instead of re-downloading everything.
	const persister = createAsyncStoragePersister({
		storage: {
			getItem: (k: string) => idbGet<string>(k).then((v) => v ?? null),
			setItem: (k: string, v: string) => idbSet(k, v),
			removeItem: (k: string) => idbDel(k)
		},
		key: 'cctui-query-cache'
	});
	const persistOptions = {
		persister,
		maxAge: 24 * 60 * 60 * 1000,
		dehydrateOptions: { shouldDehydrateQuery: shouldPersistQuery }
	};

	$effect(() => auth.onSignOut(() => void purgeQueryCache(queryClient, persister)));
	$effect(() => auth.onSignOut(() => ws.holdMessages()));
	$effect(() => auth.onForget(() => ws.forgetMessages()));

	// Restore-time reconciliation: drop persisted conversations, and IndexedDB
	// attachment records, whose session is archived or no longer in the
	// restored list (plus, for attachments, anything long untouched).
	function purgeStaleConversations() {
		if (!auth.checking && !auth.isAuthed) {
			void purgeQueryCache(queryClient, persister);
			return;
		}
		const live = queryClient.getQueryData<SessionListResponse>(qk.sessions(false));
		void attachmentStore.sweep(live?.sessions ?? null);
		if (!live) return;
		const keep = new Set(live.sessions.filter((s) => s.status !== 'archived').map((s) => s.id));
		for (const q of queryClient.getQueryCache().findAll({ queryKey: qk.conversationAll })) {
			const sid = q.queryKey[1] as string;
			if (!keep.has(sid)) queryClient.removeQueries({ queryKey: q.queryKey, exact: true });
		}
	}

	// Probe the `HttpOnly` auth cookie once on load to learn whether we're already
	// signed in — the token isn't readable from JS.
	$effect(() => {
		let cancelled = false;
		let unsubscribe = () => {};
		void bootCapabilities(fetch, apiBase()).then((caps) => {
			if (cancelled) return;
			if (caps) queryClient.setQueryData(qk.capabilities, caps);
			workspaceAvailable = workspaceSupported(caps);
			// A later answer (read at sign-in) can switch off the page already
			// loaded, so its `requireFeature` runs again.
			unsubscribe = onCapabilities((next) => {
				queryClient.setQueryData(qk.capabilities, next);
				workspaceAvailable = workspaceSupported(next);
				void refreshAll();
			});
			if (workspaceAvailable) void auth.init();
		});
		return () => {
			cancelled = true;
			unsubscribe();
		};
	});

	// A request that hangs is no failure to the browser: say so instead of
	// showing an empty page.
	const starting = $derived(workspaceAvailable === null || (workspaceAvailable && auth.checking));
	$effect(() => {
		if (!starting) return;
		const timer = setTimeout(() => backendHealth.reportSilence(), START_PATIENCE_MS);
		return () => clearTimeout(timer);
	});

	// Who talks in a call is there without touching anything. The read marks keep the stricter rule.
	const talking = $derived(liveSession.active && !liveSession.voice.muted && !liveSession.voice.asleep);
	$effect(() => ws.present(attention.here || talking));
	// Keep the websocket alive whenever we hold a valid cookie session.
	$effect(() => {
		if (workspaceAvailable === true && auth.isAuthed) {
			ws.resumeMessages();
			ws.connect();
		} else ws.disconnect();
	});

	$effect(() => ws.onSessionEnded((ev) => sessionFailureToast(ev, (href) => void goto(href))));

	// Pull server-persisted user settings once a token is established.
	// `load()` is idempotent (runs once) and tolerates 401/offline by keeping the
	// localStorage-cached / default state, so it's safe to call on every auth flip.
	$effect(() => {
		if (workspaceAvailable === true && auth.isAuthed) void settings.load();
	});

	$effect(() => {
		if (workspaceAvailable === true && auth.isAuthed && hasFeature('drafts')) void serverDrafts.load();
	});

	// The guided tours spotlight elements behind the login, so they mount once
	// a session exists; `mountJourneys` is idempotent across auth flips.
	$effect(() => {
		if (workspaceAvailable === true && auth.isAuthed) void mountJourneys(queryClient);
	});

</script>

<PersistQueryClientProvider
	client={queryClient}
	persistOptions={persistOptions}
	onSuccess={purgeStaleConversations}
>
	<!-- Remount the tree on a language flip so labels captured in component-init
	     `const`s (not just reactive template reads) re-localize live. -->
	{#key locale.current}
		{#if backendHealth.outage === 'offline'}
			<MaintenanceScreen
				nextRetryAt={backendHealth.nextRetryAt}
				probing={backendHealth.probing}
				onretry={() => backendHealth.retryNow()}
			/>
		{:else if workspaceAvailable === false}
			<HeadlessServerNotice />
		{:else if workspaceAvailable === true && auth.isAuthed}
			<div class="app">
				<Header />
				<main
					class="content"
					class:app={isFullPage}
					class:fit={isContext}
					class:dock-left={!!docks?.left}
					class:dock-right={!!docks?.right}
					style:--dock-left-w={docks?.left ?? undefined}
					style:--dock-right-w={docks?.right ?? undefined}
				>
					{#if isFullPage}
						{@render children?.()}
					{:else}
						<Container size={contentSize}>
							{@render children?.()}
						</Container>
					{/if}
				</main>
				<MainNav />
			</div>
			{#if pluginSpawn.prefill}
				<SpawnModal
					prefill={pluginSpawn.prefill}
					onclose={() => pluginSpawn.close()}
					onspawned={() => void queryClient.invalidateQueries({ queryKey: qk.sessionsAll })}
				/>
			{/if}
			<FeedbackPanel {serverVersion} route={() => page.route.id} />
		{:else if workspaceAvailable === true && page.route.id === '/cctuiverse/join'}
			<main class="content">{@render children?.()}</main>
		{:else if workspaceAvailable === true && !auth.checking}
			<Login />
		{/if}
	{/key}
	<!-- Outside the key and the outage screen above: both rebuild the app, and
	     live voice goes on through them. -->
	<LiveVoiceHost signedIn={workspaceAvailable === true && auth.isAuthed} />
	<ShareTargetsHost signedIn={workspaceAvailable === true && auth.isAuthed} />
	<SlowLoadLine />
	<div class="toaster-host"><Toaster position={settings.toastPosition} /></div>
</PersistQueryClientProvider>

<style>
	/* The kit Toaster already adds --safe-bottom; the offset lifts it over the
	   bottom nav or the composer, whichever reaches higher, and over the live
	   voice bubble and a call on another device while they show. */
	.toaster-host {
		--toaster-offset: calc(
			max(var(--bottom-chrome), var(--composer-clear, 0px)) - var(--safe-bottom) +
				var(--voice-elsewhere-room, 0px)
		);
	}
	.app {
		min-height: 100dvh;
		display: flex;
		flex-direction: column;
	}
	.content {
		flex: 1;
		/* clear the fixed header and bottom nav (+ safe areas) */
		padding-top: calc(var(--header-h) + var(--safe-top) + var(--sp-3));
		padding-bottom: calc(var(--bottom-chrome) + var(--sp-4));
	}
	/* Reserve the docked panels' edges (Sessions screen only). */
	.content.dock-left {
		padding-left: var(--dock-left-w);
	}
	.content.dock-right {
		padding-right: var(--dock-right-w);
	}
	/* A full-page plugin fills the viewport between header and nav and scrolls
	   internally, so drop the content padding and pin a definite height. */
	.content.app {
		display: flex;
		flex-direction: column;
		height: 100dvh;
		padding-top: calc(var(--header-h) + var(--safe-top));
		padding-bottom: var(--bottom-chrome);
	}
	/* `flex: 1` would make the flex basis 0 and let the automatic minimum size
	   floor this at the page's min-content height — the window height is the
	   whole point here, so opt out of flexing and let the page scroll inside. */
	.content.fit {
		flex: none;
		min-height: 0;
		overflow: hidden;
	}
</style>
