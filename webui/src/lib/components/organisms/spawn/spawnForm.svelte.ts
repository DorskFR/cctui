import { untrack } from 'svelte';
import { errMessage } from '#lib/api.ts';
import type { SpawnRequest } from '@bindings/SpawnRequest';
import {
	useMachineResources,
	useDispatchers,
	useSessionActions,
	useRecentDirs,
	useAccounts,
	useAccountPools,
	useAllAccountsUsage,
	useLabels,
	useProfiles,
	useProfileActions,
	endpoints
} from '#lib/queries/index.ts';
import { launchScope, mayLaunch } from '#lib/components/organisms/access/access.logic.ts';
import { myScopes } from '#lib/components/organisms/access/myScopes.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import {
	drafts,
	promptHistory,
	SPAWN_SLOT,
	spawnSlotKey,
	currentSpawnSlot,
	type SpawnSlotPayload,
	LAST_MACHINE,
	FOLLOWUP_ARCHIVE_SOURCE,
	normalizeDir
} from '#lib/drafts.ts';
import { attachmentStore, dropMissingTokens } from '#lib/attachmentStore.ts';
import { PromptAttachments } from '#lib/promptAttachments.svelte.ts';
import { BRIEF_FILE_NAME, takeFollowupFiles } from '#lib/followup.ts';
import { settings } from '#lib/settings.svelte.ts';
import { m } from '#lib/paraglide/messages.js';
import type { EnvRow, Form, SpawnPrefill, Target } from './types';
import { accountBacksAdapter, providerForAdapter, NO_ACCOUNT, poolName } from './options';
import {
	applySpec,
	EMPTY_SPEC,
	initialProfile,
	sameKnobs,
	sortProfiles,
	specFromForm,
	specOf,
	turnKnob,
	type ProfileSpecForm
} from './profiles';
import { blank, seedForm, type GivenKit } from './spawnSeed';
import { SpawnRecall } from './spawnRecall';
import { makeCwdCheckWatcher, type CwdCheck } from './cwdCheck';
import { fsLiveness } from './cwdGitInfo';
import { buildSpawnBody, draftBody, envMap } from './spawnBody';
import { badEnvKeys as invalidEnvRows } from './envRows';
import { withoutInvite } from '#lib/cctuiverse.ts';
import { withUserSpan } from '#lib/telemetry.ts';
import { hasFeature } from '#lib/features.svelte.ts';
import {
	autosave,
	dispatchToK8s,
	fileSetKey,
	saveDraft,
	scheduleLaunch as queueLaunch,
	scheduleRepeat as queueRepeat,
	spawnOnMachine
} from './spawnSubmit';
import { storedDraftFiles } from './draftFiles';
import type { RepeatDraftRequest } from '@bindings/RepeatDraftRequest';

const PERSIST_DELAY_MS = 300;
const SPAWN_SPAN = 'ui.spawn_session.launch';

export interface SpawnFormOptions {
	onclose: () => void;
	/** The pre-minted session id when the spawn returned one, else null: a
	 *  caller that wants to show the session immediately needs it. */
	onspawned: (sessionId: string | null) => void;
	prefill?: SpawnPrefill | null;
	files?: readonly File[];
	autosaveDelay?: () => number;
	docked?: () => boolean;
}

/**
 * State, derivations and server calls of the spawn form. One instance per
 * mounted SpawnModal; must be constructed during component init (it opens
 * queries and effects).
 */
export class SpawnForm {
	readonly onclose: () => void;
	readonly onspawned: (sessionId: string | null) => void;
	private readonly autosaveDelay: () => number;
	private readonly docked: () => boolean;

	canSpawnOnMachine = $derived(hasFeature('machine_spawn'));
	canDraft = $derived(this.canSpawnOnMachine && hasFeature('drafts'));
	canSchedule = $derived(this.canDraft && hasFeature('scheduling'));
	canRepeat = $derived(this.canDraft && hasFeature('automation'));
	canAttach = $derived(hasFeature('uploads'));
	canUseProfiles = $derived(this.canSpawnOnMachine && hasFeature('profiles'));
	canUseContext = $derived(hasFeature('context'));
	canLabel = $derived(hasFeature('organising'));

