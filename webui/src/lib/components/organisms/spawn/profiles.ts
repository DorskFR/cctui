import type { SessionProfile } from '@bindings/SessionProfile';
import type { AccountPoolView } from '@bindings/AccountPoolView';
import type { AutoFollowupOverride } from '@bindings/AutoFollowupOverride';
import type { AutoModeRules } from '@bindings/AutoModeRules';
import { clampOverride, isInherit, sameOverride } from '#lib/autoFollowup.ts';
import type { AccountUsageEntry, OAuthAccount } from '#lib/queries/index.ts';
import { capsOf, headlinePct } from '#lib/stats/accounts.ts';
import {
	adapterLabel,
	isCompatibleProvider,
	NO_ACCOUNT,
	poolName,
	poolValue,
	providerForAdapter
} from './options';
import type { Form } from './types';

/** The knobs a profile carries. The account pick is at most one of
 *  `account_id` / `pool_id` / `no_account`; none = Auto. `null` model /
 *  effort / permission mode = the harness or account default. */
export interface ProfileSpecForm {
	harness: string;
	account_id: string | null;
	pool_id: string | null;
	no_account: boolean;
	model_alias: string | null;
	effort: string | null;
	permission_mode: string | null;
	service_tier: string | null;
	/** Pinned context item ids. */
	context_items?: string[];
	/** Null inherits the user's setting. */
	auto_followup?: AutoFollowupOverride | null;
	/** Claude Code's auto mode rules; empty leaves the account's. Always sent,
	 *  as the server keeps the stored ones when they are absent. */
	auto_mode?: AutoModeRules;
}

export const SPEC_FIELDS = [
	'harness',
	'account_id',
	'pool_id',
	'no_account',
	'model_alias',
	'effort',
	'permission_mode',
	'service_tier'
] as const;

/** The form fields a kit fills. */
export const KIT_FORM_FIELDS = [
	'adapter_id',
	'account',
	'account_provider',
	'model_claude',
	'model_codex',
	'model_account',
	'effort_claude',
	'effort_codex',
	'permission_mode',
	'service_tier'
] as const;

export type SpecForm = Pick<Form, (typeof KIT_FORM_FIELDS)[number]>;

export const kitOfForm = (form: SpecForm): SpecForm =>
	Object.fromEntries(KIT_FORM_FIELDS.map((f) => [f, form[f]])) as unknown as SpecForm;

const blank = (v: string | null | undefined): string | null => (v?.trim() ? v.trim() : null);

/** An unsaved kit: the harness default, everything else left to the server. */
export const EMPTY_SPEC: ProfileSpecForm = {
	harness: 'claude-code',
	account_id: null,
	pool_id: null,
	no_account: false,
	model_alias: null,
	effort: null,
	permission_mode: null,
	service_tier: null
};

export function specOf(p: SessionProfile): ProfileSpecForm {
	return {
		harness: p.harness,
		account_id: p.account_id,
		pool_id: p.pool_id,
		no_account: p.no_account,
		model_alias: blank(p.model_alias),
		effort: blank(p.effort),
		permission_mode: blank(p.permission_mode),
		service_tier: blank(p.service_tier),
		context_items: [...(p.context_items ?? [])],
		auto_followup: isInherit(p.auto_followup) ? null : clampOverride(p.auto_followup),
		auto_mode: p.auto_mode ?? {}
	};
}

/** Which form model field the harness reads: the account's own model list for
 *  a compatible endpoint, else the harness's native families. */
export function modelField(
	harness: string,
	account: OAuthAccount | undefined
): 'model_account' | 'model_codex' | 'model_claude' {
	const provider = providerForAdapter(account, harness);
	if (provider && isCompatibleProvider(provider.provider)) return 'model_account';
	return harness === 'codex' ? 'model_codex' : 'model_claude';
}

export const accountByName = (accounts: readonly OAuthAccount[], name: string) =>
	name ? accounts.find((a) => a.name === name) : undefined;
export const accountById = (accounts: readonly OAuthAccount[], id: string | null) =>
	id ? accounts.find((a) => a.id === id) : undefined;
const poolById = (pools: readonly AccountPoolView[], id: string | null) =>
	id ? pools.find((p) => p.id === id) : undefined;

/** The form's account picker value for a spec: '' Auto, the no-account
 *  sentinel, a pool value, or the account name. A pool or account that no
 *  longer exists falls back to Auto. */
export function accountPick(
	spec: ProfileSpecForm,
	accounts: readonly OAuthAccount[],
	pools: readonly AccountPoolView[]
): string {
	if (spec.no_account) return NO_ACCOUNT;
	const pool = poolById(pools, spec.pool_id);
	if (pool) return poolValue(pool.name);
	return accountById(accounts, spec.account_id)?.name ?? '';
}

/** How full an account is for `harness`, as the header would say it. */
export function accountUsedPct(
	rows: readonly AccountUsageEntry[],
	accounts: readonly OAuthAccount[],
	accountId: string,
	harness: string
): number | null {
	const provider = providerForAdapter(accountById(accounts, accountId), harness);
	const row = rows.find((r) => r.account_id === provider?.id);
	return row ? headlinePct(row.windows, capsOf(accounts), row.account_id) : null;
}

/** Read the profile knobs out of a form (the seed for the first profile). */
export function specFromForm(
	form: SpecForm,
	accounts: readonly OAuthAccount[],
	pools: readonly AccountPoolView[] = []
): ProfileSpecForm {
	const harness = form.adapter_id || 'claude-code';
	const pool = poolName(form.account);
	const account = pool === undefined ? accountByName(accounts, form.account) : undefined;
	return {
		harness,
		account_id: account?.id ?? null,
		pool_id: pool === undefined ? null : (pools.find((p) => p.name === pool)?.id ?? null),
		no_account: form.account === NO_ACCOUNT,
		model_alias: blank(form[modelField(harness, account)]),
		effort: blank(harness === 'codex' ? form.effort_codex : form.effort_claude),
		permission_mode: blank(form.permission_mode),
		service_tier: harness === 'codex' ? blank(form.service_tier) : null
	};
}

