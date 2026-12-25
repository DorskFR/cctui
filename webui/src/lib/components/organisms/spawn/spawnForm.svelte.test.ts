// @vitest-environment happy-dom
import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { drafts, LAST_SPAWN_LABELS, LAST_SPAWN_NAME, SPAWN_SLOT, spawnSlotKey } from '#lib/drafts.ts';
import { BRIEF_FILE_NAME, FOLLOWUP_RELATION, INLINE_BRIEF_MAX_BYTES, followupPrefill } from '#lib/followup.ts';
import type { SessionListItem } from '@bindings/SessionListItem';
import { attachmentStore } from '#lib/attachmentStore.ts';
import { SpawnForm, type SpawnFormOptions } from './spawnForm.svelte';
import { dispatchToK8s, saveDraft, spawnOnMachine } from './spawnSubmit';
import { dictateIntoPrompt } from './spawnDictation';
import { NO_ACCOUNT } from './options';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';
import type { Feature } from '@bindings/Feature';

const machineList = [
	{
		machine_id: 'm-uuid-1',
		name: 'box',
		display_name: 'box',
		hue: null,
		liveness: 'online',
		last_seen_at: '2026-01-01T00:00:00Z',
		resources: null,
		updated_at: null
	}
];
let dispatcherList: string[] = [];
const spawn = vi.fn();
const updateDraft = vi.fn();
const setDraftAttachments = vi.fn();
const listSessions = vi.fn();
const discardDraft = vi.fn();
const launchDraft = vi.fn();
const scheduleDraftLaunch = vi.fn();
const dispatch = vi.fn();
const attachLabel = vi.fn();
const createProfile = vi.fn();
let poolList: unknown[] | undefined = [];
const sessionAttachments = vi.fn();

vi.mock('#lib/queries/index.ts', () => {
	const q = <T>(data: T) => ({ data, isLoading: false, isError: false });
	return {
		useMachineResources: () => q(machineList),
		useDispatchers: () => q(dispatcherList),
		useSessions: () => q({ sessions: [] }),
		useRecentDirs: () => q([]),
		useAccounts: () => q([]),
		useAccountPools: () => q(poolList),
		useLabels: () => q({ labels: [] }),
		useProfiles: () => q([]),
		useProfileActions: () => ({
			create: createProfile,
			update: async () => ({}),
			remove: async () => {}
		}),
		useAllAccountsUsage: () => q([]),
		useSessionActions: () => ({
			spawn,
			updateDraft,
			setDraftAttachments,
			discardDraft,
			launchDraft,
			scheduleDraftLaunch,
			dispatch,
			attachLabel
		}),
		endpoints: {
			machineDirs: async () => [],
			sessions: () => listSessions(),
			session: async () => ({}),
			sessionAttachments: (id: string) => sessionAttachments(id)
		}
	};
});

vi.mock('#lib/settings.svelte.ts', () => ({
	settings: {
		state: { display: { archiveShortcut: true } },
		lastDirFor: () => null,
		lastEntryFor: () => null,
		recallSpawn: () => null,
		rememberSpawn: () => {}
	}
}));

vi.mock('#lib/ws.svelte.ts', async () => {
	const { CommandWaiters } = await import('#lib/ws/commands.ts');
	return { ws: {
		sessions: [],
		onCommandResult: () => () => {},
		onSessionEnded: () => () => {},
		awaitSpawn: (commandId: string, sessionId: string | null, opts: object) =>
			new CommandWaiters().awaitSpawn(commandId, sessionId, {
				...opts, probeIntervalMs: 1, timeoutMs: 100
			})
	} };
});

const SLOT = spawnSlotKey('m-uuid-1', '/w');
const source = {
	id: 's-source',
	name: 'src',
	working_dir: '/w',
	machine_id: 'm-uuid-1',
	adapter_id: 'claude-code',
	labels: []
} as unknown as SessionListItem;
const shot = () => new File(['png'], 'shot.png', { type: 'image/png' });
const followupWithShot = () =>
	followupPrefill(source, 'brief', { instruction: '[shot.png] why?', files: [shot()] });
const settle = () => new Promise((r) => setTimeout(r, 0));
let stop: (() => void) | undefined;

function open(opts: Partial<SpawnFormOptions> = {}): SpawnForm {
	let sf!: SpawnForm;
	stop = $effect.root(() => {
		sf = new SpawnForm({
			onclose: () => {},
			onspawned: () => {},
			autosaveDelay: () => 10_000,
			...opts
		});
	});
	flushSync();
	return sf;
}