	private readonly machines = useMachineResources(() => this.canSpawnOnMachine);
	private readonly dispatchers = useDispatchers(() => true);
	private readonly accounts = useAccounts(() => true);
	private readonly pools = useAccountPools(() => true);
	private readonly usageQuery = useAllAccountsUsage(() => true);
	private readonly labelsQuery = useLabels();
	private readonly profilesQuery = useProfiles(() => this.canUseProfiles);
	readonly profileActions = useProfileActions();
	readonly actions = useSessionActions();
	readonly labelApi = {
		attachLabel: (sessionId: string, labelId: string) =>
			this.actions.attachLabel(sessionId, labelId),
		session: (sessionId: string) => endpoints.session(sessionId),
		listSessions: () => endpoints.sessions(false)
	};

	private chosenTarget = $state<Target>('machine');
	get target(): Target {
		return this.canSpawnOnMachine ? this.chosenTarget : 'dispatch';
	}
	set target(value: Target) {
		this.chosenTarget = value;
	}
	form = $state<Form>({ ...blank });
	private readonly dirsQuery = useRecentDirs(() =>
		this.canSpawnOnMachine ? this.form.machine_id : ''
	);
	draftId = $state<string | null>(null);
	// Kept out of `form` (persisted to localStorage drafts) so secret values
	// never reach disk; the server draft seals them. Files live in IndexedDB
	// (attachmentStore), keyed like the draft.
	envRows = $state<EnvRow[]>([]);
	promptEl = $state<HTMLTextAreaElement | null>(null);
	dictated = $state(false);
	readonly att = new PromptAttachments({
		input: () => this.form.prompt,
		setInput: (text) => (this.form.prompt = text),
		el: () => this.promptEl,
		enabled: () => !this.busy && this.canAttach
	});
	get files(): File[] {
		return this.att.files;
	}
	set files(files: File[]) {
		this.att.files = files;
	}
	/** What a launch or a draft ships: nothing once uploads are off. */
	get uploadFiles(): File[] {
		return this.canAttach ? this.att.files : [];
	}
	private filesRestored = $state(false);
	/** `fileSetKey` of the files the draft row holds; '' = none, null = not to
	 *  be relied on. */
	syncedFileSet: string | null = '';
	/** The files stored with the draft are in the list. */
	draftFilesLoaded: boolean;
	private draftFilesLoading: Promise<void> | null = null;
	private localFiles: Promise<void> = Promise.resolve();
	private readonly slotOfDraft: boolean;
	private closed = false;
	archiveSource = $state(false);
	busy = $state(false);
	selectedProfileId = $state<string | null>(null);
	oneOff = $state<ProfileSpecForm | null>(null);
	private given = $state.raw<GivenKit | null>(null);
	/** The profile card shows `given`, so an edit there now overrules it. */
	private givenShown = $state(false);
	contextPins = $state<string[]>([]);
	spawnFailure = $state<string | null>(null);
	/** Settles the open sharing warning: true to spawn anyway. */
	sharingAnswer = $state<((confirmed: boolean) => void) | null>(null);
	joinLabel = $state('');
	pendingDispatchId = $state<string | null>(null);

	// Local autosave slot, one per (machine, cwd): a prefill names its target's
	// slot, a plain open resumes the slot last in progress. The slot's server
	// mirror is the draft row `draftId`, created on the first autosave.
	private slotKey: string;
	private readonly loadKey: string;
	private readonly recall: SpawnRecall;
	private profileMachineApplied: string | null = null;
	private seededDefault = false;
	private autosaveTimer: ReturnType<typeof setTimeout> | null = null;
	private persistTimer: ReturnType<typeof setTimeout> | null = null;
	private persistedRest: string | null = null;
	autosaving = false;
	private autosaveSnapshot: string | null = null;
	readonly followupParent: string | null;
	private readonly followupFile: string;
	/** Opened to follow a session up, not on the draft or slot of such a form. */
	private readonly newFollowup: boolean;
	/** Files handed over on open: a follow-up's staged files or a share's. */
	private readonly carried: File[];

