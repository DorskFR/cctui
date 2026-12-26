<script lang="ts">
	import FirstRunChecklist from '#lib/components/molecules/FirstRunChecklist.svelte';
	import type { Snippet } from 'svelte';
	import { Button, Callout, Container, Spinner, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { nest, idsForSection, machineGroupLiveness, sectionVisibility } from './sessions.logic';
	import type { SessionsPage } from './sessionsPage.svelte';
	import SessionGroupHeader from './SessionGroupHeader.svelte';
	import SessionRows from './SessionRows.svelte';
	import ArchivedRows from './ArchivedRows.svelte';
	import DraftRows from './DraftRows.svelte';
	import PendingSpawnRows from './PendingSpawnRows.svelte';
	import WorkerJobRows from './WorkerJobRows.svelte';

	// The session list body: live buckets (or group-by sections), drafts, and
	// the paged archive browse / search results, each under a group header.
	let {
		sp,
		pending,
		machineLiveness
	}: {
		sp: SessionsPage;
		pending: (id: string) => number;
		machineLiveness: (name: string) => 'online' | 'stale' | 'offline' | null;
	} = $props();

	const archNest = $derived(nest(sp.pageRows));
	const archTop = $derived(
		archNest.topLevel.filter((s) => sp.keepRow(s) && !sp.pinnedArchivedKidIds.has(s.id))
	);
	const pageErrorText = $derived(
		sp.searching
			? m.sessions_search_failed({ error: sp.pageError })
			: m.sessions_archive_load_failed({ error: sp.pageError })
	);
	const vis = $derived(
		sectionVisibility({
			groups: sp.list.liveSectionCounts,
			drafts: sp.sections.has('drafts') ? sp.list.draftRows.length : null,
			archived: sp.showArchived
				? {
						rows: archTop.length,
						loading: sp.pageLoading,
						more: !sp.pageDone && sp.pageRows.length > 0,
						error: !!sp.pageError
					}
				: null
		})
	);
</script>

<!-- Shared section wrapper: card-detailed fills the content column, which the
     layout has already narrowed by whatever the docked panels reserve; every
     other view stays centered. `fullWidth` would break out to the viewport and
     reserve the docks a second time. -->
{#snippet sectionsWrap(body: Snippet)}
	{#if sp.cardView}
		<Container size="none">
			<div class="sections" data-journey="session-list">{@render body()}</div>
		</Container>
	{:else}
		<div class="sections tight" data-journey="session-list">{@render body()}</div>
	{/if}
{/snippet}

{#snippet loadMore()}
	{#if sp.pageError}
		<Callout tone="danger">{pageErrorText}</Callout>
	{:else if sp.pageLoading}
		<div class="loadmore"><Spinner label={m.common_loading()} /></div>
		{:else if !sp.pageDone && (sp.pageRows.length > 0 || sp.pagePartial)}
			<div class="loadmore">
				{#if sp.pagePartial}
					<Text tone="muted">{m.sessions_search_partial()}</Text>
				{/if}
				<Button onclick={() => sp.loadMore()}>
					{sp.pagePartial ? m.sessions_search_further() : m.sessions_load_more()}
				</Button>
			</div>
		{/if}
{/snippet}

<!-- The height floor keeps the document from collapsing under the sticky
     toolbar while a search swaps the tall live list for a short results block —
     without it the window scrollTop clamps and the bar jumps mid-type. -->
<div class="list-area">
	{#if sp.searching}
		<!-- Search results, scoped by the Archived checkbox; split Live / Archived. -->
		{#if sp.pageLoading && sp.pageRows.length === 0}
			<div class="placeholder"><Spinner label={m.common_loading()} /></div>
		{:else if sp.pageRows.length === 0 && sp.pagePartial}
			{@render loadMore()}
		{:else if sp.pageRows.length === 0}
			<div class="placeholder"><Text tone="muted">{m.sessions_search_no_match({ query: sp.serverQuery })}{sp.showArchived ? '.' : ' ' + m.sessions_search_live_only_hint()}</Text></div>
		{:else}
			{@render sectionsWrap(searchSections)}
		{/if}
	{:else}
		{@render sectionsWrap(liveSections)}
	{/if}
</div>

{#snippet searchSections()}
	<!-- Nest over the whole result set so a parent and its subagents stay
	     grouped even if they land in different status sections; then split
	     the top-level rows into Live / Archived. -->
	{@const ns = nest(sp.pageRows)}
	{@const scoped = ns.topLevel.filter(sp.keepRow)}
	{@const liveTop = scoped.filter((s) => s.status !== 'archived')}
	{@const archTop = scoped.filter((s) => s.status === 'archived')}
	{#if sp.matchCount}
		<div data-testid="search-match-count"><Text size="sm" tone="muted">{sp.matchCount}</Text></div>
	{/if}
	{#if liveTop.length > 0}
		<div class="section">
			{@render groupHeader('live', m.sessions_section_live(), liveTop.length, {
				bucket: 'live',
				archiveIds: idsForSection(liveTop, ns.childGroups)
			})}
			{#if !sp.hiddenSections.has('live')}
				<SessionRows {sp} rows={liveTop} childGroups={ns.childGroups} allowSelect={false} hl={sp.searchTerms} {pending} />
			{/if}
		</div>
	{/if}
	{#if sp.showArchived && archTop.length > 0}
		<div class="section">
			{@render groupHeader('archived', m.sessions_section_archived(), archTop.length, { bucket: 'archived' })}
			{#if !sp.hiddenSections.has('archived')}
				<ArchivedRows {sp} rows={archTop} childGroups={ns.childGroups} hl={sp.searchTerms} {pending} />
			{/if}
		</div>
	{/if}
	{#if scoped.length === 0}
		<div class="placeholder"><Text tone="muted">{m.sessions_search_no_sections()}</Text></div>
	{/if}
	{@render loadMore()}
{/snippet}

{#snippet groupHeader(
	key: string,
	label: string,
	count: number,
	opts: {
		hue?: number | null;
		bucket?: string | null;
		machine?: string | null;
		sessions?: SessionListItem[];
		archiveIds?: string[];
	}
)}
	<SessionGroupHeader
		{sp}
		{key}
		{label}
		{count}
		hue={opts.hue}
		bucket={opts.bucket}
		machine={opts.machine}
		liveness={opts.machine
			? machineGroupLiveness(machineLiveness(opts.machine), opts.sessions ?? [])
			: null}
		archiveIds={opts.archiveIds}
	/>
{/snippet}

{#snippet liveSections()}
		<WorkerJobRows />
		<PendingSpawnRows {sp} />
		{#if sp.sessionsLoading}
			<div class="placeholder"><Spinner label={m.common_loading()} /></div>
		{:else if vis.empty}
			<div class="placeholder">
				<Text tone="muted">{m.sessions_empty_sections()}</Text>
				<FirstRunChecklist onnew={() => sp.openSpawn(null)} />
			</div>
		{:else if sp.groupBy !== 'status'}
			{#each sp.list.groupedSections.filter((g) => vis.groups.has(`dim:${g.key}`)) as g (g.key)}
				{@const key = `dim:${g.key}`}
				<div class="section">
					{@render groupHeader(key, g.label, g.sessions.length, {
						hue: g.hue,
						machine: sp.groupBy === 'machine' && g.hue !== null ? g.label : null,
						sessions: g.sessions,
						archiveIds: idsForSection(g.sessions, sp.childGroupsOf)
					})}
					{#if !sp.hiddenSections.has(key)}
						<SessionRows {sp} rows={g.sessions} childGroups={sp.childGroupsOf} allowSelect={true} hl={[]} {pending} />
					{/if}
				</div>
			{/each}
		{:else}
			{#each sp.list.groups.filter((g) => vis.groups.has(g.key)) as g (g.key)}
				<div class="section" data-journey="section" data-journey-key={g.key}>
					{@render groupHeader(g.key, g.label, g.sessions.length, {
						bucket: g.key,
						archiveIds:
							g.key !== 'done' || sp.archiveDoneButton
								? idsForSection(g.sessions, sp.childGroupsOf)
								: undefined
					})}
					{#if !sp.hiddenSections.has(g.key)}
						<SessionRows {sp} rows={g.sessions} childGroups={sp.childGroupsOf} allowSelect={true} hl={[]} {pending} />
					{/if}
				</div>
			{/each}
		{/if}

		{#if vis.drafts}
			<div class="section" data-journey="section" data-journey-key="drafts">
				{@render groupHeader('drafts', m.sessions_section_drafts(), sp.list.draftRows.length, { bucket: 'drafts' })}
				{#if !sp.hiddenSections.has('drafts')}
					<DraftRows {sp} rows={sp.list.draftRows} />
				{/if}
			</div>
		{/if}

		{#if vis.archived}
			<div class="section">
				{@render groupHeader('archived', m.sessions_section_archived(), archTop.length, { bucket: 'archived' })}
				{#if !sp.hiddenSections.has('archived')}
					<ArchivedRows {sp} rows={archTop} childGroups={archNest.childGroups} hl={sp.searchTerms} {pending} />
					{@render loadMore()}
				{/if}
			</div>
		{/if}
{/snippet}

<style>
	/* Height floor so swapping the live list for short search results can't
	   shrink the document under the sticky bar and clamp the scroll position. */
	.list-area {
		min-height: 60vh;
	}
	/* Two-axis spacing: the outer container owns the inter-section gap;
	   each .section owns its row gap. Every section break — Pinned, Working,
	   Dispatched, Archived — is the same sp-6, with no header margins or
	   sibling-combinator patches that broke whenever Archived was its own block. */
	.sections {
		display: flex;
		flex-direction: column;
		gap: var(--sp-6);
	}
	.section {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	.sections.tight .section {
		gap: var(--sp-1);
	}
	.loadmore {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: center;
		gap: var(--sp-3);
		padding: var(--sp-3) 0;
	}
	.sections {
		container-type: inline-size;
	}
</style>
