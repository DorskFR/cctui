// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync } from 'svelte';
import { QueryClient } from '@tanstack/svelte-query';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SessionListResponse } from '@bindings/SessionListResponse';
import type { Label } from '@bindings/Label';

const { goto } = vi.hoisted(() => ({ goto: vi.fn() }));
vi.mock('$app/navigation', () => ({ goto }));
import { ApiError } from '#lib/api.ts';
import { wordStart } from '#lib/search.ts';
import { m } from '#lib/paraglide/messages.js';
import { qk } from '#lib/queries/index.ts';
import {
	LIST_HIDDEN,
	LIST_LABELS,
	LIST_SECTION,
	LIST_TILE_SECTION,
	type SpawnSlotPayload
} from '#lib/drafts.ts';
import { mergeDefaults, type SessionListSettings } from '#lib/settings.svelte.ts';
import { sessionsView } from '#lib/sessionsView.svelte.ts';
import { SessionsPage, type SessionsPageDeps, type SpawnForm } from './sessionsPage.svelte';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';

function session(over: Partial<SessionListItem>): SessionListItem {
	return {
		id: 'sess',
		name: '',
		labels: [],
		working_dir: '/w',
		machine_id: 'm1',
		unread_count: 0,
		status: 'active',
		bucket: 'working',
		pinned: false,
		...over
	} as SessionListItem;
}

const label = (id: string): Label => ({ id, name: id, color: '#fff' }) as Label;

const defaultSettings = (): SessionListSettings =>
	({
		sort: 'activity',
		sortDir: 'desc',
		sectionSorts: {},
		view: 'list',
		density: 'normal',
		section: '',
		labelFilter: [],
		colorBy: 'none',
		groupBy: 'status',
		width: 'default',
		accountNames: false
	}) as SessionListSettings;

function harness(over: Partial<SessionsPageDeps> = {}, stored: Record<string, string> = {}) {
	const store = new Map(Object.entries(stored));
	let items = $state.raw<SessionListItem[]>([]);
	let all = $state.raw<SessionListItem[]>([]);
	let labels = $state.raw<Label[] | undefined>(undefined);
	let slot: SpawnSlotPayload | null = null;
	const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	const sessionList = $state(defaultSettings());
	const settings = {
		state: { sessionList },
		setSessionList(patch: Partial<SessionListSettings>) {
			Object.assign(sessionList, patch);
		},
		archiveDoneButton: false
	};
	const toasts = { ok: vi.fn(), error: vi.fn() };
	const api = {
		session: vi.fn(async (id: string) => session({ id })),
		searchSessions: vi.fn(
			async (..._args: unknown[]): Promise<Partial<SessionListResponse>> => ({
				sessions: [] as SessionListItem[]
			})
		),
		brief: vi.fn(async () => ({ markdown: '' })),
		searchFieldValues: vi.fn(async () => [] as string[])
	};
	const actions = {
		archive: vi.fn(async () => {}),
		unarchive: vi.fn(async () => {}),
		archiveMany: vi.fn(async (ids: string[]) => ({ archived: ids.length, skipped_pinned: [] as string[] })),
		unarchiveMany: vi.fn(async () => {}),
		pin: vi.fn(async () => {}),
		unpin: vi.fn(async () => {}),
		createLabel: vi.fn(),
		attachLabel: vi.fn(),
		detachLabel: vi.fn(),
		updateLabel: vi.fn(),
		deleteLabel: vi.fn(),
		launchDraft: vi.fn(async () => {}),
		discardDraft: vi.fn(async () => {}),
		cancelDraftLaunch: vi.fn(async () => {}),
		updateDraft: vi.fn(async () => {}),
		spawn: vi.fn(async () => ({ command_id: 7 }))
	};
	const deps: SessionsPageDeps = {
		store: { get: (k) => store.get(k) ?? '', set: (k, v) => void store.set(k, v) },
		settings,
		toasts,
		api: api as unknown as SessionsPageDeps['api'],
		actions: actions as unknown as SessionsPageDeps['actions'],
		queryClient,
		invalidateSessions: vi.fn(() => void queryClient.invalidateQueries({ queryKey: qk.sessionsAll })),
		refetchLive: vi.fn(async () => {}),
		dockLayout: () => ({
			conversation: null,
			spawn: null,
			stats: null,
			spawnMinified: false,
			stacked: false,
			spawnWidth: null,
			statsWidth: null,
			spawnOffset: null,
			left: null,
			right: null
		}),
		spawnSlot: {
			currentKey: () => 'slot',
			read: () => slot,
			write: vi.fn(),
			clear: vi.fn()
		},
		sessions: () => items,
		sessionsLoading: () => false,
		allSessions: () => all,
		labels: () => labels,
		renderedOrder: () => [],
		...over
	};
	let sp!: SessionsPage;
	const stop = $effect.root(() => {
		sp = new SessionsPage(deps);
	});
	flushSync();
	return {
		sp,
		stop: () => {
			stop();
			queryClient.clear();
		},
		queryClient,
		store,
		deps,
		api,
		actions,
		toasts,
		sessionList,
		setItems: (v: SessionListItem[]) => (items = v),
		setAll: (v: SessionListItem[]) => (all = v),
		setLabels: (v: Label[] | undefined) => (labels = v),
		setSlot: (v: SpawnSlotPayload | null) => (slot = v)
	};
}

let cleanup: (() => void)[] = [];
const make = (...args: Parameters<typeof harness>) => {
	const h = harness(...args);
	cleanup.push(h.stop);
	return h;
};

beforeEach(() => {
	vi.useFakeTimers();
});
afterEach(() => {
	sessionsView.mode = 'list';
	sessionsView.wide = true;
	for (const stop of cleanup) stop();
	cleanup = [];
	vi.useRealTimers();
});