	machineList = $derived(this.machines.data ?? []);
	dispatcherIds = $derived(this.dispatchers.data ?? []);
	canDispatch = $derived(this.dispatcherIds.length > 0);
	/** Both tabs to pick from; with machine spawn off the form is dispatch alone. */
	showTargetTabs = $derived(this.canDispatch && this.canSpawnOnMachine);
	targetOptions = $derived([
		{ value: 'machine', label: m.spawn_tab_machine() },
		{ value: 'dispatch', label: m.spawn_tab_dispatch() }
	]);
	recentDirs = $derived([...new Set((this.dirsQuery.data ?? []).map(normalizeDir))]);
	allAccounts = $derived(this.accounts.data ?? []);
	allPools = $derived(this.pools.data ?? []);
	allUsage = $derived(this.usageQuery.data ?? []);
	allLabels = $derived(this.labelsQuery.data?.labels ?? []);
	/** The labels a launch carries: none once organising is off. */
	get labelIds(): string[] {
		return this.canLabel ? this.form.labels : [];
	}

	// The selected profile's kit (or its one-off adjustment) is written over
	// the form at submit time: profile → one-off → explicit prompt / where.
	profiles = $derived(this.profilesQuery.data ?? []);
	selectedProfile = $derived(this.profiles.find((p) => p.id === this.selectedProfileId) ?? null);
	profileSpec = $derived(this.oneOff ?? (this.selectedProfile ? specOf(this.selectedProfile) : null));
	private givenSpec = $derived(
		this.given ? specFromForm(this.given.kit, this.allAccounts, this.allPools) : null
	);
	private sendsGiven = $derived.by(() => {
		if (!this.givenSpec || !this.canUseProfiles) return false;
		if (this.givenShown) return !!this.oneOff && sameKnobs(this.oneOff, this.givenSpec);
		return !this.selectedProfileId && (!this.oneOff || sameKnobs(this.oneOff, EMPTY_SPEC));
	});
	effectiveForm = $derived.by(() => {
		if (this.target !== 'machine') return this.form;
		if (this.given && this.sendsGiven) return { ...this.form, ...this.given.kit };
		return this.profileSpec
			? applySpec(this.form, this.profileSpec, this.allAccounts, this.allPools)
			: this.form;
	});

	private formSpec = $derived(specFromForm(this.form, this.allAccounts, this.allPools));
	/** The form's own kit for `KitFields`, every knob written through to the form. */
	readonly formKit: ProfileSpecForm = new Proxy({} as ProfileSpecForm, {
		get: (_, knob) => Reflect.get(this.formSpec, knob),
		set: (_, knob, value) => {
			Object.assign(this.form, turnKnob(this.form, knob, value, this.allAccounts, this.allPools));
			return true;
		}
	});

	selectedAccount = $derived(
		this.effectiveForm.account &&
			this.effectiveForm.account !== NO_ACCOUNT &&
			!poolName(this.effectiveForm.account)
			? this.allAccounts.find((a) => a.name === this.effectiveForm.account)
			: undefined
	);
	spawnProvider = $derived(
		providerForAdapter(this.selectedAccount, this.effectiveForm.adapter_id)?.provider ??
			((this.sendsGiven && this.given?.kit.account_provider) || undefined)
	);
	harnessValid = $derived(accountBacksAdapter(this.selectedAccount, this.effectiveForm.adapter_id));
	dispatchProvider = $derived(
		providerForAdapter(this.selectedAccount, this.form.dispatch_adapter || 'claude-code')?.provider
	);