beforeEach(async () => {
	localStorage.clear();
	await attachmentStore.clearAll();
	dispatcherList = [];
	spawn.mockReset();
	updateDraft.mockReset();
	setDraftAttachments.mockReset();
	listSessions.mockReset().mockResolvedValue({ sessions: [] });
	discardDraft.mockReset().mockResolvedValue(undefined);
	launchDraft.mockReset();
	scheduleDraftLaunch.mockReset().mockResolvedValue(undefined);
	dispatch.mockReset().mockResolvedValue({ dispatcher: 'k8s-a', handle: 'jobs/1' });
	attachLabel.mockReset().mockResolvedValue(undefined);
	sessionAttachments.mockReset().mockResolvedValue([]);
	createProfile.mockReset().mockResolvedValue({ id: 'p-1', name: 'Default' });
	poolList = [];
});
afterEach(() => {
	stop?.();
	stop = undefined;
});

describe('the first profile', () => {
	const SHARING: Feature[] = ['account_sharing'];
	afterEach(() => setCapabilitiesForTest(null));

	it('is made without account pools where accounts are not shared', () => {
		poolList = undefined;
		setCapabilitiesForTest({ features: [], switchable: SHARING });
		open();
		expect(createProfile).toHaveBeenCalledOnce();
	});

	it('waits for the pools where accounts are shared', () => {
		poolList = undefined;
		setCapabilitiesForTest({ features: SHARING, switchable: SHARING });
		open();
		expect(createProfile).not.toHaveBeenCalled();
	});
});

describe('SpawnForm draft restore', () => {
	it('resumes the slot last in progress, re-proposing env keys without values', () => {
		drafts.set(
			SLOT,
			JSON.stringify({
				machine_id: 'm-uuid-1',
				working_dir: '/w',
				prompt: 'resume me',
				name: 'run-3',
				draftId: 'd-1',
				envRows: [{ key: 'TOKEN', value: 'leaked?' }],
				attachmentNames: []
			})
		);
		drafts.set(SPAWN_SLOT, SLOT);
		const sf = open();
		expect(sf.form.prompt).toBe('resume me');
		expect(sf.form.name).toBe('run-3');
		expect(sf.form.working_dir).toBe('/w');
		expect(sf.draftId).toBe('d-1');
		expect(sf.envRows).toEqual([{ key: 'TOKEN', value: '' }]);
		expect(sf.isDirty()).toBe(true);
	});

	it('proposes the next session name on a fresh open', () => {
		drafts.set(LAST_SPAWN_NAME, 'run-7');
		const sf = open();
		expect(sf.form.name).toBe('run-8');
		expect(sf.form.machine_id).toBe('m-uuid-1');
		expect(sf.isDirty()).toBe(true);
	});

	it('keeps the persisted slot current with the form', () => {
		vi.useFakeTimers();
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'typed';
		sf.envRows = [{ key: 'SECRET', value: 'never-on-disk' }];
		flushSync();
		vi.advanceTimersByTime(300);
		vi.useRealTimers();
		const saved = JSON.parse(drafts.get(SLOT));
		expect(saved.prompt).toBe('typed');
		expect(saved.envRows).toEqual([{ key: 'SECRET', value: '' }]);
		expect(drafts.get(SPAWN_SLOT)).toBe(SLOT);
	});
});

describe('SpawnForm draft persistence', () => {
	afterEach(() => vi.useRealTimers());

	it('writes the slot once typing pauses, not on every keystroke', () => {
		vi.useFakeTimers();
		const sf = open();
		sf.form.working_dir = '/w';
		flushSync();
		vi.advanceTimersByTime(300);
		const set = vi.spyOn(drafts, 'set');
		for (const ch of 'hello') {
			sf.form.prompt += ch;
			flushSync();
			vi.advanceTimersByTime(50);
		}
		expect(set.mock.calls.filter(([k]) => k === SLOT)).toHaveLength(0);
		vi.advanceTimersByTime(300);
		expect(set.mock.calls.filter(([k]) => k === SLOT)).toHaveLength(1);
		expect(JSON.parse(drafts.get(SLOT)).prompt).toBe('hello');
	});

	it('flushes a pending write when the form closes', () => {
		vi.useFakeTimers();
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'last words';
		flushSync();
		stop?.();
		stop = undefined;
		expect(JSON.parse(drafts.get(SLOT)).prompt).toBe('last words');
	});
});