describe('SessionsPage — persisted preferences', () => {
	it('restores view, sections, hidden sections and label filter from the store', () => {
		const { sp } = make(
			{},
			{
				[LIST_SECTION]: 'live,archived',
				[LIST_HIDDEN]: 'done,drafts',
				[LIST_LABELS]: 'a,b'
			}
		);
		sessionsView.mode = 'grid';
		expect(sp.viewMode).toBe('grid');
		expect(sp.cardView).toBe(true);
		expect([...sp.sections]).toEqual(['live', 'archived']);
		expect(sp.showArchived).toBe(true);
		expect([...sp.hiddenSections]).toEqual(['done', 'drafts']);
		expect([...sp.labelFilter]).toEqual(['a', 'b']);
	});

	it('falls back to the default sections when nothing is stored', () => {
		const { sp } = make();
		expect([...sp.sections]).toEqual(['starred', 'live', 'dispatched']);
		expect(sp.cardView).toBe(false);
		expect(sp.viewMode).toBe('list');
	});

	it('gives tiles their own section set, with dispatched off', () => {
		const { sp, store } = make();
		sessionsView.mode = 'tiles';
		expect(sp.viewMode).toBe('tiles');
		expect(sp.tiles).toBe(true);
		// Dispatched is on for the list and off for tiles, which show every match at once.
		expect([...sp.sections]).toEqual(['starred', 'live']);
		expect([...sp.listSections]).toEqual(['starred', 'live', 'dispatched']);
		sp.sections = new Set(['live', 'dispatched']);
		flushSync();
		expect(store.get(LIST_TILE_SECTION)).toBe('live,dispatched');
		expect(store.get(LIST_SECTION)).toBe('starred,live,dispatched');
	});

	it('falls back to the default view below the tiles breakpoint', () => {
		const { sp } = make();
		sessionsView.mode = 'tiles';
		sessionsView.wide = false;
		expect(sp.tiles).toBe(false);
		expect(sp.view).toBe('list');
		// The choice is kept, not overwritten: a wider window gets tiles back.
		expect(sp.viewMode).toBe('tiles');
		sessionsView.wide = true;
		expect(sp.tiles).toBe(true);
	});

	it('writes every preference back as it changes', () => {
		const { sp, store } = make();
		sp.sections = new Set(['archived']);
		sp.toggleSection('working');
		sp.labelFilter = new Set(['x']);
		flushSync();
		expect(store.get(LIST_SECTION)).toBe('archived');
		expect(store.get(LIST_HIDDEN)).toBe('working');
		expect(store.get(LIST_LABELS)).toBe('x');
		sp.toggleSection('working');
		flushSync();
		expect(store.get(LIST_HIDDEN)).toBe('');
	});

	it('prunes deleted label ids only once the label set has loaded', () => {
		const { sp, setLabels } = make({}, { [LIST_LABELS]: 'keep,gone' });
		flushSync();
		expect([...sp.labelFilter]).toEqual(['keep', 'gone']);
		setLabels([label('keep')]);
		flushSync();
		expect([...sp.labelFilter]).toEqual(['keep']);
	});
});

describe('SessionsPage — filtering', () => {
	it('matches on any selected label (OR) and passes everything with no filter', () => {
		const { sp } = make();
		const a = session({ id: 'a', labels: [label('l1')] });
		const b = session({ id: 'b', labels: [label('l2')] });
		expect(sp.matchesLabelFilter(a)).toBe(true);
		sp.labelFilter = new Set(['l1', 'l3']);
		expect(sp.matchesLabelFilter(a)).toBe(true);
		expect(sp.matchesLabelFilter(b)).toBe(false);
	});

	it('keepRow honours the enabled sections, the unread toggle and the label filter', () => {
		const { sp } = make();
		const live = session({ id: 'live', unread_count: 0 });
		const archived = session({ id: 'arch', status: 'archived' });
		expect(sp.keepRow(live)).toBe(true);
		expect(sp.keepRow(archived)).toBe(false);
		sp.sections = new Set(['live', 'archived', 'unread']);
		expect(sp.keepRow(archived)).toBe(false);
		expect(sp.keepRow(session({ id: 'arch2', status: 'archived', unread_count: 2 }))).toBe(true);
		sp.sections = new Set(['live']);
		sp.labelFilter = new Set(['l1']);
		expect(sp.keepRow(live)).toBe(false);
	});

	it('narrows the list by client-side clauses once the query settles', async () => {
		const { sp } = make();
		sp.rawQuery = 'id:abc';
		expect(sp.query).toBe('');
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		expect(sp.query).toBe('id:abc');
		expect(sp.matchesClient(session({ id: 'abcdef' }))).toBe(true);
		expect(sp.matchesClient(session({ id: 'zzz' }))).toBe(false);
	});

	it('feeds the label and client predicates into the list controller buckets', () => {
		const { sp, setItems } = make();
		setItems([
			session({ id: 'a', labels: [label('l1')] }),
			session({ id: 'b', labels: [] })
		]);
		sp.labelFilter = new Set(['l1']);
		const working = sp.list.groups.find((g) => g.key === 'working')!;
		expect(working.sessions.map((s) => s.id)).toEqual(['a']);
	});
});