	badEnvKeys = $derived(invalidEnvRows(this.envRows));
	secretsValid = $derived(
		this.badEnvKeys.length === 0 && !this.att.error && this.att.images.pending.length === 0
	);
	spawnValid = $derived(!!this.form.machine_id && !!this.form.working_dir.trim() && this.harnessValid);
	dispatchValid = $derived(
		!!this.form.dispatcher && (!!this.form.prompt.trim() || !!this.form.prompt_file.trim())
	);
	machineRow = $derived(this.machineList.find((r) => r.machine_id === this.form.machine_id));
	machineName = $derived(this.machineRow ? this.machineRow.display_name || this.machineRow.name : '');
	cwdCheck = $state<CwdCheck>('unknown');
	private readonly cwdWatcher = makeCwdCheckWatcher(
		(machineId, path) => endpoints.machineDirs(machineId, path),
		(check) => (this.cwdCheck = check)
	);
	// Drafts stay allowed: the directory may exist by the time one launches.
	cwdMissing = $derived(this.target === 'machine' && this.cwdCheck === 'missing');
	scopeMissing = $derived(!mayLaunch(myScopes(), this.target));
	valid = $derived(
		(this.target === 'machine' ? this.spawnValid && !this.cwdMissing : this.dispatchValid) &&
			this.secretsValid &&
			!this.scopeMissing
	);
	autosaveReady = $derived(
		this.canDraft && this.target === 'machine' && this.spawnValid && !!this.form.prompt.trim()
	);
	// Drafts are a machine-spawn concept: valid whenever the spawn form is;
	// secrets needn't be valid yet (entered at launch).
	draftValid = $derived(
		this.canDraft &&
			this.target === 'machine' &&
			this.spawnValid &&
			!this.scopeMissing &&
			this.att.images.pending.length === 0
	);
	spawnLabel = $derived(this.target !== 'machine' ? m.spawn_action_dispatch() : m.spawn_action_spawn());
	noMachines = $derived(this.target === 'machine' && this.machineList.length === 0);
	disabledReason = $derived(
		this.scopeMissing
			? m.access_launch_scope_missing({ scope: launchScope(this.target) })
			: this.noMachines
			? m.spawn_no_machines_hint()
			: this.cwdMissing
				? m.spawn_cwd_missing({ machine: this.machineName })
				: undefined
	);

	constructor(opts: SpawnFormOptions) {
		const prefill = opts.prefill ?? null;
		this.onclose = opts.onclose;
		this.onspawned = opts.onspawned;
		this.autosaveDelay = opts.autosaveDelay ?? (() => 2000);
		this.docked = opts.docked ?? (() => false);
		this.slotKey =
			prefill?.machine_id && prefill.working_dir
				? spawnSlotKey(prefill.machine_id, prefill.working_dir)
				: currentSpawnSlot();
		this.loadKey = this.slotKey;
		const seed = seedForm(prefill, this.slotKey);
		this.form = seed.form;
		this.draftId = seed.draftId;
		this.draftFilesLoaded = seed.draftFilesLoaded;
		if (seed.draftFilesLoaded) this.syncedFileSet = null;
		this.slotOfDraft = seed.slotOfDraft;
		this.envRows = seed.envRows;
		this.recall = new SpawnRecall(seed.form, {
			prefill: !!prefill,
			prefillDir: !!prefill?.working_dir,
			loadedDraft: seed.loadedDraft
		});
		this.given = seed.given;
		this.followupParent = seed.followupParent;
		this.newFollowup = !!this.followupParent && !!prefill && !prefill.draft_id;
		this.followupFile = this.newFollowup ? (prefill?.followup_file ?? '') : '';
		this.carried =
			this.newFollowup && this.followupParent
				? takeFollowupFiles(this.followupParent)
				: [...(opts.files ?? [])];
		if (this.newFollowup) this.draftId = null;
		this.archiveSource = seed.archiveSource ?? drafts.get(FOLLOWUP_ARCHIVE_SOURCE) === '1';
		this.effects();
	}