/** The form with the profile knobs written over it; the rest (prompt, where,
 *  labels, env…) stays the caller's. */
export function applySpec<T extends SpecForm>(
	form: T,
	spec: ProfileSpecForm,
	accounts: readonly OAuthAccount[],
	pools: readonly AccountPoolView[] = []
): T {
	const account = accountById(accounts, spec.account_id);
	const out: T = {
		...form,
		adapter_id: spec.harness,
		account: accountPick(spec, accounts, pools),
		account_provider: providerForAdapter(account, spec.harness)?.provider ?? '',
		permission_mode: (spec.permission_mode ?? '') as T['permission_mode'],
		service_tier: (spec.service_tier ?? '') as T['service_tier']
	};
	out[modelField(spec.harness, account)] = spec.model_alias ?? '';
	if (spec.harness === 'codex') out.effort_codex = spec.effort ?? '';
	else out.effort_claude = spec.effort ?? '';
	return out;
}

const ACCOUNT_KNOBS: readonly PropertyKey[] = ['account_id', 'pool_id', 'no_account'];

/** The form's kit fields with one knob turned. An account the lists do not
 *  know stays as it is until the account itself is picked anew. */
export function turnKnob(
	form: SpecForm,
	knob: PropertyKey,
	value: unknown,
	accounts: readonly OAuthAccount[],
	pools: readonly AccountPoolView[]
): SpecForm {
	const spec = { ...specFromForm(form, accounts, pools), [knob]: value };
	const turned = applySpec(kitOfForm(form), spec, accounts, pools);
	return ACCOUNT_KNOBS.includes(knob) ? turned : { ...turned, account: form.account };
}

/** Whether two specs launch with the same knobs, whatever else they carry. */
export const sameKnobs = (a: ProfileSpecForm, b: ProfileSpecForm): boolean =>
	SPEC_FIELDS.every((f) => (a[f] ?? null) === (b[f] ?? null));

/** How many knobs differ between two specs (the adjust panel's "N changes"). */
const rulesKey = (r: AutoModeRules | undefined): string =>
	JSON.stringify([r?.environment, r?.allow, r?.soft_deny, r?.hard_deny, r?.classifyAllShell]);

export function specChanges(a: ProfileSpecForm, b: ProfileSpecForm): number {
	const pinsA = new Set(a.context_items ?? []);
	const pinsB = new Set(b.context_items ?? []);
	const pinsDiffer = pinsA.size !== pinsB.size || [...pinsA].some((id) => !pinsB.has(id));
	const followupDiffers = !sameOverride(a.auto_followup, b.auto_followup);
	return (
		SPEC_FIELDS.filter((f) => (a[f] ?? null) !== (b[f] ?? null)).length +
		(pinsDiffer ? 1 : 0) +
		(followupDiffers ? 1 : 0) +
		(rulesKey(a.auto_mode) === rulesKey(b.auto_mode) ? 0 : 1)
	);
}

export function sameSpec(a: ProfileSpecForm, b: ProfileSpecForm): boolean {
	return specChanges(a, b) === 0;
}

/** The one-line summary under a profile name:
 *  "Claude Code · 🐼 personal · Fable · medium · Yolo". */
export function specChain(
	spec: ProfileSpecForm,
	accounts: readonly OAuthAccount[],
	pools: readonly AccountPoolView[],
	labels: {
		auto: string;
		noAccount: string;
		defaultModel: string;
		defaultEffort: string;
		defaultMode: string;
	},
	modelLabel: (harness: string, alias: string) => string = (_h, alias) => alias
): string {
	const account = accountById(accounts, spec.account_id);
	const pool = poolById(pools, spec.pool_id);
	const accountText = spec.no_account
		? labels.noAccount
		: pool
			? pool.name
			: account
				? `${account.emoji ? `${account.emoji} ` : ''}${account.name}`
				: labels.auto;
	const mode = spec.permission_mode
		? spec.permission_mode[0].toUpperCase() + spec.permission_mode.slice(1)
		: labels.defaultMode;
	return [
		adapterLabel(spec.harness),
		accountText,
		spec.model_alias ? modelLabel(spec.harness, spec.model_alias) : labels.defaultModel,
		spec.effort ?? labels.defaultEffort,
		mode
	].join(' · ');
}

/** Profiles A–Z by name: case-insensitive, digits compared as numbers. */
export function sortProfiles<T extends { id: string; name: string }>(list: readonly T[]): T[] {
	return [...list].sort(
		(a, b) =>
			a.name.localeCompare(b.name, undefined, { sensitivity: 'base', numeric: true }) ||
			a.id.localeCompare(b.id)
	);
}

/** Whether `name` (trimmed, any case) is used by a profile other than `exceptId`. */
export function profileNameTaken(
	name: string,
	profiles: readonly { id: string; name: string }[],
	exceptId: string | null = null
): boolean {
	const want = name.trim().toLowerCase();
	return profiles.some((p) => p.id !== exceptId && p.name.trim().toLowerCase() === want);
}

/** Which profile the panel opens on: the machine's last-used one when it
 *  still exists, else the first. */
export function initialProfile(
	profiles: readonly SessionProfile[],
	lastUsedId: string | null
): SessionProfile | null {
	return profiles.find((p) => p.id === lastUsedId) ?? profiles[0] ?? null;
}
