import { describe, expect, it } from 'vitest';
import type { SessionProfile } from '@bindings/SessionProfile';
import type { AccountPoolView } from '@bindings/AccountPoolView';
import type { OAuthAccount } from '#lib/queries/index.ts';
import {
	accountPick,
	applySpec,
	initialProfile,
	modelField,
	specChain,
	specChanges,
	specFromForm,
	specOf,
	uniqueProfileName,
	moveProfile,
	moveProfileOnto,
	profileNameTaken,
	sortProfiles,
	type ProfileSpecForm
} from './profiles';

const account = (over: Partial<Record<keyof OAuthAccount, unknown>>) =>
	({
		id: 'a1',
		name: 'personal',
		emoji: '🐼',
		providers: [{ provider: 'anthropic' }],
		...over
	}) as unknown as OAuthAccount;

const accounts = [
	account({}),
	account({
		id: 'a2',
		name: 'compat',
		emoji: null,
		providers: [{ provider: 'anthropic-compatible' }]
	}),
	account({ id: 'a3', name: 'oai', emoji: '🦊', providers: [{ provider: 'openai' }] })
];

const pools = [{ id: 'pool1', name: 'shared', members: [] }] as unknown as AccountPoolView[];

const form = {
	adapter_id: 'claude-code',
	account: 'personal',
	account_provider: 'anthropic',
	model_claude: 'fable',
	model_codex: 'gpt-5.6',
	model_account: 'llama',
	effort_claude: 'medium',
	effort_codex: 'high',
	permission_mode: 'yolo' as const,
	service_tier: ''
};

const profile = (over: Partial<SessionProfile> = {}): SessionProfile => ({
	id: 'p1',
	user_id: 'u1',
	name: 'Orchestrator',
	sort_order: 0,
	harness: 'claude-code',
	account_id: 'a1',
	pool_id: null,
	no_account: false,
	model_alias: 'fable',
	effort: 'medium',
	permission_mode: 'yolo',
	service_tier: null,
	context_items: [],
	auto_followup: null,
	auto_mode: null,
	created_at: '',
	updated_at: '',
	...over
});

const labels = {
	auto: 'Auto',
	noAccount: 'none',
	defaultModel: 'default model',
	defaultEffort: 'default',
	defaultMode: 'Default'
};

describe('modelField', () => {
	it('picks the per-harness family, or the account list for a compatible endpoint', () => {
		expect(modelField('claude-code', accounts[0])).toBe('model_claude');
		expect(modelField('codex', undefined)).toBe('model_codex');
		expect(modelField('claude-code', accounts[1])).toBe('model_account');
	});
});

describe('specFromForm / applySpec', () => {
	it('round-trips the knobs through the form', () => {
		const spec = specFromForm(form, accounts);
		expect(spec).toEqual({
			harness: 'claude-code',
			account_id: 'a1',
			pool_id: null,
			no_account: false,
			model_alias: 'fable',
			effort: 'medium',
			permission_mode: 'yolo',
			service_tier: null
		});
		expect(applySpec({ ...form, account: '', model_claude: '' }, spec, accounts)).toMatchObject({
			adapter_id: 'claude-code',
			account: 'personal',
			account_provider: 'anthropic',
			model_claude: 'fable',
			effort_claude: 'medium',
			permission_mode: 'yolo'
		});
	});

	it('writes codex knobs to the codex fields and clears a missing account', () => {
		const spec: ProfileSpecForm = {
			harness: 'codex',
			account_id: 'gone',
			pool_id: null,
			no_account: false,
			model_alias: null,
			effort: 'xhigh',
			permission_mode: null,
			service_tier: null
		};
		const out = applySpec(form, spec, accounts);
		expect(out.adapter_id).toBe('codex');
		expect(out.account).toBe('');
		expect(out.account_provider).toBe('');
		expect(out.model_codex).toBe('');
		expect(out.effort_codex).toBe('xhigh');
		expect(out.effort_claude).toBe('medium');
		expect(out.permission_mode).toBe('');
	});

	it('carries a pool pick and the no-account sentinel through the form', () => {
		const pooled = specFromForm({ ...form, account: '\x00pool:shared' }, accounts, pools);
		expect(pooled).toMatchObject({ account_id: null, pool_id: 'pool1', no_account: false });
		expect(accountPick(pooled, accounts, pools)).toBe('\x00pool:shared');
		expect(applySpec(form, pooled, accounts, pools).account).toBe('\x00pool:shared');
		expect(applySpec(form, pooled, accounts, []).account).toBe('');

		const unbound = specFromForm({ ...form, account: '\x00no-account' }, accounts, pools);
		expect(unbound).toMatchObject({ account_id: null, pool_id: null, no_account: true });
		expect(applySpec(form, unbound, accounts, pools)).toMatchObject({
			account: '\x00no-account',
			account_provider: ''
		});
	});

	it('treats blank strings as unset', () => {
		expect(
			specFromForm(
				{ ...form, model_claude: ' ', effort_claude: '', permission_mode: '' },
				accounts
			)
		).toMatchObject({ model_alias: null, effort: null, permission_mode: null });
		expect(specOf(profile({ model_alias: '', effort: null })).model_alias).toBeNull();
		expect(specOf(profile({ context_items: ['c1'] })).context_items).toEqual(['c1']);
	});
});