	private effects() {
		$effect(() => {
			const on = this.target === 'machine' && hasFeature('files');
			this.cwdWatcher.update(
				on ? this.form.machine_id : '',
				this.form.working_dir,
				fsLiveness(this.machineRow)
			);
			return this.cwdWatcher.cancel;
		});
		$effect(() => {
			const list = this.machineList;
			if (this.form.machine_id || !list.length) return;
			const last = drafts.get(LAST_MACHINE);
			this.form.machine_id =
				last && list.some((m) => m.machine_id === last) ? last : list[0].machine_id;
		});
		$effect(() => {
			const next = this.recall.machineDir(this.form, this.recentDirs);
			if (next !== null) this.form.working_dir = next;
		});
		$effect(() => {
			if (this.given?.own) return;
			const recalled = this.recall.machine(this.form);
			if (!recalled) return;
			Object.assign(this.form, recalled.patch);
			if (recalled.labels) this.form.labels = recalled.labels;
		});
		$effect(() => {
			const patch = this.recall.dispatch(this.form);
			if (patch) Object.assign(this.form, patch);
		});
		$effect(() => {
			if (this.form.dispatcher || !this.dispatcherIds.length) return;
			this.form.dispatcher = this.dispatcherIds[0];
		});
		// Each machine opens on the profile it last spawned from, unless the form
		// opened with a kit.
		$effect(() => {
			const profiles = this.profiles;
			const machine = this.form.machine_id;
			if (this.given && !this.givenShown) {
				if (!this.selectedProfileId) {
					this.showGiven(this.given);
					return;
				}
				// Picked before the lists were here: that ends the given kit.
				this.given = null;
				this.profileMachineApplied = machine;
			}
			if (!profiles.length) return;
			const stillThere =
				!!this.selectedProfileId && profiles.some((p) => p.id === this.selectedProfileId);
			if (machine === this.profileMachineApplied && stillThere) return;
			if (this.given && (stillThere || (!this.selectedProfileId && this.oneOff))) return;
			this.profileMachineApplied = machine;
			const last = settings.lastEntryFor(machine)?.profile_id ?? null;
			this.selectedProfileId = initialProfile(sortProfiles(profiles), last)?.id ?? null;
			this.oneOff = null;
		});
		// First open with no profile yet: seed "Default" from the spawn memory.
		$effect(() => {
			if (this.given || this.seededDefault || this.profilesQuery.data === undefined || this.profiles.length) return;
			if (!this.form.machine_id || this.accounts.data === undefined) return;
			// Never read while accounts can't be shared.
			if (this.pools.data === undefined && hasFeature('account_sharing')) return;
			this.seededDefault = true;
			void this.profileActions
				.create({
					name: m.spawn_profile_default_name(),
					...specFromForm(this.form, this.allAccounts, this.allPools)
				})
				.catch(() => {});
		});
		// Serializing a long prompt costs O(n), so prompt typing alone waits for
		// a pause; any other change (env keys stripped on load, cwd, files)
		// writes at once.
		$effect(() => {
			const { form, keys, names } = this.watched();
			const { prompt: _prompt, ...rest } = form;
			const launch = this.slotLaunch();
			const key = JSON.stringify({ rest, launch, keys, names, draftId: this.draftId, restored: this.filesRestored });
			const typing = key === this.persistedRest;
			this.persistedRest = key;
			if (this.persistTimer) clearTimeout(this.persistTimer);
			this.persistTimer = null;
			if (typing) this.persistTimer = setTimeout(() => this.flushSlot(), PERSIST_DELAY_MS);
			else this.flushSlot();
		});
		$effect(() => () => {
			if (this.persistTimer) this.flushSlot();
		});
		$effect(() => this.restoreFiles());
		// A failed read is told to the user when the form is sent.
		$effect(() => {
			untrack(() => this.loadDraftFiles())?.catch(() => {});
			return () => {
				this.closed = true;
			};
		});
		$effect(() => {
			const state = this.watched();
			if (this.autosaveSnapshot === null) {
				this.autosaveSnapshot = JSON.stringify(state);
				return;
			}
			if (this.autosaveTimer) clearTimeout(this.autosaveTimer);
			this.autosaveTimer = setTimeout(() => {
				this.autosaveTimer = null;
				const snapshot = JSON.stringify(state);
				if (snapshot === this.autosaveSnapshot) return;
				this.autosaveSnapshot = snapshot;
				void autosave(this);
			}, this.autosaveDelay());
		});
		$effect(() => () => this.cancelAutosave());
	}

