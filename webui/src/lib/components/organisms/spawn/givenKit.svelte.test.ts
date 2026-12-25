// @vitest-environment happy-dom
import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Feature } from '@bindings/Feature';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SessionProfile } from '@bindings/SessionProfile';
import type { SpawnRequest } from '@bindings/SpawnRequest';
import { attachmentStore } from '#lib/attachmentStore.ts';
import { drafts, readSpawnSlot, SPAWN_SLOT, spawnSlotKey } from '#lib/drafts.ts';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';
import { followupPrefill } from '#lib/followup.ts';
import { draftEditPrefill, spawnRequestFromSlot } from '../../../../routes/sessions/sessions.logic';
import { poolValue } from './options';
import { SpawnForm, type SpawnFormOptions } from './spawnForm.svelte';

const profile = (over: Partial<SessionProfile>): SessionProfile => ({
	id: 'p-last',
	user_id: 'u1',
	name: 'Last used',
	harness: 'claude-code',
	account_id: 'a1',
	pool_id: null,
	no_account: false,
	model_alias: 'fable',
	effort: 'max',
	permission_mode: 'yolo',
	service_tier: null,
	context_items: [],
	auto_followup: null,
	auto_mode: null,
	sort_order: 0,
	created_at: '',
	updated_at: '',
	...over
});
const PROFILES = [
	profile({}),
	profile({ id: 'p-codex', name: 'Codex', harness: 'codex', account_id: 'a2', model_alias: 'gpt-5.6', effort: 'high' })
];
const ACCOUNTS = [
	{ id: 'a1', name: 'personal', providers: [{ id: 'pr1', provider: 'anthropic', models: [], model_aliases: null }] },
	{ id: 'a2', name: 'work', providers: [{ id: 'pr2', provider: 'openai', models: [], model_aliases: null }] },
	{ id: 'a3', name: 'router', providers: [{ id: 'pr3', provider: 'anthropic-compatible', models: [], model_aliases: null }] }
];

const POOLS = [{ id: 'pool-1', name: 'shared', members: [] }];
let poolsListed = $state(true);

vi.mock('#lib/queries/index.ts', () => {
	const q = <T>(data: T) => ({ data, isLoading: false, isError: false });
	return {
		useMachineResources: () => q([{ machine_id: 'm1', name: 'box' }, { machine_id: 'm2', name: 'other' }]),
		useDispatchers: () => q([]),
		useRecentDirs: () => q([]),
		useAccounts: () => q(ACCOUNTS),
		useAccountPools: () => ({
			get data() {
				return poolsListed ? POOLS : undefined;
			}
		}),
		useLabels: () => q({ labels: [] }),
		useProfiles: (enabled: () => boolean) => ({
			get data() {
				return enabled() ? PROFILES : undefined;
			}
		}),
		useProfileActions: () => ({ create: vi.fn(), update: vi.fn(), remove: vi.fn() }),
		useAllAccountsUsage: () => q([]),
		useSessionActions: () => ({ spawn: vi.fn(), updateDraft: vi.fn(), discardDraft: vi.fn() }),
		endpoints: { machineDirs: async () => [], sessions: async () => ({ sessions: [] }) }
	};
});
vi.mock('#lib/settings.svelte.ts', () => ({
	settings: {
		state: { display: { archiveShortcut: true } },
		lastDirFor: () => null,
		lastEntryFor: () => ({ profile_id: 'p-last', adapter_id: 'claude-code', model_claude: 'opus', account: 'personal' }),
		recallSpawn: () => null,
		rememberSpawn: () => {}
	}
}));
vi.mock('#lib/ws.svelte.ts', () => ({ ws: { sessions: [] } }));

const SLOT = spawnSlotKey('m1', '/w');
let stop: (() => void) | undefined;

function open(opts: Partial<SpawnFormOptions> = {}): SpawnForm {
	let sf!: SpawnForm;
	stop = $effect.root(() => {
		sf = new SpawnForm({ onclose: () => {}, onspawned: () => {}, autosaveDelay: () => 10_000, ...opts });
	});
	flushSync();
	return sf;
}
function close() {
	stop?.();
	stop = undefined;
}

beforeEach(async () => {
	localStorage.clear();
	await attachmentStore.clearAll();
});
afterEach(() => {
	close();
	setCapabilitiesForTest(null);
	poolsListed = true;
});