describe('SpawnForm large paste', () => {
	const paste = (text: string) => {
		let prevented = false;
		const e = {
			preventDefault: () => (prevented = true),
			clipboardData: { items: [], files: [], getData: () => text }
		} as unknown as ClipboardEvent;
		return { e, prevented: () => prevented };
	};

	it('stages a long paste as a paste-N.txt attachment and keeps it out of the prompt', async () => {
		const sf = open();
		await settle();
		const text = Array.from({ length: 3000 }, (_, i) => `line ${i}`).join('\n');
		const p = paste(text);
		sf.att.onPaste(p.e);
		expect(p.prevented()).toBe(true);
		await vi.waitFor(() => expect(sf.files.map((f) => f.name)).toEqual(['paste-1.txt']));
		expect(await sf.files[0].text()).toBe(text);
		expect(sf.form.prompt).not.toContain('line 0');
		expect(sf.form.prompt).toContain('[paste-1.txt]');
	});

	it('moves a masked paste into the prompt as text', async () => {
		const sf = open();
		await settle();
		const text = 'a brief\n'.repeat(400);
		sf.att.onPaste(paste(text).e);
		await vi.waitFor(() => expect(sf.files).toHaveLength(1));
		await sf.att.insertAsText(sf.files[0]);
		expect(sf.form.prompt).toBe(text);
		expect(sf.files).toEqual([]);
	});

	it('leaves a short paste to the field', () => {
		const sf = open();
		const p = paste('short');
		sf.att.onPaste(p.e);
		expect(p.prevented()).toBe(false);
		expect(sf.files).toEqual([]);
	});

	it('clears an oversized restored prompt in one action', () => {
		drafts.set(SLOT, JSON.stringify({ machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'x\n'.repeat(3000) }));
		drafts.set(SPAWN_SLOT, SLOT);
		const sf = open();
		sf.clearForm();
		expect(sf.form.prompt).toBe('');
		expect(drafts.get(SLOT)).toBe('');
	});
});

describe('SpawnForm attachment names', () => {
	const shot = (name: string) => new File(['x'], name, { type: 'text/plain' });

	it('marks attached files at the prompt caret and sends their names in place', async () => {
		const sf = open();
		await settle();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'look here: and there';
		const el = document.createElement('textarea');
		el.value = sf.form.prompt;
		el.setSelectionRange(10, 10);
		sf.promptEl = el;
		sf.att.add([shot('a.txt'), shot('b.txt')]);
		await vi.waitFor(() => expect(sf.files).toHaveLength(2));
		expect(sf.form.prompt).toBe('look here: [a.txt] [b.txt] and there');
		expect(sf.buildSpawnBody().prompt).toBe('look here: [a.txt] [b.txt] and there');
	});

	it("drops a removed file's name from the prompt", async () => {
		const sf = open();
		await settle();
		sf.att.add([shot('a.txt'), shot('b.txt')]);
		await vi.waitFor(() => expect(sf.files).toHaveLength(2));
		sf.att.remove('a.txt');
		expect(sf.form.prompt).toBe('[b.txt]');
	});
});

describe('SpawnForm prefill', () => {
	it('seeds the form, env keys, labels and draft id from the prefill', () => {
		const sf = open({
			prefill: {
				machine_id: 'm-uuid-1',
				working_dir: '/w',
				prompt: 'go',
				draft_id: 'd-9',
				env_keys: 'A,B',
				label_ids: 'l1,l2'
			}
		});
		expect(sf.form.prompt).toBe('go');
		expect(sf.form.working_dir).toBe('/w');
		expect(sf.draftId).toBe('d-9');
		expect(sf.envRows).toEqual([
			{ key: 'A', value: '', stored: true },
			{ key: 'B', value: '', stored: true }
		]);
		expect(sf.form.labels).toEqual(['l1', 'l2']);
	});

	it('lets non-empty prefill values win over the slot without clearing the rest', () => {
		drafts.set(SLOT, JSON.stringify({ machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'old', name: 'kept' }));
		const sf = open({ prefill: { machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'new', name: '' } });
		expect(sf.form.prompt).toBe('new');
		expect(sf.form.name).toBe('kept');
	});

	it('marks a follow-up and its archive choice', () => {
		const sf = open({
			prefill: {
				machine_id: 'm-uuid-1',
				working_dir: '/w',
				relation: FOLLOWUP_RELATION,
				parent_session_id: 's-parent',
				archive_source: '1'
			}
		});
		expect(sf.followupParent).toBe('s-parent');
		expect(sf.archiveSource).toBe(true);
		expect(sf.buildSpawnBody().archive_source).toBe(true);
		sf.archiveSource = false;
		expect(sf.buildSpawnBody()).not.toHaveProperty('archive_source');
		expect(sf.buildSpawnBody().parent_session_id).toBe('s-parent');
	});

	it('launches a follow-up with the files its source composer had staged', async () => {
		spawn.mockResolvedValue({ command_id: 'c-1', session_id: null });
		const sf = open({ prefill: followupWithShot() });
		await vi.waitFor(() => expect(sf.files.map((f) => f.name)).toEqual(['shot.png']));
		expect(sf.form.prompt).toContain('[shot.png] why?');
		expect(sf.droppedCarried()).toEqual([]);
		await spawnOnMachine(sf);
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][1].map((f: File) => f.name)).toEqual(['shot.png']);
	});

	it('a follow-up uploads only its carried files and brief, not a saved draft on the same folder', async () => {
		drafts.set(
			SLOT,
			JSON.stringify({
				machine_id: 'm-uuid-1',
				working_dir: '/w',
				prompt: 'unrelated [old.txt]',
				draftId: 'd-old',
				attachmentNames: ['old.txt']
			})
		);
		await attachmentStore.set(SLOT, [new File(['old'], 'old.txt')]);
		spawn.mockResolvedValue({ command_id: 'c-1', session_id: null });
		const brief = 'x'.repeat(INLINE_BRIEF_MAX_BYTES + 1);
		const sf = open({
			prefill: followupPrefill(source, brief, { instruction: '[shot.png] why?', files: [shot()] })
		});
		await settle();
		expect(sf.files.map((f) => f.name)).toEqual(['shot.png', BRIEF_FILE_NAME]);
		expect(sf.draftId).toBeNull();
		await spawnOnMachine(sf);
		expect(spawn.mock.calls[0][1].map((f: File) => f.name)).toEqual(['shot.png', BRIEF_FILE_NAME]);
		expect(discardDraft).not.toHaveBeenCalledWith('d-old');
	});
});