	/** Put the given kit on the profile card, once the lists that name it are here;
	 *  without account sharing there are no pools to wait for. */
	private showGiven(given: GivenKit) {
		const pools = hasFeature('account_sharing') ? this.pools.data : [];
		const listed = [this.profilesQuery.data, this.accounts.data, pools];
		if (listed.includes(undefined)) return;
		const profile = this.profiles.find((p) => p.id === given.profileId);
		this.selectedProfileId = profile?.id ?? null;
		if (profile && !given.own) {
			this.profileMachineApplied = this.form.machine_id;
			this.oneOff = null;
			this.given = null;
			return;
		}
		const spec = specFromForm(given.kit, this.allAccounts, this.allPools);
		this.oneOff = profile ? { ...specOf(profile), ...spec } : spec;
		this.givenShown = true;
	}

	/** The launch as the local slot keeps it; prompt, name and env have their own place. */
	private slotLaunch(): Pick<SpawnSlotPayload, 'request' | 'ownKit'> {
		if (this.target !== 'machine') return {};
		return {
			request: { ...this.buildSpawnBody(), prompt: null, name: null, env: {} },
			ownKit: this.sendsGiven || !!this.oneOff
		};
	}

	private watched() {
		return {
			form: $state.snapshot(this.form),
			keys: this.envRows.map((r) => r.key),
			filled: this.envRows.map((r) => r.value.length),
			names: this.files.map((f) => f.name)
		};
	}

	private flushSlot() {
		if (this.persistTimer) clearTimeout(this.persistTimer);
		this.persistTimer = null;
		this.persistSlot();
	}

	private persistSlot() {
		const key = this.form.machine_id
			? spawnSlotKey(this.form.machine_id, this.form.working_dir)
			: this.slotKey;
		if (key !== this.slotKey) {
			drafts.clear(this.slotKey);
			if (this.filesRestored) void attachmentStore.clear(this.slotKey);
			this.slotKey = key;
		}
		const envKeys = this.envRows.map((r) => (r.stored ? { key: r.key, value: '', stored: true } : { key: r.key, value: '' }));
		const {
			context_pack_token: _packToken,
			context_items: _items,
			context_auto: _auto,
			...persisted
		} = this.form;
		const payload: SpawnSlotPayload = {
			...persisted,
			prompt: withoutInvite(persisted.prompt),
			envRows: envKeys,
			draftId: this.draftId,
			attachmentNames: this.files.map((f) => f.name),
			draftFilesLoaded: this.draftFilesLoaded && this.filesRestored,
			...this.slotLaunch()
		};
		drafts.set(this.slotKey, JSON.stringify(payload));
		drafts.set(SPAWN_SLOT, this.slotKey);
		if (this.filesRestored) void attachmentStore.set(this.slotKey, [...this.files]);
	}

	private restoreFiles() {
		if (this.newFollowup || this.carried.length) {
			untrack(() => (this.files = this.withFollowupFiles(this.files)));
			this.filesRestored = true;
			return;
		}
		let live = true;
		this.localFiles = this.att.restore(this.loadKey).then((ok) => {
			if (!live || !ok) return;
			this.filesRestored = true;
			if (this.loadKey !== this.slotKey) void attachmentStore.clear(this.loadKey);
		});
		return () => {
			live = false;
		};
	}