const stored = (over: Partial<SpawnRequest>): SpawnRequest => ({
	machine_id: 'm1',
	working_dir: '/w',
	adapter_id: 'claude-code',
	name: 'nightly',
	prompt: 'go',
	prompt_name: null,
	permission_mode: 'ask',
	effort: 'low',
	service_tier: null,
	model: 'opus',
	env: {},
	account: 'personal',
	provider: 'anthropic',
	no_account: false,
	auto_account: false,
	pool: null,
	save_draft: false,
	auto_archive: false,
	label_ids: ['l1'],
	context: { items: [], auto: false },
	profile_id: null,
	relation: null,
	parent_session_id: null,
	...over
});
const draftOf = (request: SpawnRequest): SessionListItem =>
	({ id: 'd1', machine_id: 'm1', working_dir: '/w', labels: [], metadata: { draft: request } }) as unknown as SessionListItem;

const nobody = { account: null, provider: null };
const KINDS: [string, Partial<SpawnRequest>][] = [
	['its own account', {}],
	['a codex kit with its tier', { adapter_id: 'codex', account: 'work', provider: 'openai', model: 'gpt-5.5', effort: 'medium', service_tier: 'fast' }],
	['a pool', { ...nobody, pool: 'shared' }],
	['no account', { ...nobody, no_account: true }],
	['the account left to the server', { ...nobody, auto_account: true }],
	['nothing chosen', { ...nobody, auto_account: true, permission_mode: null, effort: null, model: null }],
	['a compatible endpoint', { account: 'router', provider: 'anthropic-compatible', model: 'glm-9' }],
	['an account this page does not list', { account: 'gone' }],
	['context picks', { context: { items: ['facts', 'review'], auto: true } }],
	['a profile it keeps to', { adapter_id: 'codex', account: 'work', provider: 'openai', model: 'gpt-5.6', effort: 'high', permission_mode: 'yolo', profile_id: 'p-codex' }],
	['a profile it departs from', { profile_id: 'p-last', model: 'sonnet' }],
	['a follow-up', { relation: 'followup', parent_session_id: 's0', archive_source: true }],
	['a follow-up that leaves its source open', { relation: 'followup', parent_session_id: 's0' }]
];

describe('a draft opened again', () => {
	it.each(KINDS)('stores the same request: %s', (_name, over) => {
		const request = stored(over);
		const { env_keys, attachment_names, ...body } = open({ prefill: draftEditPrefill(draftOf(request)) }).draftBody();
		expect(body).toEqual(request);
		expect([env_keys, attachment_names]).toEqual([[], []]);
	});

	it('keeps its kit on another machine and in another folder', () => {
		const sf = open({ prefill: draftEditPrefill(draftOf(stored({}))) });
		sf.form.machine_id = 'm2';
		sf.form.working_dir = '/elsewhere';
		flushSync();
		expect(sf.draftBody()).toMatchObject({ model: 'opus', effort: 'low', permission_mode: 'ask', name: 'nightly' });
	});

	it('takes the profile picked on it, and a change made for this run', () => {
		const sf = open({ prefill: draftEditPrefill(draftOf(stored({}))) });
		expect(sf.selectedProfileId).toBeNull();
		if (!sf.oneOff) throw new Error('the kit is not on the card');
		sf.oneOff = { ...sf.oneOff, effort: 'high' };
		flushSync();
		expect(sf.draftBody()).toMatchObject({ model: 'opus', effort: 'high' });
		sf.oneOff = null;
		sf.selectedProfileId = 'p-codex';
		flushSync();
		expect(sf.draftBody()).toMatchObject({ adapter_id: 'codex', model: 'gpt-5.6', profile_id: 'p-codex' });
	});

	it('is on the card, and gives way to a picked profile, without account sharing', () => {
		const features: Feature[] = ['machine_spawn', 'drafts', 'profiles'];
		setCapabilitiesForTest({ features, switchable: [...features, 'account_sharing'] });
		poolsListed = false;
		const sf = open({ prefill: draftEditPrefill(draftOf(stored({}))) });
		expect(sf.oneOff).toMatchObject({ model_alias: 'opus', effort: 'low' });
		sf.oneOff = null;
		sf.selectedProfileId = 'p-codex';
		flushSync();
		expect(sf.draftBody()).toMatchObject({ adapter_id: 'codex', account: 'work', model: 'gpt-5.6', profile_id: 'p-codex' });
	});

	it('gives way to a profile picked while the lists load, also once they are here', () => {
		poolsListed = false;
		const sf = open({ prefill: draftEditPrefill(draftOf(stored({}))) });
		expect(sf.draftBody()).toMatchObject({ adapter_id: 'claude-code', model: 'opus' });
		sf.selectedProfileId = 'p-codex';
		flushSync();
		const picked = { adapter_id: 'codex', account: 'work', model: 'gpt-5.6', profile_id: 'p-codex' };
		expect(sf.draftBody()).toMatchObject(picked);
		poolsListed = true;
		flushSync();
		expect(sf.selectedProfileId).toBe('p-codex');
		expect(sf.draftBody()).toMatchObject(picked);
	});

	it('survives closing and reopening the form', () => {
		const request = stored({ ...nobody, pool: 'shared', relation: 'followup', parent_session_id: 's0' });
		open({ prefill: draftEditPrefill(draftOf(request)) });
		close();
		const again = open();
		expect(again.draftId).toBe('d1');
		const { env_keys: _e, attachment_names: _a, ...body } = again.draftBody();
		expect(body).toEqual(request);
	});
});