describe('SessionsPage — sort', () => {
	it('reads the sort state from settings and orders the buckets with it', () => {
		const { sp, setItems, sessionList } = make();
		setItems([session({ id: 'b', name: 'beta' }), session({ id: 'a', name: 'alpha' })]);
		expect(sp.sortState).toEqual({ sort: 'activity', sortDir: 'desc' });
		expect(sp.list.groups.find((g) => g.key === 'working')!.sessions.map((s) => s.id)).toEqual([
			'b',
			'a'
		]);
		sessionList.sort = 'name';
		sessionList.sortDir = 'asc';
		expect(sp.list.groups.find((g) => g.key === 'working')!.sessions.map((s) => s.id)).toEqual([
			'a',
			'b'
		]);
	});

	it('selectSort picks a new field at its natural direction and flips the active one', () => {
		const { sp } = make();
		sp.selectSort('working', 'name');
		expect(sp.sortOf('working')).toEqual({ sort: 'name', sortDir: 'asc' });
		sp.selectSort('working', 'name');
		expect(sp.sortOf('working')).toEqual({ sort: 'name', sortDir: 'desc' });
		sp.selectSort('working', 'created');
		expect(sp.sortOf('working')).toEqual({ sort: 'created', sortDir: 'desc' });
	});

	const ids = (sp: SessionsPage, key: string) =>
		sp.list.groups.find((g) => g.key === key)!.sessions.map((s) => s.id);
	const twoBuckets = () => [
		session({ id: 'wb', name: 'beta', bucket: 'working', registered_at: '2024-01-01T00:00:00Z' }),
		session({ id: 'wa', name: 'alpha', bucket: 'working', registered_at: '2020-01-01T00:00:00Z' }),
		session({ id: 'bb', name: 'beta', bucket: 'blocked', registered_at: '2024-01-01T00:00:00Z' }),
		session({ id: 'ba', name: 'alpha', bucket: 'blocked', registered_at: '2020-01-01T00:00:00Z' })
	];

	it('selecting_a_sort_in_one_section_leaves_others_unchanged', () => {
		const { sp, setItems, sessionList } = make();
		setItems(twoBuckets());
		const blockedBefore = ids(sp, 'blocked');
		sp.selectSort('working', 'name');
		expect(sp.sortOf('working')).toEqual({ sort: 'name', sortDir: 'asc' });
		expect(ids(sp, 'working')).toEqual(['wa', 'wb']);
		expect(sp.sortOf('blocked')).toEqual({ sort: 'activity', sortDir: 'desc' });
		expect(ids(sp, 'blocked')).toEqual(blockedBefore);
		expect(sessionList).toMatchObject({ sort: 'activity', sortDir: 'desc' });
	});

	it('per_section_sort_survives_reload', () => {
		const first = make();
		first.sp.selectSort('working', 'created');
		const persisted = JSON.parse(JSON.stringify({ sessionList: first.sessionList }));

		const { sp, setItems, sessionList } = make();
		Object.assign(sessionList, mergeDefaults(persisted).sessionList);
		setItems(twoBuckets());
		expect(sp.sortOf('working')).toEqual({ sort: 'created', sortDir: 'desc' });
		expect(ids(sp, 'working')).toEqual(['wb', 'wa']);
		expect(sp.sortOf('blocked')).toEqual({ sort: 'activity', sortDir: 'desc' });
	});

	it('reselecting_active_field_toggles_direction_in_that_section_only', () => {
		const { sp, setItems } = make();
		setItems(twoBuckets());
		sp.selectSort('working', 'name');
		sp.selectSort('blocked', 'name');
		sp.selectSort('working', 'name');
		expect(sp.sortOf('working')).toEqual({ sort: 'name', sortDir: 'desc' });
		expect(ids(sp, 'working')).toEqual(['wb', 'wa']);
		expect(sp.sortOf('blocked')).toEqual({ sort: 'name', sortDir: 'asc' });
		expect(ids(sp, 'blocked')).toEqual(['ba', 'bb']);
	});

	it('a section without its own sort follows the global default', () => {
		const { sp, sessionList } = make();
		sp.selectSort('working', 'name');
		sessionList.sort = 'created';
		sessionList.sortDir = 'asc';
		expect(sp.sortOf('done')).toEqual({ sort: 'created', sortDir: 'asc' });
		expect(sp.sortOf('working')).toEqual({ sort: 'name', sortDir: 'asc' });
	});

	it('group-by sections sort by their own key', () => {
		const { sp, setItems, sessionList } = make();
		sessionList.groupBy = 'working_dir';
		setItems([
			session({ id: 'xb', name: 'beta', working_dir: '/x' }),
			session({ id: 'xa', name: 'alpha', working_dir: '/x' }),
			session({ id: 'yb', name: 'beta', working_dir: '/y' }),
			session({ id: 'ya', name: 'alpha', working_dir: '/y' })
		]);
		const rows = (k: string) =>
			sp.list.groupedSections.find((g) => `dim:${g.key}` === k)!.sessions.map((s) => s.id);
		const [x, y] = sp.list.groupedSections.map((g) => `dim:${g.key}`);
		const yBefore = rows(y);
		sp.selectSort(x, 'name');
		expect(rows(x)).toEqual(['xa', 'xb']);
		expect(rows(y)).toEqual(yBefore);
	});

	it('tiles_sort_can_be_changed_and_survives_reload', () => {
		const tileIds = (sp: SessionsPage) => sp.tileSessions.map((s) => s.id);
		const first = make();
		sessionsView.mode = 'tiles';
		first.setItems(twoBuckets());
		flushSync();
		expect(tileIds(first.sp)).toEqual(['wb', 'wa', 'bb', 'ba']);
		first.sp.selectTileSort('name');
		flushSync();
		expect(first.sp.tileSort).toEqual({ sort: 'name', sortDir: 'asc' });
		expect(tileIds(first.sp).slice(0, 2).sort()).toEqual(['ba', 'wa']);
		expect(first.sessionList).toMatchObject({ sort: 'activity', sortDir: 'desc' });
		expect(first.sp.sortOf('working')).toEqual({ sort: 'activity', sortDir: 'desc' });
		const persisted = JSON.parse(JSON.stringify({ sessionList: first.sessionList }));

		const { sp, setItems, sessionList } = make();
		Object.assign(sessionList, mergeDefaults(persisted).sessionList);
		setItems(twoBuckets());
		flushSync();
		expect(sp.tileSort).toEqual({ sort: 'name', sortDir: 'asc' });
		expect(tileIds(sp).slice(0, 2).sort()).toEqual(['ba', 'wa']);
		expect(tileIds(sp).slice(2).sort()).toEqual(['bb', 'wb']);
	});

	it('changing_default_sort_resorts_only_sections_without_their_own', () => {
		const { sp, setItems, sessionList } = make();
		setItems(twoBuckets());
		sp.selectSort('working', 'created');
		expect(ids(sp, 'working')).toEqual(['wb', 'wa']);
		expect(ids(sp, 'blocked')).toEqual(['bb', 'ba']);
		sp.selectDefaultSort('name');
		expect(sessionList).toMatchObject({ sort: 'name', sortDir: 'asc' });
		expect(sp.sortOf('blocked')).toEqual({ sort: 'name', sortDir: 'asc' });
		expect(ids(sp, 'blocked')).toEqual(['ba', 'bb']);
		expect(sp.sortOf('working')).toEqual({ sort: 'created', sortDir: 'desc' });
		expect(ids(sp, 'working')).toEqual(['wb', 'wa']);
		sp.selectDefaultSort('name');
		expect(sessionList).toMatchObject({ sort: 'name', sortDir: 'desc' });
		expect(ids(sp, 'blocked')).toEqual(['bb', 'ba']);
	});

	it('maps the color-by "status" choice to none', () => {
		const { sp, sessionList } = make();
		sp.setColorBy('status');
		expect(sessionList.colorBy).toBe('none');
		sp.setColorBy('label');
		expect(sessionList.colorBy).toBe('label');
	});
});