describe('SpawnForm validation', () => {
	it('needs a machine and a cwd to spawn, and a prompt to autosave', () => {
		const sf = open();
		expect(sf.spawnValid).toBe(false);
		expect(sf.valid).toBe(false);
		sf.form.working_dir = '/w';
		expect(sf.spawnValid).toBe(true);
		expect(sf.valid).toBe(true);
		expect(sf.draftValid).toBe(true);
		expect(sf.autosaveReady).toBe(false);
		sf.form.prompt = 'do it';
		expect(sf.autosaveReady).toBe(true);
	});

	it('rejects malformed env keys for launch but not for a draft', () => {
		const sf = open();
		sf.form.working_dir = '/w';
		sf.envRows = [{ key: 'bad-key', value: 'x' }];
		expect(sf.badEnvKeys).toHaveLength(1);
		expect(sf.secretsValid).toBe(false);
		expect(sf.valid).toBe(false);
		expect(sf.draftValid).toBe(true);
	});

	it('validates the dispatch target on its own fields', () => {
		dispatcherList = ['k8s-a'];
		const sf = open();
		flushSync();
		expect(sf.canDispatch).toBe(true);
		expect(sf.form.dispatcher).toBe('k8s-a');
		sf.setTarget('dispatch');
		expect(sf.target).toBe('dispatch');
		expect(sf.valid).toBe(false);
		expect(sf.draftValid).toBe(false);
		sf.form.prompt = 'run';
		expect(sf.valid).toBe(true);
		sf.setTarget('anything-else');
		expect(sf.target).toBe('machine');
	});
});

describe('SpawnForm dispatch labels', () => {
	it('sends them along, so they stay when the page is closed', async () => {
		dispatcherList = ['k8s-a'];
		const sf = open();
		sf.setTarget('dispatch');
		sf.form.prompt = 'run';
		await dispatchToK8s(sf);
		expect(dispatch.mock.calls[0][0]).not.toHaveProperty('label_ids');
		sf.form.labels = ['l1'];
		await dispatchToK8s(sf);
		expect(dispatch.mock.calls[1][0].label_ids).toEqual(['l1']);
	});
});

describe('SpawnForm submit label', () => {
	it('names the action alone, without the keyboard chord', () => {
		dispatcherList = ['k8s-a'];
		const sf = open();
		expect(sf.spawnLabel).toBe('Launch');
		sf.setTarget('dispatch');
		flushSync();
		expect(sf.spawnLabel).toBe('Dispatch');
	});
});

