import { untrack } from "svelte";
import { goto } from "$app/navigation";
import {
  createInfiniteQuery,
  type CreateInfiniteQueryResult,
  type InfiniteData,
  type QueryClient,
} from "@tanstack/svelte-query";
import type { SessionListItem } from "@bindings/SessionListItem";
import type { SessionListResponse } from "@bindings/SessionListResponse";
import type { Label } from "@bindings/Label";
import type { LabelOwner } from "#lib/labels.ts";
import { qk, type endpoints, type useSessionActions } from "#lib/queries/index.ts";
import type { toasts, ToastAction } from "#lib/toast.svelte.ts";
import type { DockLayout } from "#lib/dock.ts";
import type { SessionListSettings } from "#lib/settings.svelte.ts";
import {
  FOLLOWUP_ARCHIVE_SOURCE,
  LIST_HIDDEN,
  LIST_LABELS,
  LIST_SECTION,
  LIST_STARTED_BY,
  LIST_TILE_SECTION,
  type SpawnSlotPayload,
} from "#lib/drafts.ts";
import { ApiError, errMessage } from "#lib/api.ts";
import { m } from "#lib/paraglide/messages.js";
import { awaitSessionRow } from "#lib/awaitSessionRow.ts";
import { hasFeature } from "#lib/features.svelte.ts";
import { sessionQueryTerms, straightenPhraseQuotes } from "#lib/search.ts";
import { BRIEF_FETCH_MAX_BYTES, followupPrefill } from "#lib/followup.ts";
import { parse, type Schema } from "@dorsk/tsumikit";
import {
  buildSessionSearchSchema,
  contextForField,
  matchesClientFilters,
  splitQuery,
} from "#lib/searchSchema.ts";
import {
  DEFAULT_TILE_SECTIONS,
  effectiveColorBy,
  effectiveGroupBy,
  effectiveSections,
  parseSections,
  parseHiddenSections,
  serializeHiddenSections,
  toggleHiddenSection,
  PAGE,
  FIRST_PAGE,
  nextSearchPage,
  matchCountLabel,
  type SearchPageParam,
  nextSort,
  sectionSort,
  withSectionSort,
  archivedDescendantsOf,
  mergeParentStubs,
  inEnabledSections,
  matchesStartedBy,
  matchesUnreadFilter,
  parseStartedBy,
  type StartedBy,
  parseLabelFilter,
  colorHueOf,
  pickFreshSession,
  scriptPrefill,
  draftEditPrefill,
  editDraftNeedsConfirm,
  spawnRequestFromSlot,
  type Section,
  type SessionSort,
  type SessionSortState,
  type Dimension,
} from "./sessions.logic";
import { stableTileOrder } from "#lib/tiles.ts";

export const TILES_SORT_KEY = "view:tiles";
import { sessionsView, type ViewMode } from "#lib/sessionsView.svelte.ts";
import { SessionsListController } from "./SessionsListController.svelte";
import { ArchiveConfirm } from "./archiveConfirm.svelte";
import { SharingAsk } from "#lib/components/organisms/spawn/sharingAsk.svelte.ts";
import {
  launchDraftConfirmed,
  sendOrConfirm,
} from "#lib/components/organisms/spawn/sharingConfirm.ts";

export type SessionActions = ReturnType<typeof useSessionActions>;

export interface SpawnForm {
  isDirty(): boolean;
  currentDraftId(): string | null;
  flushDraft(): Promise<boolean>;
}