describe('SessionsPage — search and archive pager', () => {
	it('stays idle with no query and no archived section', () => {
		const { sp, api } = make();
		expect(sp.pagerActive).toBe(false);
		expect(api.searchSessions).not.toHaveBeenCalled();
	});

	it('browses the archive when the archived section is enabled', async () => {
		const { sp, api } = make();
		api.searchSessions.mockResolvedValueOnce({
			sessions: [session({ id: 'old', status: 'archived' })]
		});
		sp.sections = new Set(['live', 'archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenCalledWith('', true, 50, 0, null, expect.any(AbortSignal), false, true);
		expect(sp.pageRows.map((s) => s.id)).toEqual(['old']);
		expect(sp.pageDone).toBe(true);
		expect(sp.pageLoading).toBe(false);
	});

	it('searches with the live-only scope and reloads page 0 when the query changes', async () => {
		const { sp, api } = make();
		sp.rawQuery = 'needle';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.searching).toBe(true);
		expect(sp.searchTerms).toEqual([wordStart('needle')]);
		expect(api.searchSessions).toHaveBeenLastCalledWith('needle', false, 50, 0, null, expect.any(AbortSignal));
		sp.rawQuery = 'other';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenLastCalledWith('other', false, 50, 0, null, expect.any(AbortSignal));
		expect(api.searchSessions).toHaveBeenCalledTimes(2);
	});

	it('appends the next page from the current offset', async () => {
		const { sp, api } = make();
		const full = Array.from({ length: 50 }, (_, i) => session({ id: `s${i}`, status: 'archived' }));
		api.searchSessions.mockResolvedValueOnce({ sessions: full });
		sp.sections = new Set(['archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageDone).toBe(false);
		api.searchSessions.mockResolvedValueOnce({ sessions: [session({ id: 'tail', status: 'archived' })] });
		await sp.loadMore();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenLastCalledWith('', true, 50, 50, null, expect.any(AbortSignal), false, true);
		expect(sp.pageRows).toHaveLength(51);
		expect(sp.pageDone).toBe(true);
	});

	it('surfaces a failed page load and retries on the next sessions invalidation', async () => {
		const { sp, api, actions } = make();
		api.searchSessions.mockRejectedValueOnce(new Error('boom'));
		sp.sections = new Set(['archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageError).toBe('boom');
		await sp.runArchive(['p']);
		expect(actions.archiveMany).toHaveBeenCalledWith(['p']);
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageError).toBe('');
		expect(api.searchSessions).toHaveBeenCalledTimes(2);
	});

	it('shows a drawer archive in the open Archived section and drops it on undo, without a reload', async () => {
		const { sp, api, queryClient } = make();
		const old = session({ id: 'old', status: 'archived' });
		const fresh = session({ id: 'fresh', status: 'archived' });
		api.searchSessions.mockResolvedValue({ sessions: [old] });
		sp.sections = new Set(['live', 'archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageRows.map((s) => s.id)).toEqual(['old']);

		api.searchSessions.mockResolvedValue({ sessions: [fresh, old] });
		await queryClient.invalidateQueries({ queryKey: qk.sessionsAll });
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageRows.map((s) => s.id)).toEqual(['fresh', 'old']);

		api.searchSessions.mockResolvedValue({ sessions: [old] });
		await queryClient.invalidateQueries({ queryKey: qk.sessionsAll });
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageRows.map((s) => s.id)).toEqual(['old']);
	});

	it('refetches open search results when a WS change tick invalidates the session lists', async () => {
		const { sp, api, queryClient } = make();
		sp.sections = new Set(['live', 'archived']);
		api.searchSessions.mockResolvedValue({ sessions: [session({ id: 'hit' })] });
		sp.rawQuery = 'needle';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageRows.map((s) => [s.id, s.status])).toEqual([['hit', 'active']]);

		api.searchSessions.mockResolvedValue({ sessions: [session({ id: 'hit', status: 'archived' })] });
		await queryClient.invalidateQueries({ queryKey: qk.sessionsAll });
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenLastCalledWith('needle', true, 50, 0, null, expect.any(AbortSignal), false, true);
		expect(sp.pageRows.map((s) => [s.id, s.status])).toEqual([['hit', 'archived']]);
	});

	it('pages by the server cursor and flags a partial scan', async () => {
		const { sp, api } = make();
		api.searchSessions.mockResolvedValueOnce({
			sessions: [session({ id: 'hit' })],
			parents: [],
			next_cursor: '123:hit',
			partial: true
		});
		sp.rawQuery = 'needle';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pagePartial).toBe(true);
		expect(sp.pageDone).toBe(false);
		api.searchSessions.mockResolvedValueOnce({
			sessions: [],
			parents: [],
			next_cursor: null,
			partial: false
		});
		await sp.loadMore();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenLastCalledWith(
			'needle',
			false,
			50,
			1,
			'123:hit',
			expect.any(AbortSignal)
		);
		expect(sp.pagePartial).toBe(false);
		expect(sp.pageDone).toBe(true);
	});

	it('aborts the in-flight search when the query changes', async () => {
		const { sp, api } = make();
		const signals: AbortSignal[] = [];
		api.searchSessions.mockImplementation((...args: unknown[]) => {
			const signal = args[5];
			if (signal instanceof AbortSignal) signals.push(signal);
			return new Promise(() => {});
		});
		sp.rawQuery = 'first';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		sp.rawQuery = 'second';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(signals).toHaveLength(2);
		expect(signals[0].aborted).toBe(true);
		expect(signals[1].aborted).toBe(false);
	});

	it('never repeats a row that shifted across a page boundary during a refetch', async () => {
		const { sp, api } = make();
		const full = Array.from({ length: 50 }, (_, i) => session({ id: `s${i}`, status: 'archived' }));
		api.searchSessions.mockResolvedValueOnce({ sessions: full });
		sp.sections = new Set(['archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		api.searchSessions.mockResolvedValueOnce({ sessions: [full[49], session({ id: 'tail', status: 'archived' })] });
		await sp.loadMore();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageRows).toHaveLength(51);
		expect(new Set(sp.pageRows.map((s) => s.id)).size).toBe(51);
	});

	it('keys the pager under the sessions prefix so list invalidations cover it', () => {
		expect(qk.sessionSearch('', true).slice(0, 1)).toEqual([...qk.sessionsAll]);
	});

	it('keys the dispatched exclusion only when it is on', () => {
		expect(qk.sessionSearch('q', true)).toEqual(['sessions', 'search', { q: 'q', archived: true }]);
		expect(qk.sessionSearch('q', true, false, true)).toEqual([
			'sessions',
			'search',
			{ q: 'q', archived: true, excludeDispatched: true }
		]);
		expect(qk.sessionSearch('q', true, true, true)).toEqual([
			'sessions',
			'search',
			{ q: 'q', archived: true, showHidden: true, excludeDispatched: true }
		]);
	});

	it('asks the server to drop dispatched rows exactly when the Dispatched section is off', async () => {
		const { sp, api } = make();
		sp.rawQuery = 'needle';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenLastCalledWith('needle', false, 50, 0, null, expect.any(AbortSignal));

		sp.sections = new Set(['starred', 'live']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenLastCalledWith(
			'needle',
			false,
			50,
			0,
			null,
			expect.any(AbortSignal),
			false,
			true
		);

		sp.sections = new Set(['starred', 'live', 'dispatched']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenCalledTimes(3);
		expect(api.searchSessions).toHaveBeenLastCalledWith('needle', false, 50, 0, null, expect.any(AbortSignal));
	});

	it('sends the exclusion alongside show-hidden', async () => {
		const { sp, api } = make({ showHidden: () => true });
		sp.sections = new Set(['live', 'archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenLastCalledWith('', true, 50, 0, null, expect.any(AbortSignal), true, true);
	});

	it('shows the server match count, and adding a term lowers it', async () => {
		const { sp, api } = make();
		api.searchSessions.mockImplementation(async (...args: unknown[]) => ({
			sessions: [session({ id: 'a' })],
			total: String(args[0]).includes('hook')
				? { count: 47, at_least: false }
				: { count: 50, at_least: true }
		}));
		expect(sp.matchCount).toBeNull();
		sp.rawQuery = 'kanade';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.searchTotal).toEqual({ count: 50, at_least: true });
		expect(sp.matchCount).toBe(m.sessions_search_match_count_more({ count: 50 }));

		sp.rawQuery = 'kanade hook';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.searchTotal?.count).toBe(47);
		expect(sp.matchCount).toBe(m.sessions_search_match_count({ count: 47 }));
	});

	it('has no match count while browsing the archive', async () => {
		const { sp, api } = make();
		api.searchSessions.mockResolvedValue({
			sessions: [session({ id: 'old', status: 'archived' })],
			total: { count: 9, at_least: false }
		});
		sp.sections = new Set(['live', 'archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.pageRows.map((s) => s.id)).toEqual(['old']);
		expect(sp.matchCount).toBeNull();
	});
});

describe('SessionsPage — pinned parents and the open drawer', () => {
	it('splices archived subagents of pinned parents back in and hides them from the browse', () => {
		const { sp, setItems, setAll } = make();
		setItems([session({ id: 'parent', pinned: true })]);
		setAll([
			session({ id: 'parent', pinned: true }),
			session({ id: 'kid', status: 'archived', parent_id: 'parent' })
		]);
		expect([...sp.pinnedIds]).toEqual(['parent']);
		expect(sp.pinnedArchivedKids.map((s) => s.id)).toEqual(['kid']);
		expect(sp.pinnedArchivedKidIds.has('kid')).toBe(true);
	});

	it('opens a loaded session without fetching and keeps it fresh across refetches', async () => {
		const { sp, api, setItems } = make();
		setItems([session({ id: 'a', name: 'one' })]);
		await sp.openById('a');
		expect(api.session).not.toHaveBeenCalled();
		expect(sp.openSession?.id).toBe('a');
		setItems([session({ id: 'a', name: 'renamed' })]);
		expect(sp.liveOpen?.name).toBe('renamed');
	});

	it('fetches an unknown id and keeps the URL whatever the outcome', async () => {
		goto.mockClear();
		const { sp, api, toasts } = make();
		await sp.openById('remote');
		expect(api.session).toHaveBeenCalledWith('remote');
		expect(sp.openSession?.id).toBe('remote');
		api.session.mockRejectedValueOnce(new Error('offline'));
		await sp.openById('flaky');
		expect(toasts.error).toHaveBeenCalledTimes(1);
		expect(goto).not.toHaveBeenCalled();
	});

	it('hands a deleted session to the error page under its own URL, without a toast', async () => {
		goto.mockClear();
		const { sp, api, toasts } = make();
		api.session.mockRejectedValueOnce(new ApiError(404, 'gone'));
		await sp.openById('gone');
		expect(sp.openSession).toBeNull();
		expect(goto).toHaveBeenCalledWith('/sessions/gone', { replaceState: true, invalidateAll: true });
		expect(toasts.error).not.toHaveBeenCalled();
	});

	it('opens a just-spawned id whose row 404s once, without a not-found toast', async () => {
		const { sp, api, toasts } = make();
		api.session.mockRejectedValueOnce(new ApiError(404, 'not yet'));
		const opening = sp.openById('followup', { spawned: true });
		await vi.advanceTimersByTimeAsync(500);
		await opening;
		expect(api.session).toHaveBeenCalledTimes(2);
		expect(sp.openSession?.id).toBe('followup');
		expect(toasts.error).not.toHaveBeenCalled();
		expect(sp.urlResolving).toBe(false);
	});

	it('says a spawned session is slow, not deleted, when its row never shows', async () => {
		const { sp, api, toasts } = make();
		api.session.mockRejectedValue(new ApiError(404, 'not yet'));
		const opening = sp.openById('followup', { spawned: true });
		await vi.advanceTimersByTimeAsync(16 * 500);
		await opening;
		expect(sp.openSession).toBeNull();
		expect(toasts.error).toHaveBeenCalledTimes(1);
		expect(toasts.error).toHaveBeenCalledWith(m.sessions_toast_spawn_slow());
	});

	it('drops a URL-driven open that resolves after the user navigated away', async () => {
		goto.mockClear();
		const { sp, api, toasts } = make();
		let resolve!: (s: SessionListItem) => void;
		api.session.mockImplementationOnce(() => new Promise((r) => (resolve = r)));
		const opening = sp.openById('slow');
		expect(sp.urlResolving).toBe(true);
		sp.openSession = null;
		expect(sp.urlResolving).toBe(false);
		resolve(session({ id: 'slow' }));
		await opening;
		expect(sp.openSession).toBeNull();

		api.session.mockRejectedValueOnce(new ApiError(404, 'gone'));
		const failing = sp.openById('gone');
		sp.openSession = session({ id: 'picked' });
		await failing;
		expect(sp.openSession?.id).toBe('picked');
		expect(toasts.error).not.toHaveBeenCalled();
		expect(goto).not.toHaveBeenCalled();
	});

	it('lets a direct pick win over a fork still waiting for its row', async () => {
		const { sp, api } = make();
		api.session.mockRejectedValueOnce(new ApiError(404, 'not yet'));
		const forking = sp.navigateToForked('fork');
		sp.openSession = session({ id: 'picked' });
		await vi.advanceTimersByTimeAsync(500);
		await forking;
		expect(sp.openSession?.id).toBe('picked');
	});

	it('focuses the transcript hit only for a card opened while searching', async () => {
		const { sp } = make();
		const s = session({ id: 'hit', match_seq: 4 });
		sp.openFromCard(s);
		expect(sp.focusSeq).toBeNull();
		sp.rawQuery = 'term';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		sp.openFromCard(s);
		expect(sp.focusSeq).toBe(4);
		sp.openSession = session({ id: 'other' });
		expect(sp.focusSeq).toBeNull();
	});
});

describe('SessionsPage — archive actions', () => {
	it('archives a single selection directly and leaves select mode', async () => {
		const { sp, actions, toasts } = make();
		sp.list.selecting = true;
		sp.list.selected = new Set(['a']);
		await sp.archiveSelected();
		expect(actions.archiveMany).toHaveBeenCalledWith(['a']);
		expect(toasts.ok).toHaveBeenCalled();
		expect(sp.list.selecting).toBe(false);
		expect(sp.archiveConfirm.pending).toBeNull();
	});

	it('routes a multi-selection through the confirm dialog', async () => {
		const { sp, actions } = make();
		sp.list.selected = new Set(['a', 'b']);
		await sp.archiveSelected();
		expect(actions.archiveMany).not.toHaveBeenCalled();
		expect(sp.archiveConfirm.pending?.ids).toEqual(['a', 'b']);
		await sp.archiveConfirm.confirm();
		expect(actions.archiveMany).toHaveBeenCalledWith(['a', 'b']);
	});

	it('counts only what the server archived and undoes only those', async () => {
		const { sp, actions, toasts } = make();
		actions.archiveMany.mockResolvedValueOnce({ archived: 1, skipped_pinned: ['starred'] });
		await sp.runArchive(['plain', 'starred']);
		expect(toasts.ok).toHaveBeenCalledTimes(1);
		expect(toasts.ok.mock.calls[0][0]).toBe(m.sessions_toast_archived({ count: 1 }));
		await toasts.ok.mock.calls[0][2].run();
		expect(actions.unarchiveMany).toHaveBeenCalledWith(['plain']);
	});

	it('claims no archive when every id was refused', async () => {
		const { sp, actions, toasts } = make();
		actions.archiveMany.mockResolvedValueOnce({ archived: 0, skipped_pinned: ['starred'] });
		await sp.runArchive(['starred']);
		expect(toasts.ok).not.toHaveBeenCalled();
	});

	it('swipe toggles by status and offers undo only for an archive', async () => {
		const { sp, actions, toasts } = make();
		await sp.swipeArchive(session({ id: 'live' }));
		expect(actions.archive).toHaveBeenCalledWith('live');
		expect(toasts.ok.mock.calls[0][2]).toBeDefined();
		await sp.swipeArchive(session({ id: 'old', status: 'archived' }));
		expect(actions.unarchive).toHaveBeenCalledWith('old');
		expect(toasts.ok.mock.calls[1][2]).toBeUndefined();
	});
});

describe('SessionsPage — spawn form and drafts', () => {
	it('opens the modal when nothing is docked, and remounts the dock otherwise', () => {
		const modal = make();
		modal.sp.openSpawn({ prompt: 'x' });
		expect(modal.sp.showSpawn).toBe(true);
		expect(modal.sp.spawnPrefill).toEqual({ prompt: 'x' });
		const docked = make({
			dockLayout: () => ({
				conversation: null,
				spawn: 'right',
				stats: null,
				spawnMinified: false,
				stacked: false,
				spawnWidth: '30rem',
				statsWidth: null,
				spawnOffset: null,
				left: null,
				right: '30rem'
			})
		});
		docked.sp.openSpawn(null);
		expect(docked.sp.showSpawn).toBe(false);
		expect(docked.sp.dockEpoch).toBe(1);
	});

	it('launches and discards drafts, clearing their spawn slot', async () => {
		const { sp, actions, deps } = make();
		const d = session({ id: 'd', status: 'draft', machine_id: 'm', working_dir: '/w' });
		const launch = sp.launchDraft(d);
		expect(sp.launchingDraft).toBe('d');
		await launch;
		expect(actions.launchDraft).toHaveBeenCalledWith('d');
		expect(deps.spawnSlot.clear).toHaveBeenCalledWith('m', '/w');
		expect(sp.launchingDraft).toBeNull();
		sp.discardDraft(d);
		expect(actions.discardDraft).not.toHaveBeenCalled();
		expect(sp.discardPending?.id).toBe('d');
		await sp.confirmDiscard();
		expect(actions.discardDraft).toHaveBeenCalledWith('d');
		expect(sp.discardPending).toBeNull();
	});

	it('a draft launch refused with 428 asks, and relaunches confirmed only on confirm', async () => {
		const fetch = vi.fn(
			async () => new Response(JSON.stringify({ command_id: 'c', status: 'dispatched' }), { status: 202 })
		);
		vi.stubGlobal('fetch', fetch);
		try {
			const { sp, actions, deps, toasts } = make();
			const d = session({ id: 'd', status: 'draft', machine_id: 'm', working_dir: '/w' });
			actions.launchDraft.mockRejectedValueOnce(new ApiError(428, 'terms'));
			const cancelled = sp.launchDraft(d);
			await vi.waitFor(() => expect(sp.sharing.answer).not.toBeNull());
			sp.sharing.answer?.(false);
			await cancelled;
			expect(fetch).not.toHaveBeenCalled();
			expect(toasts.error).not.toHaveBeenCalled();
			expect(deps.spawnSlot.clear).not.toHaveBeenCalled();
			expect(sp.launchingDraft).toBeNull();

			actions.launchDraft.mockRejectedValueOnce(new ApiError(428, 'terms'));
			const confirmed = sp.launchDraft(d);
			await vi.waitFor(() => expect(sp.sharing.answer).not.toBeNull());
			sp.sharing.answer?.(true);
			await confirmed;
			const [url, init] = fetch.mock.calls[0] as unknown as [string, RequestInit];
			expect(url).toMatch(/\/sessions\/d\/launch$/);
			expect(new Headers(init.headers).get('x-cctui-confirm-sharing')).toBe('m');
			expect(deps.invalidateSessions).toHaveBeenCalled();
			expect(deps.spawnSlot.clear).toHaveBeenCalledWith('m', '/w');
			expect(toasts.ok).toHaveBeenCalledWith(m.sessions_toast_draft_launched());
		} finally {
			vi.unstubAllGlobals();
		}
	});

	it('keeps a draft when the discard is cancelled', () => {
		const { sp, actions } = make();
		sp.discardDraft(session({ id: 'd', status: 'draft' }));
		sp.cancelDiscard();
		expect(sp.discardPending).toBeNull();
		expect(actions.discardDraft).not.toHaveBeenCalled();
	});

	it('cancels a scheduled launch without touching the draft', async () => {
		const { sp, actions, deps } = make();
		const d = session({
			id: 'd',
			status: 'draft',
			machine_id: 'm',
			working_dir: '/w',
			launch_at: '2026-10-02T07:30:00Z'
		});
		await sp.cancelDraftSchedule(d);
		expect(actions.cancelDraftLaunch).toHaveBeenCalledWith('d');
		expect(actions.discardDraft).not.toHaveBeenCalled();
		expect(deps.spawnSlot.clear).not.toHaveBeenCalled();
	});

	it('edits a draft straight away when the form holds nothing else', () => {
		const { sp } = make();
		sp.editDraft(session({ id: 'd', status: 'draft' }));
		expect(sp.pendingDraftEdit).toBeNull();
		expect(sp.showSpawn).toBe(true);
		expect(sp.spawnPrefill?.draft_id).toBe('d');
	});

	it('asks first when the mounted form is dirty with another draft', async () => {
		const { sp, actions, deps } = make();
		const form: SpawnForm = {
			isDirty: () => true,
			currentDraftId: () => 'other',
			flushDraft: vi.fn(async () => true)
		};
		sp.spawnModal = form;
		sp.editDraft(session({ id: 'd', status: 'draft' }));
		expect(sp.pendingDraftEdit?.id).toBe('d');
		expect(sp.showSpawn).toBe(false);
		await sp.confirmDraftEdit(true);
		expect(form.flushDraft).toHaveBeenCalled();
		expect(actions.spawn).not.toHaveBeenCalled();
		expect(deps.spawnSlot.write).not.toHaveBeenCalled();
		expect(sp.pendingDraftEdit).toBeNull();
		expect(sp.spawnPrefill?.draft_id).toBe('d');
	});

	it('saves an unmounted dirty slot as a new draft before replacing it', async () => {
		const { sp, actions, deps, setSlot } = make();
		setSlot({ prompt: 'keep me', machine_id: 'm', working_dir: '/w' });
		sp.editDraft(session({ id: 'd', status: 'draft' }));
		expect(sp.pendingDraftEdit?.id).toBe('d');
		await sp.confirmDraftEdit(true);
		expect(actions.spawn).toHaveBeenCalledTimes(1);
		expect((actions.spawn.mock.calls[0] as unknown[])[0]).toMatchObject({ save_draft: true });
		expect(deps.spawnSlot.write).toHaveBeenCalledWith('slot', expect.objectContaining({ draftId: '7' }));
		expect(sp.spawnPrefill?.draft_id).toBe('d');
	});

	it('replaces without saving when asked to', async () => {
		const { sp, actions, setSlot } = make();
		setSlot({ prompt: 'keep me', machine_id: 'm', working_dir: '/w' });
		sp.editDraft(session({ id: 'd', status: 'draft' }));
		await sp.confirmDraftEdit(false);
		expect(actions.spawn).not.toHaveBeenCalled();
		expect(sp.spawnPrefill?.draft_id).toBe('d');
	});
});

describe('follow-up modal', () => {
	it('opens prefilled with the archive checkbox ticked', async () => {
		const { sp } = make();
		await sp.followUp(session({ id: 'src' }), 'go on');
		expect(sp.spawnPrefill).toMatchObject({ parent_session_id: 'src', archive_source: '1' });
	});

	it('stays unticked after a follow-up launched with it unticked', async () => {
		const { sp } = make({}, { cctui_followup_archive_source: '0' });
		await sp.followUp(session({ id: 'src' }));
		expect(sp.spawnPrefill?.parent_session_id).toBe('src');
		expect(sp.spawnPrefill).not.toHaveProperty('archive_source');
	});
});

describe('SessionsPage — without transcript search', () => {
	beforeEach(() => {
		setCapabilitiesForTest({ features: [], switchable: ['transcript_search'] });
	});
	afterEach(() => setCapabilitiesForTest(null));

	it('sends no search for a typed query', async () => {
		const { sp, api } = make();
		sp.rawQuery = 'needle';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.searching).toBe(false);
		expect(api.searchSessions).not.toHaveBeenCalled();
	});

	it('browses the archive through the paged listing with an empty query', async () => {
		const { sp, api } = make();
		api.searchSessions.mockResolvedValueOnce({
			sessions: [session({ id: 'old', status: 'archived' })]
		});
		sp.sections = new Set(['live', 'archived']);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenCalledExactlyOnceWith('', true, 50, 0, null, expect.any(AbortSignal), false, true);
		expect(sp.pageRows.map((s) => s.id)).toEqual(['old']);
		expect(sp.pageError).toBe('');
	});

	it('keeps a typed query out of the archive browse', async () => {
		const { sp, api } = make();
		sp.sections = new Set(['archived']);
		sp.rawQuery = 'needle';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(sp.searching).toBe(false);
		expect(api.searchSessions).toHaveBeenCalled();
		for (const call of api.searchSessions.mock.calls) expect(call[0]).toBe('');
	});

	it('still searches with the feature on', async () => {
		setCapabilitiesForTest({ features: ['transcript_search'], switchable: ['transcript_search'] });
		const { sp, api } = make();
		sp.rawQuery = 'needle';
		await vi.advanceTimersByTimeAsync(200);
		flushSync();
		await vi.advanceTimersByTimeAsync(0);
		expect(api.searchSessions).toHaveBeenCalledWith('needle', false, 50, 0, null, expect.any(AbortSignal));
	});
});

describe('SessionsPage — without organising', () => {
	const organising = (on: boolean) =>
		setCapabilitiesForTest({ features: on ? ['organising'] : [], switchable: ['organising'] });
	afterEach(() => setCapabilitiesForTest(null));

	it('ignores a stored label filter', () => {
		organising(false);
		const { sp, setItems } = make({}, { [LIST_LABELS]: 'l1' });
		setItems([session({ id: 'a', labels: [] })]);
		expect(sp.matchesLabelFilter(session({ id: 'a' }))).toBe(true);
		const working = sp.list.groups.find((g) => g.key === 'working')!;
		expect(working.sessions.map((s) => s.id)).toEqual(['a']);
	});

	it('pins and unpins nothing', async () => {
		organising(false);
		const { sp, actions, toasts } = make();
		await sp.togglePin(session({ id: 'a', pinned: false }));
		await sp.togglePin(session({ id: 'b', pinned: true }));
		expect(actions.pin).not.toHaveBeenCalled();
		expect(actions.unpin).not.toHaveBeenCalled();
		expect(toasts.ok).not.toHaveBeenCalled();
	});

	it('saves an unmounted slot as a draft without label ids', async () => {
		organising(false);
		const { sp, actions, setSlot } = make();
		setSlot({ prompt: 'keep me', machine_id: 'm', working_dir: '/w', labels: ['l1'] });
		sp.editDraft(session({ id: 'd', status: 'draft' }));
		await sp.confirmDraftEdit(true);
		expect(actions.spawn).toHaveBeenCalledTimes(1);
		expect((actions.spawn.mock.calls[0] as unknown[])[0]).not.toHaveProperty('label_ids');
	});

	it('keeps the filter, pins and draft labels with organising on', async () => {
		organising(true);
		const { sp, actions, setSlot } = make({}, { [LIST_LABELS]: 'l1' });
		expect(sp.matchesLabelFilter(session({ id: 'a' }))).toBe(false);
		await sp.togglePin(session({ id: 'a', pinned: false }));
		expect(actions.pin).toHaveBeenCalledWith('a');
		setSlot({ prompt: 'keep me', machine_id: 'm', working_dir: '/w', labels: ['l1'] });
		sp.editDraft(session({ id: 'd', status: 'draft' }));
		await sp.confirmDraftEdit(true);
		expect((actions.spawn.mock.calls[0] as unknown[])[0]).toMatchObject({ label_ids: ['l1'] });
	});
});