describe('specChanges / specChain', () => {
	it('counts differing knobs', () => {
		const a = specOf(profile());
		expect(specChanges(a, a)).toBe(0);
		expect(specChanges(a, { ...a, effort: 'high', permission_mode: null })).toBe(2);
		expect(specChanges({ ...a, context_items: ['x', 'y'] }, { ...a, context_items: ['y', 'x'] })).toBe(0);
		expect(specChanges({ ...a, context_items: ['x'] }, { ...a, context_items: [] })).toBe(1);
		expect(specChanges({ ...a, context_items: undefined }, { ...a, context_items: [] })).toBe(0);
	});

	it('counts the auto follow-up override as one knob', () => {
		const a = specOf(profile());
		expect(a.auto_followup).toBeNull();
		const on = { enabled: true, threshold: { unit: 'percent' as const, value: 70 } };
		const b = specOf(profile({ auto_followup: on }));
		expect(b.auto_followup).toEqual(on);
		expect(specChanges(a, b)).toBe(1);
		expect(specChanges(b, { ...b, auto_followup: { enabled: true, threshold: { unit: 'percent', value: 70 } } })).toBe(0);
		expect(specOf(profile({ auto_followup: { enabled: null, threshold: null } })).auto_followup).toBeNull();
	});

	it('renders the summary line', () => {
		expect(specChain(specOf(profile()), accounts, pools, labels, (_h, alias) => `${alias}!`)).toBe(
			'Claude Code · 🐼 personal · fable! · medium · Yolo'
		);
		expect(
			specChain(
				{
					harness: 'codex',
					account_id: null,
					pool_id: null,
					no_account: false,
					model_alias: null,
					effort: null,
					permission_mode: null,
					service_tier: null
				},
				accounts,
				pools,
				labels
			)
		).toBe('Codex · Auto · default model · default · Default');
		expect(
			specChain(specOf(profile({ account_id: null, pool_id: 'pool1' })), accounts, pools, labels)
		).toContain('· shared ·');
		expect(
			specChain(specOf(profile({ account_id: null, no_account: true })), accounts, pools, labels)
		).toContain('· none ·');
	});
});

describe('uniqueProfileName / initialProfile', () => {
	it('suffixes taken names case-insensitively', () => {
		expect(uniqueProfileName('Default', [])).toBe('Default');
		expect(uniqueProfileName('Default', ['default', 'Default 2'])).toBe('Default 3');
	});

	it('opens on the last-used profile when it still exists', () => {
		const list = [profile({ id: 'p1' }), profile({ id: 'p2' })];
		expect(initialProfile(list, 'p2')?.id).toBe('p2');
		expect(initialProfile(list, 'zz')?.id).toBe('p1');
		expect(initialProfile([], 'p1')).toBeNull();
	});
});

describe('sortProfiles / profileNameTaken', () => {
	it('orders A–Z by name, ignoring case and stored order, with numbers compared numerically', () => {
		const list = [
			profile({ id: 'a', name: 'orchestrator', sort_order: 0 }),
			profile({ id: 'b', name: 'Profile 10', sort_order: 1 }),
			profile({ id: 'c', name: 'Codex quick', sort_order: 2 }),
			profile({ id: 'd', name: 'Profile 2', sort_order: 3 }),
			profile({ id: 'e', name: 'Ébauche', sort_order: 4 })
		];
		expect(sortProfiles(list).map((p) => p.name)).toEqual([
			'Codex quick',
			'Ébauche',
			'orchestrator',
			'Profile 2',
			'Profile 10'
		]);
		expect(list[0].id).toBe('a');
	});

	it('breaks name ties by id so the order is stable', () => {
		const list = [profile({ id: 'z', name: 'Same' }), profile({ id: 'y', name: 'same' })];
		expect(sortProfiles(list).map((p) => p.id)).toEqual(['y', 'z']);
	});

	it('falls back to the alphabetical first when the last-used profile is gone', () => {
		const list = [profile({ id: 'p1', name: 'Zed' }), profile({ id: 'p2', name: 'Alpha' })];
		expect(initialProfile(sortProfiles(list), 'deleted')?.id).toBe('p2');
	});

	it('flags a name another profile already uses, trimmed and in any case', () => {
		const list = [profile({ id: 'p1', name: 'Orchestrator' }), profile({ id: 'p2', name: 'Codex' })];
		expect(profileNameTaken('  orchestrator ', list)).toBe(true);
		expect(profileNameTaken('Orchestrator', list, 'p1')).toBe(false);
		expect(profileNameTaken('Codex', list, 'p1')).toBe(true);
		expect(profileNameTaken('Fresh', list)).toBe(false);
	});
});

describe('reordering helpers', () => {
	const rows = [{ id: 'a' }, { id: 'b' }, { id: 'c' }];

	it('moves a row to an index and clamps at the ends', () => {
		expect(moveProfile(rows, 'c', 0).map((r) => r.id)).toEqual(['c', 'a', 'b']);
		expect(moveProfile(rows, 'a', 2).map((r) => r.id)).toEqual(['b', 'c', 'a']);
		expect(moveProfile(rows, 'a', -5).map((r) => r.id)).toEqual(['a', 'b', 'c']);
		expect(moveProfile(rows, 'c', 99).map((r) => r.id)).toEqual(['a', 'b', 'c']);
	});

	it('leaves the list alone for an unknown id and never mutates the input', () => {
		expect(moveProfile(rows, 'zz', 0).map((r) => r.id)).toEqual(['a', 'b', 'c']);
		moveProfile(rows, 'a', 2);
		expect(rows.map((r) => r.id)).toEqual(['a', 'b', 'c']);
	});

	it('drops a row onto a target in both directions', () => {
		expect(moveProfileOnto(rows, 'a', 'c').map((r) => r.id)).toEqual(['b', 'c', 'a']);
		expect(moveProfileOnto(rows, 'c', 'a').map((r) => r.id)).toEqual(['c', 'a', 'b']);
		expect(moveProfileOnto(rows, 'b', 'b').map((r) => r.id)).toEqual(['a', 'b', 'c']);
		expect(moveProfileOnto(rows, 'b', 'zz').map((r) => r.id)).toEqual(['a', 'b', 'c']);
	});

});