	/** Takes the files stored with the draft into the list; null when there is
	 *  nothing to wait for. Rejects when they cannot be read; the next call tries
	 *  again. A wait drops the current span, so a launch waits before its span. */
	loadDraftFiles(): Promise<void> | null {
		const id = this.draftId;
		if (!id || this.draftFilesLoaded || !this.canAttach) return null;
		this.draftFilesLoading ??= this.fetchDraftFiles(id).finally(() => {
			this.draftFilesLoading = null;
		});
		return this.draftFilesLoading;
	}

	private async fetchDraftFiles(id: string) {
		const stored = await storedDraftFiles(id);
		await this.localFiles;
		if (this.draftId !== id || this.draftFilesLoaded) return;
		const own = new Set(this.slotOfDraft ? this.files.map((f) => f.name) : []);
		const taken = stored.files.filter((f) => !own.has(f.name));
		const names = new Set(taken.map((f) => f.name));
		if (taken.length) this.files = [...taken, ...this.files.filter((f) => !names.has(f.name))];
		this.draftFilesLoaded = true;
		this.syncedFileSet = stored.missing.length ? null : fileSetKey(stored.files);
		const present = new Set(this.files.map((f) => f.name));
		const missing = stored.missing.filter((n) => !present.has(n));
		const { text, dropped } = dropMissingTokens(this.form.prompt, missing);
		if (dropped) {
			this.form.prompt = text;
			toasts.info(m.attachments_missing_dropped({ count: dropped }));
		}
		if (!this.closed) this.flushSlot();
	}

	private withFollowupFiles(files: File[]): File[] {
		const names = new Set(files.map((f) => f.name));
		const out = [...files, ...this.carried.filter((f) => !names.has(f.name))];
		if (!this.followupFile || names.has(BRIEF_FILE_NAME)) return out;
		return [...out, new File([this.followupFile], BRIEF_FILE_NAME, { type: 'text/markdown' })];
	}

	/** Carried files the prompt still names that this launch would not upload. */
	droppedCarried(): string[] {
		const shipped = new Set((this.target === 'machine' ? this.uploadFiles : []).map((f) => f.name));
		return this.carried
			.map((f) => f.name)
			.filter((n) => !shipped.has(n) && this.form.prompt.includes(`[${n}]`));
	}

	cancelAutosave() {
		if (this.autosaveTimer) clearTimeout(this.autosaveTimer);
		this.autosaveTimer = null;
	}

	buildSpawnBody(): SpawnRequest {
		const f = this.effectiveForm;
		const body = buildSpawnBody(
			{ ...f, context_items: [...new Set([...f.context_items, ...this.contextPins])] },
			this.spawnProvider,
			envMap(this.envRows),
			this.followupParent,
			this.selectedProfileId,
			this.archiveSource
		);
		if (!this.canLabel) delete body.label_ids;
		return body;
	}
	draftBody(): SpawnRequest {
		const body = draftBody(this.buildSpawnBody(), this.envRows, this.uploadFiles);
		return { ...body, prompt: body.prompt ? withoutInvite(body.prompt) || null : null };
	}

	/** Whether the form holds anything the user would miss. */
	isDirty(): boolean {
		return (
			!!this.form.prompt.trim() ||
			!!this.form.name.trim() ||
			this.envRows.some((r) => r.key.trim()) ||
			this.files.length > 0
		);
	}
	/** Write the form to its draft row now; false when it can't be a draft yet. */
	flushDraft(): Promise<boolean> {
		return autosave(this);
	}