describe('SpawnForm spawn body', () => {
	it('maps the account choice onto the request', () => {
		const sf = open();
		sf.form.working_dir = '/w/';
		sf.form.prompt = ' hi ';
		sf.form.labels = ['l1'];
		let body = sf.buildSpawnBody();
		expect(body.working_dir).toBe('/w');
		expect(body.prompt).toBe('hi');
		expect(body.auto_account).toBe(true);
		expect(body.no_account).toBe(false);
		expect(body.label_ids).toEqual(['l1']);
		expect(body.save_draft).toBe(false);
		sf.form.account = NO_ACCOUNT;
		body = sf.buildSpawnBody();
		expect(body.no_account).toBe(true);
		expect(body.auto_account).toBe(false);
		expect(body.account).toBeNull();
	});

	it('sends env names and new values for the server to seal, with attachment names', () => {
		const sf = open();
		sf.envRows = [{ key: ' K1 ', value: 'v' }, { key: '', value: '' }];
		sf.files = [new File(['x'], 'notes.md')];
		const body = sf.draftBody();
		expect(body.env).toEqual({ K1: 'v' });
		expect(body.env_keys).toEqual(['K1']);
		expect(body.attachment_names).toEqual(['notes.md']);
	});

	it('keeps a stored value by name, replaces it with a typed one and drops a removed one', () => {
		const sf = open({ prefill: { machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'go', draft_id: 'd-1', env_keys: 'KEEP,SWAP,GONE' } });
		expect(sf.envRows.every((r) => r.stored)).toBe(true);
		sf.envRows = sf.envRows
			.filter((r) => r.key !== 'GONE')
			.map((r) => (r.key === 'SWAP' ? { ...r, value: 'new' } : r));
		const body = sf.draftBody();
		expect(body.env_keys).toEqual(['KEEP', 'SWAP']);
		expect(body.env).toEqual({ SWAP: 'new' });
	});
});

describe('SpawnForm auto-archive', () => {
	it('is off by default and rides the spawn and draft bodies once ticked', () => {
		const sf = open();
		sf.form.working_dir = '/w';
		expect(sf.form.auto_archive).toBe(false);
		expect(sf.buildSpawnBody().auto_archive).toBe(false);
		sf.form.auto_archive = true;
		expect(sf.buildSpawnBody().auto_archive).toBe(true);
		expect(sf.draftBody().auto_archive).toBe(true);
	});

	it('is restored from the local slot', () => {
		drafts.set(SLOT, JSON.stringify({ machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'p', auto_archive: true }));
		drafts.set(SPAWN_SLOT, SLOT);
		expect(open().form.auto_archive).toBe(true);
	});

	it("follows an edited draft's flag over the slot", () => {
		const base = { machine_id: 'm-uuid-1', working_dir: '/w', draft_id: 'd-1' };
		drafts.set(SLOT, JSON.stringify({ machine_id: 'm-uuid-1', working_dir: '/w', auto_archive: true }));
		expect(open({ prefill: { ...base, auto_archive: '0' } }).form.auto_archive).toBe(false);
		stop?.();
		localStorage.clear();
		expect(open({ prefill: { ...base, auto_archive: '1' } }).form.auto_archive).toBe(true);
	});

	it('is stored on the draft a scheduled launch replays, then cleared', async () => {
		spawn.mockResolvedValue({ command_id: 'draft-7', status: 'draft' });
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'nightly digest';
		sf.form.auto_archive = true;
		flushSync();
		await sf.scheduleLaunch(new Date(Date.now() + 3_600_000));
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][0]).toMatchObject({ save_draft: true, auto_archive: true });
		expect(scheduleDraftLaunch).toHaveBeenCalledWith('draft-7', expect.any(String));
		expect(sf.form.auto_archive).toBe(false);
	});
});

describe('SpawnForm draft attachments', () => {
	const settle = () => new Promise((r) => setTimeout(r, 0));

	it('ships the files with the draft and re-sends them only when the set changes', async () => {
		spawn.mockResolvedValue({ command_id: 'draft-1', status: 'draft' });
		updateDraft.mockResolvedValue({ command_id: 'draft-1', status: 'draft' });
		setDraftAttachments.mockResolvedValue([]);
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'see [shot.png]';
		const shot = new File(['png'], 'shot.png');
		const notes = new File(['md'], 'notes.md');
		sf.files = [shot, notes];

		await saveDraft(sf);
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][0]).toMatchObject({
			save_draft: true,
			attachment_names: ['shot.png', 'notes.md']
		});
		expect(spawn.mock.calls[0][1]).toEqual([shot, notes]);
		expect(setDraftAttachments).not.toHaveBeenCalled();
	});

	it('autosave saves the text only and leaves the files in the browser', async () => {
		spawn.mockResolvedValue({ command_id: 'draft-1', status: 'draft' });
		updateDraft.mockResolvedValue({ command_id: 'draft-1', status: 'draft' });
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'see [shot.png]';
		sf.files = [new File(['png'], 'shot.png')];
		flushSync();

		expect(await sf.flushDraft()).toBe(true);
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][1]).toEqual([]);

		expect(await sf.flushDraft()).toBe(true);
		expect(updateDraft).toHaveBeenCalledTimes(1);
		expect(setDraftAttachments).not.toHaveBeenCalled();
	});

	it('uploads the files once the user saves a draft autosave created', async () => {
		updateDraft.mockResolvedValue({ command_id: 'draft-1', status: 'draft' });
		setDraftAttachments.mockResolvedValue([]);
		await attachmentStore.clearAll();
		const sf = open({ prefill: { machine_id: 'm-uuid-1', working_dir: '/w', draft_id: 'draft-1' } });
		sf.form.prompt = 'p';
		const shot = new File(['png'], 'saved.png');
		sf.files = [shot];
		flushSync();

		expect(await sf.flushDraft()).toBe(true);
		expect(setDraftAttachments).not.toHaveBeenCalled();

		await saveDraft(sf);
		expect(setDraftAttachments).toHaveBeenCalledTimes(1);
		expect(setDraftAttachments.mock.calls[0]).toEqual(['draft-1', [shot]]);
	});

	it('keeps a file attached while the stored set was still restoring', async () => {
		const restored = new File(['old'], 'restored.png');
		await attachmentStore.set(SLOT, [restored]);
		localStorage.setItem('cctui_spawn_slot', SLOT);
		drafts.set(SLOT, JSON.stringify({ machine_id: 'm-uuid-1', working_dir: '/w', prompt: '[restored.png] [pasted.txt]', attachmentNames: ['restored.png', 'pasted.txt'] }));
		const sf = open();
		const pasted = new File(['new'], 'pasted.txt');
		sf.files = [pasted];
		await settle();
		expect(sf.files.map((f) => f.name)).toEqual(['restored.png', 'pasted.txt']);
		expect(sf.form.prompt).toBe('[restored.png] [pasted.txt]');
	});
});


