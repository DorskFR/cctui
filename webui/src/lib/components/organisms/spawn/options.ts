// Shared spawn-form option lists, used by the machine + dispatch field groups for their model/effort
// selectors and permission-mode picker.
import type { PermissionMode } from '@bindings/PermissionMode';
import type { AccountPoolView } from '@bindings/AccountPoolView';
import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';
import type { SelectOption } from '@dorsk/tsumikit';
import type { ModelOption } from '#lib/harnessModels.ts';
import {
	harnessForAdapter,
	harnessForProvider,
	harnessLabel,
	harnessPermissionModes,
	harnessesForProviders,
	pickableHarnesses
} from '#lib/harnesses.ts';
import { HARNESSES, providerInfo } from '#lib/domainTables.ts';
import { m } from '#lib/paraglide/messages.js';

export const modes: { v: PermissionMode; label: string; hint: string }[] = [
	{
		v: 'ask',
		get label() {
			return m.spawn_mode_ask_label();
		},
		get hint() {
			return m.spawn_mode_ask_hint();
		}
	},
	{
		v: 'auto',
		get label() {
			return m.spawn_mode_auto_label();
		},
		get hint() {
			return autoHint(null);
		}
	},
	{
		v: 'yolo',
		get label() {
			return m.spawn_mode_yolo_label();
		},
		get hint() {
			return m.spawn_mode_yolo_hint();
		}
	},
	{
		v: 'whip',
		get label() {
			return m.spawn_mode_whip_label();
		},
		get hint() {
			return m.spawn_mode_whip_hint();
		}
	}
];

/** `auto` launches a different posture per harness; the hint follows what
 *  the daemon actually starts, so it must not promise a sandbox claude lacks. */
export function autoHint(harness: string | null | undefined): string {
	switch (harness) {
		case 'claude-code':
			return m.l6_mode_auto_hint_claude();
		case 'codex':
			return m.l6_mode_auto_hint_codex();
		case 'opencode':
			return m.l6_mode_auto_hint_opencode();
		case 'goose':
			return m.l6_mode_auto_hint_goose();
		case 'gemini':
		case 'qwen':
		case 'antigravity':
			return m.l6_mode_auto_hint_acp();
		default:
			return m.l6_mode_auto_hint_any();
	}
}

/** The permission-mode cards a harness can express, in picker order. */
export const modesFor = (harness: string | null | undefined): typeof modes => {
	const allowed = harnessPermissionModes(harness);
	return modes
		.filter((md) => allowed.includes(md.v))
		.map((md) => (md.v === 'auto' ? { v: md.v, label: md.label, hint: autoHint(harness) } : md));
};

export { declaredModelOptions, withDeclaredModels } from '#lib/harnessModels.ts';

// Annotate native-family options with the per-account alias target
// so the picker reads e.g. "Opus (claude-opus-4-8[1m])" instead of a bare
// "Opus" — making it obvious which concrete model the family resolves to (and
// that the alias is in effect) for the selected account. A no-op when the
// account has no matching alias for that family.
export const withAliasTargets = (
	models: ModelOption[],
	aliases: Record<string, string> | null | undefined
): ModelOption[] =>
	models.map((m) => {
		const target = m.v ? aliases?.[m.v]?.trim() : undefined;
		return target ? { ...m, label: `${m.label} (${target})` } : m;
	});

// The harness a provider credential runs: the first harness-table row of the
// provider's family. Mirrors the server's `Family::from_provider` +
// `Family::from_adapter`: a fireworks key offered under Claude Code is refused
// at spawn with "has no anthropic provider".
export const adapterForProvider = (provider: string): Adapter =>
	harnessForProvider(provider) ?? HARNESSES[0].id;

export type Adapter = string;
// The harness cards in table order: every harness that runs by default.
export const allAdapters: Adapter[] = pickableHarnesses().map((h) => h.id);

// Provider-family union of an account identity: the harnesses its
// credentials can run, in stable order. An account holding anthropic+openai
// providers offers both; a single-provider account offers one.
export const accountAdapters = (a: OAuthAccount): Adapter[] =>
	harnessesForProviders(a.providers.map((p) => p.provider));

// The provider credential backing a harness on this account, if any: the one
// in the harness's family.
export const providerForAdapter = (
	a: OAuthAccount | undefined,
	adapter: string
): AccountProvider | undefined => {
	const family = harnessForAdapter(adapter)?.family;
	return family ? a?.providers.find((p) => providerInfo(p.provider)?.family === family) : undefined;
};

// The harness in effect: the user's pick when no account is chosen or the
// account offers it, else the first harness the account can run.
export const effectiveAdapterFor = (a: OAuthAccount | undefined, adapterId: string): string => {
	if (!a) return adapterId;
	const allowed = accountAdapters(a);
	return allowed.includes(adapterId) ? adapterId : (allowed[0] ?? adapterId);
};