	private resetForm() {
		this.cancelAutosave();
		if (this.persistTimer) clearTimeout(this.persistTimer);
		this.persistTimer = null;
		this.draftId = null;
		this.syncedFileSet = '';
		drafts.clear(this.slotKey);
		drafts.clear(SPAWN_SLOT);
		this.form = { ...blank, machine_id: this.form.machine_id, dispatcher: this.form.dispatcher };
		this.envRows = [];
		this.files = [];
		this.att.images.reset();
		this.oneOff = null;
		this.given = null;
		this.givenShown = false;
		this.dictated = false;
	}
	discardMirror() {
		if (!this.draftId || !this.canDraft) return;
		const id = this.draftId;
		this.draftId = null;
		this.actions.discardDraft(id).catch(() => {});
	}
	/** Show the sharing warning and wait for the spawner's answer. */
	askSharing(): Promise<boolean> {
		this.sharingAnswer?.(false);
		return new Promise((resolve) => {
			this.sharingAnswer = (confirmed) => {
				this.sharingAnswer = null;
				resolve(confirmed);
			};
		});
	}
	/** The form is done with: reset it and hand back to the host. */
	finish(sessionId: string | null = null) {
		this.resetForm();
		this.onspawned(sessionId);
		this.onclose();
	}

	setTarget(value: string) {
		this.target = value === 'dispatch' ? 'dispatch' : 'machine';
	}

	/** Never the prompt or env values: only what identifies where it went. */
	private spanAttrs(mode: 'launch' | 'draft' | 'dispatch') {
		return mode === 'dispatch'
			? { 'cctui.spawn.mode': mode, 'cctui.harness': this.form.dispatch_adapter || 'claude-code' }
			: {
					'cctui.spawn.mode': mode,
					'cctui.machine_id': this.form.machine_id,
					'cctui.harness': this.effectiveForm.adapter_id
				};
	}

	submit = async () => {
		if (!this.valid || this.busy) return;
		const dropped = this.droppedCarried();
		if (dropped.length) {
			toasts.error(m.followup_attach_dropped({ names: dropped.join(', ') }));
			return;
		}
		this.busy = true;
		promptHistory.push(this.form.prompt);
		try {
			if (this.target === 'machine') {
				const stored = this.loadDraftFiles();
				if (stored) await stored;
				await withUserSpan(SPAWN_SPAN, this.spanAttrs('launch'), () => spawnOnMachine(this));
			} else {
				await withUserSpan(SPAWN_SPAN, this.spanAttrs('dispatch'), () => dispatchToK8s(this));
			}
		} catch (e) {
			const msg = errMessage(e);
			toasts.error(
				this.target === 'machine'
					? m.spawn_toast_spawn_failed({ error: msg })
					: m.spawn_toast_dispatch_failed({ error: msg })
			);
		} finally {
			this.busy = false;
		}
	};

	submitDraft = async () => {
		if (!this.draftValid || this.busy) return;
		this.busy = true;
		try {
			const stored = this.loadDraftFiles();
			if (stored) await stored;
			await withUserSpan(SPAWN_SPAN, this.spanAttrs('draft'), () => saveDraft(this));
		} catch (e) {
			toasts.error(m.spawn_toast_save_draft_failed({ error: errMessage(e) }));
		} finally {
			this.busy = false;
		}
	};

	scheduleLaunch = async (at: Date) => {
		if (!this.canSchedule || !this.draftValid || this.busy) return;
		this.busy = true;
		try {
			await queueLaunch(this, at);
		} catch (e) {
			toasts.error(m.spawn_toast_schedule_failed({ error: errMessage(e) }));
		} finally {
			this.busy = false;
		}
	};

	/** True once the draft became a schedule; a failure is toasted. */
	scheduleRepeat = async (body: RepeatDraftRequest): Promise<boolean> => {
		if (!this.canRepeat || !this.draftValid || this.busy) return false;
		this.busy = true;
		try {
			await queueRepeat(this, body);
			return true;
		} catch (e) {
			toasts.error(m.spawn_toast_schedule_failed({ error: errMessage(e) }));
			return false;
		} finally {
			this.busy = false;
		}
	};

	clearForm = () => {
		this.discardMirror();
		this.resetForm();
		if (this.docked()) this.onclose();
	};
}