describe('SpawnForm on a draft saved with files', () => {
	const prefill = { machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'see [shot.png]', draft_id: 'd-1' };
	const names = (files: File[]) => files.map((f) => f.name);
	const fetchBlob = vi.fn();

	beforeEach(() => {
		sessionAttachments.mockResolvedValue([{ name: 'shot.png', hash: 'h1', content_type: 'image/png' }]);
		fetchBlob.mockReset().mockImplementation(async () => new Response('png'));
		vi.stubGlobal('fetch', fetchBlob);
		spawn.mockResolvedValue({ command_id: 'c-1', session_id: null });
		updateDraft.mockResolvedValue({ command_id: 'd-1', status: 'draft' });
		setDraftAttachments.mockResolvedValue([]);
	});
	afterEach(() => vi.unstubAllGlobals());

	it('launches with them', async () => {
		const sf = open({ prefill });
		await spawnOnMachine(sf);
		expect(sessionAttachments).toHaveBeenCalledWith('d-1');
		expect(fetchBlob.mock.calls.some(([url]) => String(url).endsWith('/sessions/d-1/blobs/h1'))).toBe(true);
		expect(names(spawn.mock.calls[0][1])).toEqual(['shot.png']);
	});

	it('sends them again only once the set has changed, and then all of it', async () => {
		await saveDraft(open({ prefill }));
		expect(setDraftAttachments).not.toHaveBeenCalled();
		stop?.();

		const sf = open({ prefill });
		sf.files = [new File(['md'], 'notes.md')];
		await saveDraft(sf);
		expect(setDraftAttachments).toHaveBeenCalledTimes(1);
		expect(names(setDraftAttachments.mock.calls[0][1])).toEqual(['shot.png', 'notes.md']);
	});

	it('does not bring back one that was removed before the form was closed', async () => {
		const sf = open({ prefill });
		await vi.waitFor(() => expect(names(sf.files)).toEqual(['shot.png']));
		sf.att.remove('shot.png');
		flushSync();
		stop?.();

		const again = open();
		await settle();
		expect(again.draftId).toBe('d-1');
		await saveDraft(again);
		expect(setDraftAttachments.mock.calls).toEqual([['d-1', []]]);
	});

	it('starts nothing while they cannot be read, and tries again', async () => {
		fetchBlob.mockImplementation(async () => new Response('{}', { status: 403 }));
		const sf = open({ prefill });
		await expect(spawnOnMachine(sf)).rejects.toThrow();
		expect(spawn).not.toHaveBeenCalled();
		fetchBlob.mockImplementation(async () => new Response('png'));
		await spawnOnMachine(sf);
		expect(names(spawn.mock.calls[0][1])).toEqual(['shot.png']);
	});

	it('goes on without one the server has lost, and stores the set anew', async () => {
		fetchBlob.mockImplementation(async () => new Response('', { status: 404 }));
		const sf = open({ prefill });
		await vi.waitFor(() => expect(sf.form.prompt).toBe('see'));
		await saveDraft(sf);
		expect(setDraftAttachments.mock.calls[0]).toEqual(['d-1', []]);
	});
});