export interface SessionsPageDeps {
  store: { get(key: string): string; set(key: string, value: string): void };
  settings: {
    state: { sessionList: SessionListSettings };
    setSessionList(patch: Partial<SessionListSettings>): void;
    readonly archiveDoneButton: boolean;
  };
  toasts: Pick<typeof toasts, "ok" | "error">;
  api: Pick<
    typeof endpoints,
    "session" | "searchSessions" | "brief" | "searchFieldValues"
  >;
  actions: Pick<
    SessionActions,
    | "archive"
    | "unarchive"
    | "archiveMany"
    | "unarchiveMany"
    | "pin"
    | "unpin"
    | "createLabel"
    | "attachLabel"
    | "detachLabel"
    | "updateLabel"
    | "deleteLabel"
    | "launchDraft"
    | "discardDraft"
    | "cancelDraftLaunch"
    | "updateDraft"
    | "spawn"
  >;
  queryClient: QueryClient;
  invalidateSessions: () => void;
  refetchLive: () => Promise<unknown>;
  dockLayout: () => DockLayout;
  spawnSlot: {
    currentKey: () => string;
    read: (key: string) => SpawnSlotPayload | null;
    write: (key: string, payload: SpawnSlotPayload) => void;
    clear: (machineId: string, workingDir: string) => void;
  };
  sessions: () => SessionListItem[];
  sessionsLoading: () => boolean;
  allSessions: () => SessionListItem[];
  labels: () => Label[] | undefined;
  // Visual document order of the rendered rows, for shift-range selection.
  renderedOrder: () => string[];
  showHidden?: () => boolean;
}

export type { ViewMode } from "#lib/sessionsView.svelte.ts";

export class SessionsPage {
  #d: SessionsPageDeps;
  readonly list: SessionsListController;
  readonly archiveConfirm: ArchiveConfirm;
  readonly searchSchema: Schema;

  // Three layouts: list (compact rows, centered column), grid (detailed 3-up
  // cards released to the full window) and tiles (live conversation panes
  // filling the window). Grid and tiles are top-level only (subagents stay
  // in list view / the drawer).
  // Delegated to the module that also drives the app layout: see
  // sessionsView.svelte.ts for why this must not be page-owned state.
  get viewMode(): ViewMode {
    return sessionsView.mode;
  }
  set viewMode(v: ViewMode) {
    sessionsView.mode = v;
  }
  // Section filter: independent on/off toggles over the loaded list
  // (starred / live / dispatched / drafts / archived / unread), persisted.
  // Tiles keep their own set so hiding the dispatched swarm there does not
  // hide it from the list.
  listSections = $state<Set<Section>>(new Set());
  tileSections = $state<Set<Section>>(new Set());
  tileOrder = $state<string[]>([]);
  #tileSortKey = "";
  // Per-section collapse, independent of the section filter: the eye toggle
  // drops a group's rows while keeping the header and its live count.
  hiddenSections = $state<Set<string>>(new Set());
  // Selected label ids; when non-empty the live list and archive browse are
  // narrowed to sessions carrying at least one of them (OR semantics).
  labelFilter = $state(new Set<string>());

  #open = $state<SessionListItem | null>(null);
  #openReq = 0;
  // Any direct pick supersedes a URL-driven open still in flight, so a fetch
  // that lands after Back cannot reopen (and re-push) the session left behind.
  get openSession(): SessionListItem | null {
    return this.#open;
  }
  set openSession(v: SessionListItem | null) {
    this.#openReq++;
    this.urlResolving = false;
    this.#open = v;
  }
  showSpawn = $state(false);
  // Bumped whenever the docked form is done with (spawned, drafted, cleared,
  // or handed a prefill) so it remounts and reseeds exactly like a reopened
  // modal would.
  dockEpoch = $state(0);
  spawnPrefill = $state<Record<string, string> | null>(null);
  spawnModal = $state<SpawnForm | null>(null);
  // Set while a URL-driven open is fetching, so the drawer→URL sync skips the echo.
  urlResolving = false;

  // `rawQuery` is the live input, debounced into `query`.
  rawQuery = $state("");
  /** Whose sessions are shown; remembered per browser. */
  startedBy = $state<StartedBy>("all");
  query = $state("");

  #pager: CreateInfiniteQueryResult<
    InfiniteData<SessionListResponse, SearchPageParam>,
    Error
  >;

  archivingOne = $state(false);
  launchingDraft = $state<string | null>(null);
  pendingDraftEdit = $state<SessionListItem | null>(null);
  // Opening a CARD while searching focuses that card's transcript hit. Keyed
  // by session id so every other open path and every list refetch leave it null.
  focusHit = $state<{ id: string; seq: number } | null>(null);