describe('an unfinished form', () => {
	it('saves as a draft with the kit it showed, the form being closed', () => {
		const sf = open({ prefill: { machine_id: 'm1', working_dir: '/w', prompt: 'go' } });
		sf.selectedProfileId = 'p-codex';
		flushSync();
		close();
		const slot = readSpawnSlot(SLOT);
		expect(slot && spawnRequestFromSlot(slot)).toMatchObject({ adapter_id: 'codex', account: 'work', profile_id: 'p-codex', prompt: 'go' });
		expect(open().selectedProfileId).toBe('p-codex');
	});

	it('written before the slot held a request names its pool as a pool', () => {
		expect(
			spawnRequestFromSlot({ machine_id: 'm1', working_dir: '/w', prompt: 'go', account: poolValue('shared') })
		).toMatchObject({ account: null, pool: 'shared', auto_account: false });
	});

	it('keeps no env value in the slot', () => {
		const sf = open({ prefill: { machine_id: 'm1', working_dir: '/w', prompt: 'go' } });
		sf.envRows = [{ key: 'TOKEN', value: 'hunter2' }];
		flushSync();
		close();
		expect(drafts.get(SLOT)).not.toContain('hunter2');
		expect(drafts.get(SPAWN_SLOT)).toBe(SLOT);
	});
});

describe('a follow-up form', () => {
	it('opens as its source ran', () => {
		const source = {
			id: 's0',
			machine_id: 'm1',
			working_dir: '/w',
			adapter_id: 'codex',
			account_name: 'work',
			model: 'gpt-5.5',
			effort: 'medium',
			permission_mode: 'auto',
			labels: []
		} as unknown as SessionListItem;
		expect(open({ prefill: followupPrefill(source, 'brief') }).buildSpawnBody()).toMatchObject({
			adapter_id: 'codex',
			account: 'work',
			model: 'gpt-5.5',
			effort: 'medium',
			permission_mode: 'auto',
			profile_id: null,
			parent_session_id: 's0'
		});
	});
});

describe('without the profiles feature', () => {
	it('every knob of the form is still reachable', () => {
		const features: Feature[] = ['machine_spawn', 'drafts'];
		setCapabilitiesForTest({ features, switchable: [...features, 'profiles'] });
		const sf = open({ prefill: { machine_id: 'm1', working_dir: '/w', prompt: 'go' } });
		sf.formKit.harness = 'codex';
		sf.formKit.account_id = 'a2';
		sf.formKit.model_alias = 'gpt-5.6';
		sf.formKit.effort = 'high';
		sf.formKit.service_tier = 'fast';
		sf.formKit.permission_mode = 'auto';
		flushSync();
		expect(sf.formKit.model_alias).toBe('gpt-5.6');
		expect(sf.buildSpawnBody()).toMatchObject({
			adapter_id: 'codex',
			account: 'work',
			model: 'gpt-5.6',
			effort: 'high',
			service_tier: 'fast',
			permission_mode: 'auto'
		});
	});
});