describe('SpawnForm native-id launch confirmation', () => {
	it('clears the dock and its persisted draft when Codex registers without an ack', async () => {
		const onspawned = vi.fn();
		const onclose = vi.fn();
		const sf = open({ docked: () => true, onspawned, onclose });
		await settle();
		sf.form.working_dir = '/w';
		sf.form.adapter_id = 'codex';
		sf.form.name = 'Native thread';
		sf.form.prompt = 'Do the work';
		sf.files = [new File(['brief'], 'brief.txt')];
		sf.draftId = 'draft-mirror';
		flushSync();
		spawn.mockResolvedValue({ command_id: 'codex-command', session_id: null });
		listSessions.mockResolvedValue({ sessions: [{
			id: 'native-thread', machine_id: 'm-uuid-1',
			metadata: { spawn_key: 'codex-command' }, end_reason: null
		}] });
		await spawnOnMachine(sf);
		flushSync();
		expect(onspawned).toHaveBeenCalledWith('native-thread');
		expect(onclose).toHaveBeenCalledOnce();
		expect(discardDraft).toHaveBeenCalledWith('draft-mirror');
		expect(sf.form.prompt).toBe('');
		expect(sf.form.name).toBe('');
		expect(sf.files).toEqual([]);
		// Remounting the permanent dock must not resurrect the submitted prompt.
		stop?.();
		const reopened = open({ docked: () => true });
		expect(reopened.form.prompt).toBe('');
	});

	it('launches through the draft when a stored env value is kept, sending only new values', async () => {
		const sf = open({
			docked: () => true,
			prefill: { machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'go', draft_id: 'd-7', env_keys: 'KEEP' }
		});
		await settle();
		sf.envRows = [...sf.envRows, { key: 'NEW', value: 'typed' }];
		flushSync();
		updateDraft.mockResolvedValue({ command_id: 'd-7', status: 'draft' });
		launchDraft.mockResolvedValue({ command_id: 'launch-cmd', status: 'dispatched', session_id: null });
		await spawnOnMachine(sf);
		expect(spawn).not.toHaveBeenCalled();
		expect(updateDraft.mock.calls[0][0]).toBe('d-7');
		expect(updateDraft.mock.calls[0][1]).toMatchObject({ env_keys: ['KEEP', 'NEW'], env: { NEW: 'typed' } });
		expect(launchDraft).toHaveBeenCalledWith('d-7', { NEW: 'typed' });
	});

	it('spawns directly once every stored env value is replaced', async () => {
		const sf = open({
			docked: () => true,
			prefill: { machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'go', draft_id: 'd-8', env_keys: 'KEEP' }
		});
		await settle();
		sf.envRows = sf.envRows.map((r) => ({ ...r, value: 'fresh' }));
		flushSync();
		spawn.mockResolvedValue({ command_id: 'c-1', status: 'dispatched', session_id: null });
		await spawnOnMachine(sf);
		expect(launchDraft).not.toHaveBeenCalled();
		expect(spawn.mock.calls[0][0]).toMatchObject({ env: { KEEP: 'fresh' } });
	});

	it('keeps the draft when no session or ack confirms the launch', async () => {
		const sf = open({ docked: () => true });
		sf.form.prompt = 'Keep this unconfirmed request';
		sf.draftId = 'draft-mirror';
		spawn.mockResolvedValue({ command_id: 'missing-command', session_id: null });
		await spawnOnMachine(sf);
		expect(sf.form.prompt).toBe('Keep this unconfirmed request');
		expect(discardDraft).not.toHaveBeenCalled();
	});
});

describe('SpawnForm dictation', () => {
	it('lands a dictated transcript in the prompt after what is typed', async () => {
		const sf = open();
		sf.form.working_dir = '/w';
		await dictateIntoPrompt(sf, 'Fix the login bug', false);
		expect(sf.buildSpawnBody().prompt).toBe('Fix the login bug');
		await dictateIntoPrompt(sf, 'then add a test', false);
		expect(sf.buildSpawnBody().prompt).toBe('Fix the login bug\n\nthen add a test');
		expect(spawn).not.toHaveBeenCalled();
	});

	it('spawns with the transcript as the session prompt when auto-send is on', async () => {
		const sf = open();
		await settle();
		sf.form.working_dir = '/w';
		flushSync();
		spawn.mockResolvedValue({ command_id: 'voice-command', session_id: null });
		await dictateIntoPrompt(sf, 'Fix the login bug', true);
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][0]).toMatchObject({
			prompt: 'Fix the login bug',
			working_dir: '/w',
			dictated: true
		});
	});

	it('marks only a spawn whose prompt went through the mic as dictated', async () => {
		const sf = open();
		await settle();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'typed task';
		flushSync();
		spawn.mockResolvedValue({ command_id: 'typed-command', session_id: null });
		await sf.submit();
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][0].dictated).toBeUndefined();
		expect(sf.buildSpawnBody().dictated).toBeUndefined();
	});
});