  constructor(d: SessionsPageDeps) {
    this.#d = d;
    this.#pager = createInfiniteQuery(
      () => ({
        queryKey: qk.sessionSearch(
          this.serverQuery,
          this.#pagerArchived,
          d.showHidden?.() ?? false,
          this.excludeDispatched,
          this.startedBy,
        ),
        queryFn: ({ queryKey: [, , key], pageParam, signal }) => {
          const args = [
            key.q,
            key.archived,
            PAGE,
            pageParam.offset,
            pageParam.cursor,
            signal,
          ] as const;
          if (key.startedBy)
            return d.api.searchSessions(
              ...args,
              key.showHidden ?? false,
              key.excludeDispatched ?? false,
              key.startedBy,
            );
          if (key.excludeDispatched)
            return d.api.searchSessions(...args, key.showHidden ?? false, true);
          return key.showHidden
            ? d.api.searchSessions(...args, true)
            : d.api.searchSessions(...args);
        },
        initialPageParam: FIRST_PAGE,
        getNextPageParam: nextSearchPage,
        enabled: this.pagerActive,
      }),
      () => d.queryClient,
    );
    this.listSections = parseSections(d.store.get(LIST_SECTION));
    this.tileSections = parseSections(
      d.store.get(LIST_TILE_SECTION),
      DEFAULT_TILE_SECTIONS,
    );
    this.hiddenSections = parseHiddenSections(d.store.get(LIST_HIDDEN));
    this.labelFilter = new Set<string>(
      parseLabelFilter(d.store.get(LIST_LABELS)),
    );
    this.startedBy = parseStartedBy(d.store.get(LIST_STARTED_BY));
    this.searchSchema = buildSessionSearchSchema((field, q) =>
      d.api.searchFieldValues(
        field,
        q,
        contextForField(this.rawQuery, this.searchSchema, field),
      ),
    );
    this.archiveConfirm = new ArchiveConfirm(this.runArchive, (e) =>
      d.toasts.error(errMessage(e)),
    );
    this.list = new SessionsListController({
      items: () => this.items,
      pinnedArchivedKids: () => this.pinnedArchivedKids,
      sections: () => this.sections,
      groupBy: () => this.groupBy,
      sort: () => this.tileSort.sort,
      sortDir: () => this.tileSort.sortDir,
      sectionSort: (key) => this.sortOf(key),
      matchesLabel: this.matchesLabelFilter,
      matchesClient: this.matchesClient,
      renderedOrder: d.renderedOrder,
    });