// Whether the account can back this harness (has a provider in its family): a
// named account that can't back the picked harness blocks the spawn with an
// explicit error instead of quietly submitting the account's own family. No
// account = always valid (Default/no-account runs any harness).
export const accountBacksAdapter = (a: OAuthAccount | undefined, adapter: string): boolean =>
	!a || accountAdapters(a).includes(adapter);

// Sentinel account value for an explicit unbound "no account" spawn:
// distinct from '' (Auto — let the server bind the single matching account) and
// from a named account. Kept out of the account-name space so it can never
// collide with a real account name.
export const NO_ACCOUNT = '\x00no-account';

// Sentinel prefix for "bind inside this pool". Like NO_ACCOUNT it lives outside
// the account-name space, so one <Select> can offer accounts and pools without
// a pool name ever colliding with an account of the same name — they are
// different kinds of thing and the value says which.
export const POOL_PREFIX = '\x00pool:';

export const poolValue = (name: string): string => `${POOL_PREFIX}${name}`;

/** The pool name behind a picker value, or undefined when it names an account
 *  (or Auto / no-account). */
export const poolName = (value: string): string | undefined =>
	value.startsWith(POOL_PREFIX) ? value.slice(POOL_PREFIX.length) : undefined;

/** Whether a picker value names an account that is no longer in the list, so
 *  the form should fall back to Auto. Auto, the no-account sentinel and pool
 *  picks are never stale: none of them is matched against account names (a
 *  pool is resolved server-side to one of its members). */
export const staleAccountPick = (value: string, accounts: OAuthAccount[]): boolean =>
	!!value &&
	value !== NO_ACCOUNT &&
	poolName(value) === undefined &&
	!accounts.some((a) => a.name === value);

/** The pools that can back this harness: a pool whose members are all known
 *  accounts none of which has a provider in the harness's family can't run it
 *  (a pool of fireworks keys under Claude Code: the server refuses every
 *  member), so it isn't offered. An empty pool is left as it was. A member missing from `accounts` (shared by
 *  someone else) is given the benefit of the doubt. */
export const compatiblePools = <P extends Pick<AccountPoolView, 'members'>>(
	pools: readonly P[],
	accounts: readonly OAuthAccount[],
	harness: string
): P[] =>
	pools.filter(
		(p) =>
			!p.members?.length ||
			p.members.some((mb) => {
			const a = accounts.find((acc) => acc.id === mb.account_id);
			return !a || accountBacksAdapter(a, harness);
		})
	);

/** One value space: '' Auto · NO_ACCOUNT · POOL_PREFIX-prefixed pool ids ·
 *  account ids. Sectioned Pools · Accounts · Other. */
export function accountPickOptions(args: {
	accounts: readonly OAuthAccount[];
	pools: readonly AccountPoolView[];
	harness: string;
	usedPct: (accountId: string) => number | null;
}): SelectOption[] {
	const other = m.spawn_account_other_group();
	return [
		...compatiblePools(args.pools, args.accounts, args.harness).map((p) => ({
			value: `${POOL_PREFIX}${p.id}`,
			label: p.name,
			group: m.spawn_account_pool_group()
		})),
		...args.accounts
			.filter((a) => accountBacksAdapter(a, args.harness))
			.map((a) => {
				const pct = args.usedPct(a.id);
				return {
					value: a.id,
					label: a.name,
					emoji: a.emoji ?? undefined,
					hint: pct === null ? undefined : `${pct}%`,
					group: m.spawn_account_account_group()
				};
			}),
		{ value: '', label: m.spawn_account_auto(), group: other },
		{ value: NO_ACCOUNT, label: m.spawn_account_none(), group: other }
	];
}

// A compatible-endpoint account carries its own model list; a native
// subscription account uses the harness's native families.
export const isCompatibleProvider = (provider: string): boolean =>
	provider.endsWith('-compatible');

export const adapterLabel = (adapter: string): string => harnessLabel(adapter);

// Context-pack form fields → the env vars the worker entrypoint reads. Keys are
// fixed and match ENV_KEY_RE by construction.
export const CONTEXT_PACK_ENV = {
	context_pack_url: 'CONTEXT_PACK_URL',
	context_pack_ref: 'CONTEXT_PACK_REF',
	context_pack_subdir: 'CONTEXT_PACK_SUBDIR',
	context_pack_token: 'CONTEXT_PACK_TOKEN'
} as const;

export type ContextPackFields = Record<keyof typeof CONTEXT_PACK_ENV, string>;

/** The CONTEXT_PACK_* env entries for the filled-in fields. Spread over the raw
 *  env rows so an explicit field wins over a hand-typed duplicate. */
export function contextPackEnv(form: ContextPackFields): Record<string, string> {
	const out: Record<string, string> = {};
	for (const [field, key] of Object.entries(CONTEXT_PACK_ENV)) {
		const v = (form[field as keyof ContextPackFields] ?? '').trim();
		if (v) out[key] = v;
	}
	return out;
}