describe('SpawnForm with features off', () => {
	const SWITCHABLE: Feature[] = ['machine_spawn', 'drafts', 'scheduling', 'uploads', 'profiles'];
	const off = (...names: Feature[]) =>
		setCapabilitiesForTest({
			features: SWITCHABLE.filter((f) => !names.includes(f)),
			switchable: SWITCHABLE
		});
	afterEach(() => setCapabilitiesForTest(null));

	it('is a dispatch form whatever is picked without machine_spawn', () => {
		off('machine_spawn');
		dispatcherList = ['k8s'];
		const sf = open();
		expect(sf.target).toBe('dispatch');
		sf.setTarget('machine');
		expect(sf.target).toBe('dispatch');
		expect(sf.showTargetTabs).toBe(false);
		expect(sf.canDraft).toBe(false);
	});

	it('shows both tabs with every feature on', () => {
		off();
		dispatcherList = ['k8s'];
		const sf = open();
		expect(sf.target).toBe('machine');
		expect(sf.showTargetTabs).toBe(true);
	});

	it('neither autosaves nor discards a draft without drafts', async () => {
		off('drafts');
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'p';
		sf.draftId = 'draft-1';
		flushSync();
		expect(sf.draftValid).toBe(false);
		expect(await sf.flushDraft()).toBe(false);
		sf.clearForm();
		expect(spawn).not.toHaveBeenCalled();
		expect(updateDraft).not.toHaveBeenCalled();
		expect(discardDraft).not.toHaveBeenCalled();
	});

	it('refuses to schedule without scheduling', async () => {
		off('scheduling');
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'p';
		flushSync();
		expect(sf.canSchedule).toBe(false);
		await sf.scheduleLaunch(new Date(Date.now() + 3_600_000));
		expect(spawn).not.toHaveBeenCalled();
	});

	it('launches with no files and takes none in without uploads', async () => {
		off('uploads');
		spawn.mockResolvedValue({ command_id: 'c-1', session_id: null });
		const sf = open();
		sf.form.working_dir = '/w';
		sf.form.prompt = 'p';
		sf.att.add([new File(['png'], 'shot.png')]);
		sf.files = [new File(['x'], 'restored.txt')];
		flushSync();
		await spawnOnMachine(sf);
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][1]).toEqual([]);
	});

	it('refuses a follow-up launch that would drop a file its prompt names', async () => {
		off('uploads');
		const sf = open({ prefill: followupWithShot() });
		await vi.waitFor(() => expect(sf.files.map((f) => f.name)).toEqual(['shot.png']));
		expect(sf.droppedCarried()).toEqual(['shot.png']);
		await sf.submit();
		expect(spawn).not.toHaveBeenCalled();
		sf.form.prompt = sf.form.prompt.replace('[shot.png] ', '');
		expect(sf.droppedCarried()).toEqual([]);
	});
});

describe('SpawnForm without organising', () => {
	const organising = (on: boolean) =>
		setCapabilitiesForTest({ features: on ? ['organising'] : [], switchable: ['organising'] });
	afterEach(() => setCapabilitiesForTest(null));

	it('launches with no label ids and keeps the remembered labels', async () => {
		organising(false);
		drafts.set(LAST_SPAWN_LABELS, 'kept');
		spawn.mockResolvedValue({ command_id: 'c-1', session_id: null });
		const sf = open({ prefill: { machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'p', label_ids: 'l1' } });
		expect(sf.canLabel).toBe(false);
		expect(sf.labelIds).toEqual([]);
		expect(sf.buildSpawnBody()).not.toHaveProperty('label_ids');
		await spawnOnMachine(sf);
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(spawn.mock.calls[0][0]).not.toHaveProperty('label_ids');
		expect(drafts.get(LAST_SPAWN_LABELS)).toBe('kept');
	});

	it('saves a draft with no label ids', async () => {
		organising(false);
		spawn.mockResolvedValue({ command_id: 'draft-1', status: 'draft' });
		const sf = open({ prefill: { machine_id: 'm-uuid-1', working_dir: '/w', prompt: 'p', label_ids: 'l1' } });
		await saveDraft(sf);
		expect(spawn.mock.calls[0][0]).not.toHaveProperty('label_ids');
	});

	it('carries the labels with organising on', () => {
		organising(true);
		const sf = open({ prefill: { machine_id: 'm-uuid-1', working_dir: '/w', label_ids: 'l1' } });
		expect(sf.buildSpawnBody().label_ids).toEqual(['l1']);
	});
});