    $effect(() => {
      d.store.set(LIST_SECTION, [...this.listSections].join(","));
    });
    $effect(() => {
      d.store.set(LIST_TILE_SECTION, [...this.tileSections].join(","));
    });
    // Tiles reflow on add/remove only; picking another sort re-seeds them.
    $effect(() => {
      const key = `${this.tileSort.sort}:${this.tileSort.sortDir}`;
      const ids = this.tiles ? this.list.tileRows.map((r) => r.id) : [];
      const prev = untrack(() =>
        key === this.#tileSortKey ? this.tileOrder : [],
      );
      this.#tileSortKey = key;
      const next = stableTileOrder(prev, ids);
      if (next.length !== prev.length || next.some((id, i) => id !== prev[i]))
        this.tileOrder = next;
    });
    $effect(() => {
      d.store.set(LIST_HIDDEN, serializeHiddenSections(this.hiddenSections));
    });
    $effect(() => {
      d.store.set(LIST_STARTED_BY, this.startedBy);
    });
    $effect(() => {
      d.store.set(LIST_LABELS, [...this.labelFilter].join(","));
    });
    // Drop filter ids whose label was deleted so the count stays honest. Waits
    // for the label set to actually load: on a refresh the persisted filter is
    // restored while labels are still in flight, and pruning against an empty
    // set would wipe (and then persist) an empty filter.
    $effect(() => {
      if (!d.labels()) return;
      const known = new Set(this.allLabels.map((l) => l.id));
      if ([...this.labelFilter].some((id) => !known.has(id))) {
        this.labelFilter = new Set(
          [...this.labelFilter].filter((id) => known.has(id)),
        );
      }
    });
    $effect(() => {
      const v = this.rawQuery.trim();
      const t = setTimeout(() => (this.query = v), 200);
      return () => clearTimeout(t);
    });
  }

  // The tiles boundary caught a render error: drop to the list rather than leave
  // a dead area, and keep the reason in the console for a bug report.
  abandonTiles = (error: unknown) => {
    console.error("tiles view failed, falling back to list", error);
    this.viewMode = "list";
  };

  get mobile(): boolean {
    return !sessionsView.wide;
  }
  get view(): ViewMode {
    return sessionsView.effective;
  }
  get cardView(): boolean {
    return this.view === "grid";
  }
  get tiles(): boolean {
    return this.view === "tiles";
  }
  // One filter bar drives whichever set the active mode owns.
  get sections(): Set<Section> {
    return effectiveSections(
      this.tiles ? this.tileSections : this.listSections,
      hasFeature,
    );
  }
  set sections(v: Set<Section>) {
    if (this.tiles) this.tileSections = v;
    else this.listSections = v;
  }
  tileSessions = $derived.by(() => {
    const by = new Map(this.list.tileRows.map((r) => [r.id, r]));
    return this.tileOrder
      .map((id) => by.get(id))
      .filter((r): r is SessionListItem => !!r);
  });

  // Color-by and group-by dimensions, read live from the server-persisted
  // settings blob and written back through settings.setSessionList.
  colorBy = $derived.by(() =>
    effectiveColorBy(
      this.#d.settings.state.sessionList.colorBy as Dimension,
      hasFeature,
    ),
  );
  groupBy = $derived.by(() =>
    effectiveGroupBy(
      this.#d.settings.state.sessionList.groupBy as Dimension,
      hasFeature,
    ),
  );
  showMachine = $derived(this.groupBy !== "machine");
  sortState = $derived.by(() => ({
    sort: this.#d.settings.state.sessionList.sort,
    sortDir: this.#d.settings.state.sessionList.sortDir,
  }));
  // Drives the paginated archive pager + search scope.
  showArchived = $derived(this.sections.has("archived"));
  excludeDispatched = $derived(!this.sections.has("dispatched"));
  // Docked panels (Settings › New session / Stats panel): `spawn` null = modal mode.
  docks = $derived.by(() => this.#d.dockLayout());
  dockSide = $derived(this.docks.spawn);

  items = $derived.by(() => this.#d.sessions());
  sessionsLoading = $derived.by(() => this.#d.sessionsLoading());
  allLabels = $derived.by(() => this.#d.labels() ?? []);
  #loaded = $derived.by(() => [...this.items, ...this.pageRows]);

  // Server-evaluable clauses + free text ride the raw string to the search
  // endpoint; `id`/`created` clauses are peeled off and narrowed client-side.
  #split = $derived.by(() => splitQuery(this.query, this.searchSchema));
  /** Transcript search is a server feature; without it there is no query to send. */
  searchable = $derived(hasFeature("transcript_search"));
  organising = $derived(hasFeature("organising"));
  serverQuery = $derived(this.searchable ? this.#split.serverQuery : "");
  #clientFilters = $derived(this.#split.clientFilters);
  searching = $derived(this.serverQuery.length > 0);
  // One pager feeds two views, never both at once: search results (scoped by
  // `showArchived`) or, with no query, the paged archive browse. The browse
  // is core; only a non-empty query needs `transcript_search`.
  pagerActive = $derived(this.searching || this.showArchived);
  // Highlight only the free-text portion of the query (field clauses excluded).
  searchTerms = $derived.by(() => {
    const input = straightenPhraseQuotes(this.query);
    return sessionQueryTerms(parse(input, this.searchSchema), input);
  });
  // Not searching ⇒ browse the archive (empty q, archived scope).
  #pagerArchived = $derived(this.searching ? this.showArchived : true);
  // Refetched pages can shift by a row when sessions move in or out of scope
  // between page requests; keyed rows must not repeat.
  pageRows = $derived.by(() => {
    if (!this.pagerActive) return [];
    const seen = new Set<string>();
    return (this.#pager.data?.pages ?? [])
      .flatMap((p) => p.sessions)
      .filter((s) => !seen.has(s.id) && !!seen.add(s.id));
  });
  pageParents = $derived.by(() =>
    this.pagerActive ? mergeParentStubs(this.#pager.data?.pages ?? []) : [],
  );
  pageDone = $derived.by(() => !this.pagerActive || !this.#pager.hasNextPage);
  searchTotal = $derived.by(
    () => (this.searching && this.#pager.data?.pages[0]?.total) || null,
  );
  matchCount = $derived(matchCountLabel(this.searchTotal));
  // The last page stopped at the server's time budget: older chats are not
  // searched yet, so an empty or short result is not a "no match".
  pagePartial = $derived.by(
    () => this.pagerActive && (this.#pager.data?.pages.at(-1)?.partial ?? false),
  );
  pageLoading = $derived.by(
    () =>
      this.pagerActive &&
      (this.#pager.isLoading || this.#pager.isFetchingNextPage),
  );
  pageError = $derived.by(() =>
    this.pagerActive && this.#pager.error ? errMessage(this.#pager.error) : "",
  );

  archiving = $derived.by(() => this.archivingOne || this.archiveConfirm.busy);

  // A starred parent keeps its full subagent group visible under Pinned even
  // once the children are archived: the live list excludes archived rows, so
  // each pinned parent's archived descendants are spliced back into the nest
  // from the full list (fetched only while something is pinned).
  pinnedIds = $derived(
    new Set(this.items.filter((s) => s.pinned).map((s) => s.id)),
  );
  #archivedPool = $derived.by(() =>
    this.#d.allSessions().filter((s) => s.status === "archived"),
  );
  pinnedArchivedKids = $derived(
    archivedDescendantsOf(this.pinnedIds, this.#archivedPool),
  );
  // Their ids, so the Archived browse doesn't also list them as their own
  // top-level rows.
  pinnedArchivedKidIds = $derived(
    new Set(this.pinnedArchivedKids.map((s) => s.id)),
  );
  childGroupsOf = $derived.by(() => this.list.childGroupsOf);

  // The open drawer's session object, kept fresh as the lists refetch.
  liveOpen = $derived(pickFreshSession(this.openSession, this.#loaded));
  focusSeq = $derived(
    this.focusHit && this.focusHit.id === this.liveOpen?.id
      ? this.focusHit.seq
      : null,
  );

  accentOf = (s: SessionListItem) => colorHueOf(s, this.colorBy);
  sortOf = (key: string): SessionSortState =>
    sectionSort(
      this.#d.settings.state.sessionList.sectionSorts,
      key,
      this.sortState,
    );
  tileSort = $derived.by(() => this.sortOf(TILES_SORT_KEY));
  selectTileSort = (sort: SessionSort) => this.selectSort(TILES_SORT_KEY, sort);
  selectDefaultSort = (sort: SessionSort) =>
    this.#d.settings.setSessionList(nextSort(this.sortState, sort));
  selectSort = (key: string, sort: SessionSort) =>
    this.#d.settings.setSessionList({
      sectionSorts: withSectionSort(
        this.#d.settings.state.sessionList.sectionSorts,
        key,
        nextSort(this.sortOf(key), sort),
      ),
    });
  setColorBy = (v: Dimension) =>
    this.#d.settings.setSessionList({ colorBy: v === "status" ? "none" : v });
  toggleSection = (key: string) => {
    this.hiddenSections = toggleHiddenSection(this.hiddenSections, key);
  };
  get archiveDoneButton(): boolean {
    return this.#d.settings.archiveDoneButton;
  }

  // By name as well as id: a session carries its owner's labels, so an
  // admin filtering on one user's "ops" also finds the other users' "ops".
  #labelFilterNames = $derived(
    new Set(
      this.allLabels
        .filter((l) => this.labelFilter.has(l.id))
        .map((l) => l.name.toLowerCase()),
    ),
  );
  matchesLabelFilter = (s: SessionListItem): boolean =>
    !this.organising ||
    this.labelFilter.size === 0 ||
    s.labels.some(
      (l) =>
        this.labelFilter.has(l.id) ||
        this.#labelFilterNames.has(l.name.toLowerCase()),
    );
  matchesClient = (s: SessionListItem): boolean =>
    matchesClientFilters(s, this.#clientFilters);
  // One predicate for search results AND the archive browse so the two
  // branches can't drift apart on which filters apply.
  keepRow = (s: SessionListItem): boolean =>
    inEnabledSections(s, this.sections) &&
    this.matchesLabelFilter(s) &&
    this.matchesClient(s) &&
    matchesStartedBy(s, this.startedBy) &&
    matchesUnreadFilter(s, this.sections);

  createLabel = (name: string, color: string, owner?: LabelOwner) =>
    this.#d.actions.createLabel(name, color, owner);
  attachLabel = (id: string, labelId: string) =>
    this.#d.actions.attachLabel(id, labelId);
  detachLabel = (id: string, labelId: string) =>
    this.#d.actions.detachLabel(id, labelId);
  updateLabel = (labelId: string, patch: { name?: string; color?: string }) =>
    this.#d.actions.updateLabel(labelId, patch);
  deleteLabel = (labelId: string) => this.#d.actions.deleteLabel(labelId);

  // Open the spawn form seeded with `prefill`: the modal, or a fresh mount of
  // the docked panel.
  openSpawn = (prefill: Record<string, string> | null) => {
    this.spawnPrefill = prefill;
    if (this.dockSide) this.dockEpoch++;
    else this.showSpawn = true;
  };
  newFromScript = (s: SessionListItem) => {
    this.openSession = null;
    this.openSpawn(scriptPrefill(s));
  };
  followUp = async (
    s: SessionListItem,
    instruction?: string,
    files?: File[],
  ) => {
    try {
      const brief = await this.#d.api.brief(s.id, BRIEF_FETCH_MAX_BYTES, {
        chain: true,
      });
      this.openSession = null;
      // Ticked unless the last follow-up launched with it unticked.
      const archiveSource =
        this.#d.store.get(FOLLOWUP_ARCHIVE_SOURCE) !== "0";
      this.openSpawn(
        followupPrefill(s, brief, { instruction, archiveSource, files }),
      );
    } catch (e) {
      this.#d.toasts.error(m.followup_brief_failed({ error: errMessage(e) }));
    }
  };

  openFromCard = (s: SessionListItem) => {
    const seq = this.searchTerms.length ? s.match_seq : null;
    this.focusHit = seq == null ? null : { id: s.id, seq };
    this.openSession = s;
  };

  // Open a session by id, from the loaded lists or, if absent (purged from the
  // live view, on another page, etc.), fetched directly so a pasted link still
  // resolves. `spawned` marks an id handed over by a spawn that just finished,
  // whose row may not exist yet.
  loadedById = (id: string): SessionListItem | undefined =>
    this.#loaded.find((s) => s.id === id);
  openById = async (id: string, opts: { spawned?: boolean } = {}) => {
    const req = ++this.#openReq;
    const found = this.#loaded.find((s) => s.id === id);
    if (found) {
      this.urlResolving = false;
      this.#open = found;
      return;
    }
    this.urlResolving = true;
    try {
      if (opts.spawned) await this.#openSpawned(id, req);
      else await this.#openFetched(id, req);
    } finally {
      if (req === this.#openReq) this.urlResolving = false;
    }
  };

  #openFetched = async (id: string, req: number) => {
    try {
      const row = await this.#d.api.session(id);
      if (req === this.#openReq) this.#open = row;
    } catch (e) {
      if (req !== this.#openReq) return;
      // A full navigation runs the session route's load, whose 404 renders
      // the error page under the same URL.
      if (e instanceof ApiError && e.status === 404) {
        this.#open = null;
        void goto(`/sessions/${encodeURIComponent(id)}`, { replaceState: true, invalidateAll: true });
      } else {
        this.#d.toasts.error(
          m.sessions_toast_open_failed({ error: errMessage(e) }),
        );
      }
    }
  };

  #openSpawned = async (id: string, req: number) => {
    const row = await this.#awaitRow(id);
    if (req !== this.#openReq) return;
    if (row) this.#open = row;
    else this.#d.toasts.error(m.sessions_toast_spawn_slow());
  };

  #awaitRow = (id: string) =>
    awaitSessionRow(id, {
      loaded: () => this.#loaded,
      fetchOne: (sid) => this.#d.api.session(sid),
      refetchLive: () => this.#d.refetchLive(),
    });

  // Open a freshly forked session: the server pre-minted its id but the DB row
  // only appears once the daemon launches the worker and the next roster poll
  // lands (~2-3s). Poll a few times so it opens in place without a manual
  // refresh, and without a false "not found" during the gap.
  navigateToForked = async (id: string) => {
    const req = ++this.#openReq;
    const row = await this.#awaitRow(id);
    if (req !== this.#openReq) return;
    if (row) this.#open = row;
    else this.#d.toasts.error(m.sessions_toast_fork_slow());
  };

  loadMore = async () => {
    if (this.pagerActive && !this.#pager.isFetchingNextPage)
      await this.#pager.fetchNextPage();
  };

  // "Undo" action attached to every archive toast: un-archives the same ids
  // and refreshes the list. Only reachable while the toast is still visible.
  #undoArchive = (ids: string[]): ToastAction => ({
    label: m.toast_undo(),
    run: async () => {
      await this.#d.actions.unarchiveMany(ids);
      this.#d.toasts.ok(m.sessions_toast_unarchived());
      this.#d.invalidateSessions();
    },
  });

  runArchive = async (ids: string[]) => {
    const res = await this.#d.actions.archiveMany(ids);
    const refused = new Set(res?.skipped_pinned);
    const archived = ids.filter((id) => !refused.has(id));
    if (res && res.archived > 0)
      this.#d.toasts.ok(
        m.sessions_toast_archived({ count: res.archived }),
        undefined,
        this.#undoArchive(archived),
      );
    this.#d.invalidateSessions();
  };

  archiveSelected = async () => {
    const ids = [...this.list.selected];
    if (ids.length === 0) return;
    if (ids.length > 1) {
      this.archiveConfirm.request({
        title: m.sessions_confirm_archive_many_title(),
        message: m.sessions_confirm_archive_many({ count: ids.length }),
        ids,
        onDone: this.list.exitSelect,
      });
      return;
    }
    this.archivingOne = true;
    try {
      await this.runArchive(ids);
      this.list.exitSelect();
    } catch (e) {
      this.#d.toasts.error(errMessage(e));
    } finally {
      this.archivingOne = false;
    }
  };

  archiveSection = (label: string, ids: string[]) => {
    this.archiveConfirm.request({
      title: m.sessions_archive_section({ section: label }),
      message: m.sessions_confirm_archive_section({
        count: ids.length,
        section: label,
      }),
      ids,
    });
  };

  // Swipe-to-archive a single row. Status-aware so it works for both live
  // (archive) and archived (unarchive) rows.
  swipeArchive = async (s: SessionListItem) => {
    const isArchived = s.status === "archived";
    try {
      if (isArchived) await this.#d.actions.unarchive(s.id);
      else await this.#d.actions.archive(s.id);
      this.#d.toasts.ok(
        isArchived
          ? m.sessions_toast_unarchived()
          : m.sessions_toast_archived_one(),
        undefined,
        isArchived ? undefined : this.#undoArchive([s.id]),
      );
    } catch (e) {
      this.#d.toasts.error(errMessage(e));
    }
  };

  // Pinning floats a session to the top group and exempts it from auto-archive;
  // the list refetches so the move is immediate.
  togglePin = async (s: SessionListItem) => {
    if (!this.organising) return;
    try {
      if (s.pinned) await this.#d.actions.unpin(s.id);
      else await this.#d.actions.pin(s.id);
      this.#d.toasts.ok(
        s.pinned ? m.sessions_toast_unpinned() : m.sessions_toast_pinned(),
      );
    } catch (e) {
      this.#d.toasts.error(errMessage(e));
    }
  };

  sharing = new SharingAsk();

  // Launch a draft: the server mints account env fresh at dispatch and removes
  // the draft row; the live session appears via the daemon's registration.
  launchDraft = async (s: SessionListItem) => {
    this.launchingDraft = s.id;
    try {
      const res = await sendOrConfirm(
        () => this.#d.actions.launchDraft(s.id),
        async () => {
          const launched = await launchDraftConfirmed(s.id, s.machine_id);
          this.#d.invalidateSessions();
          return launched;
        },
        this.sharing.ask,
      );
      if (res === null) return;
      this.#d.spawnSlot.clear(s.machine_id, s.working_dir);
      this.#d.toasts.ok(m.sessions_toast_draft_launched());
    } catch (e) {
      this.#d.toasts.error(
        m.sessions_toast_launch_failed({ error: errMessage(e) }),
      );
    } finally {
      this.launchingDraft = null;
    }
  };

  // Cancelling a schedule keeps the draft: the queue row is the schedule.
  cancelDraftSchedule = async (s: SessionListItem) => {
    try {
      await this.#d.actions.cancelDraftLaunch(s.id);
      this.#d.toasts.ok(m.sessions_toast_draft_schedule_cancelled());
    } catch (e) {
      this.#d.toasts.error(errMessage(e));
    }
  };

  discardPending = $state<SessionListItem | null>(null);
  discardDraft = (s: SessionListItem) => {
    this.discardPending = s;
  };
  cancelDiscard = () => {
    this.discardPending = null;
  };
  confirmDiscard = async () => {
    const s = this.discardPending;
    if (!s) return;
    try {
      await this.#d.actions.discardDraft(s.id);
      this.#d.spawnSlot.clear(s.machine_id, s.working_dir);
      this.#d.toasts.ok(m.sessions_toast_draft_discarded());
    } catch (e) {
      this.#d.toasts.error(errMessage(e));
    } finally {
      this.discardPending = null;
    }
  };

  // Edit a draft: open the spawn form on the draft's row (updated in place,
  // deleted only on launch). A form already holding someone else's content
  // asks first — replace it, or save it as its own draft before.
  editDraft = (s: SessionListItem) => {
    const form = this.spawnModal;
    const live = form
      ? { dirty: form.isDirty(), draftId: form.currentDraftId() }
      : null;
    if (
      editDraftNeedsConfirm(
        s.id,
        live,
        this.#d.spawnSlot.read(this.#d.spawnSlot.currentKey()),
      )
    ) {
      this.pendingDraftEdit = s;
      return;
    }
    this.openSpawn(draftEditPrefill(s));
  };
  #saveCurrentSpawnForm = async () => {
    const form = this.spawnModal;
    if (form) {
      if (!(await form.flushDraft()))
        throw new Error(m.spawn_draft_incomplete());
      return;
    }
    const key = this.#d.spawnSlot.currentKey();
    const slot = this.#d.spawnSlot.read(key);
    const body = slot && spawnRequestFromSlot(slot);
    if (!body) throw new Error(m.spawn_draft_incomplete());
    if (!this.organising) delete body.label_ids;
    if (slot.draftId) {
      await this.#d.actions.updateDraft(slot.draftId, body);
      return;
    }
    const res = await this.#d.actions.spawn({ ...body, save_draft: true }, []);
    this.#d.spawnSlot.write(key, { ...slot, draftId: String(res.command_id) });
  };
  confirmDraftEdit = async (saveFirst: boolean) => {
    const s = this.pendingDraftEdit;
    this.pendingDraftEdit = null;
    if (!s) return;
    if (saveFirst) {
      try {
        await this.#saveCurrentSpawnForm();
        this.#d.toasts.ok(m.sessions_toast_current_saved_draft());
      } catch (e) {
        this.#d.toasts.error(
          m.sessions_toast_save_current_failed({ error: errMessage(e) }),
        );
        return;
      }
    }
    this.openSpawn(draftEditPrefill(s));
  };
}
