import type { AccountModel, AccountProvider, UpdateProvider, UsageNotices } from '#lib/queries/index.ts';
import { isStaticCredential } from '#lib/providers.ts';
import {
	aliasObject,
	buildRateLimits,
	buildSoftLimits,
	buildUsageNotices,
	fwModelList,
	modelList,
	type SoftEdit
} from '../account-editor.logic';
import { diffCount, looseSettings, settingsSlice, softFlat, type PageId } from './pages.logic';
import { claimedKeys, envObj, knobEnvNames, knobKeyNames, type KnobGroup } from './knobs.logic';
import {
	readAutoLimitReset,
	writeAutoLimitReset,
	type AutoLimitReset
} from './auto-limit-reset.logic';

const seedSoft = (p: AccountProvider): Record<string, SoftEdit> => {
	const out: Record<string, SoftEdit> = {};
	for (const [key, v] of Object.entries(p.soft_limits ?? {})) {
		out[key] = {
			cap: v.cap_pct ?? null,
			capUsd: v.cap_usd ?? null,
			bypass: v.bypass_minutes ?? null,
			paceCap: v.pace_cap ?? null
		};
	}
	return out;
};

const indexed = (list: AccountModel[]) =>
	Object.fromEntries(list.map((mo, i) => [String(i), mo])) as Record<string, unknown>;

/** `orig` is the load-time snapshot the per-page change counts and the save are
 *  measured against; it must not follow later refetches of the provider row. */
export class ProviderEdit {
	readonly provider: AccountProvider;
	readonly isFireworks: boolean;
	readonly isGoogle: boolean;
	readonly isCompatible: boolean;
	readonly isAnthropic: boolean;
	readonly isOpenai: boolean;
	/** Families the server serves a settings catalog for. */
	readonly hasCatalog: boolean;

	page = $state<PageId>('limits');
	aliasRows = $state<{ alias: string; model: string }[]>([]);
	soft = $state<Record<string, SoftEdit>>({});
	rate = $state<{ rpm: number | null; tpm: number | null }>({ rpm: null, tpm: null });
	notices = $state<UsageNotices>({ enabled: false, step_pct: 10 });
	settings = $state<Record<string, unknown>>({});
	providerSettings = $state<Record<string, unknown>>({});
	autoReset = $state<AutoLimitReset>(readAutoLimitReset(null));
	models = $state<AccountModel[]>([]);
	baseUrl = $state('');
	credential = $state('');
	authScheme = $state<'bearer' | 'api_key' | 'keep'>('keep');
	usageProbe = $state('');
	pinned = $state<boolean | null>(null);

	private readonly orig;

	constructor(p: AccountProvider) {
		this.provider = p;
		this.isFireworks = p.provider === 'fireworks';
		this.isGoogle = p.provider === 'google';
		this.isCompatible = isStaticCredential(p.provider);
		this.isAnthropic = p.family === 'anthropic';
		this.isOpenai = p.family === 'openai';
		this.hasCatalog = this.isAnthropic || this.isOpenai;
		this.aliasRows = Object.entries(p.model_aliases ?? {}).map(([alias, model]) => ({
			alias,
			model
		}));
		this.soft = seedSoft(p);
		this.rate = { rpm: p.rate_limits?.rpm ?? null, tpm: p.rate_limits?.tpm ?? null };
		this.notices = {
			enabled: p.usage_notices?.enabled ?? false,
			step_pct: p.usage_notices?.step_pct ?? 10
		};
		this.settings = { ...(p.settings_json ?? {}) };
		this.providerSettings = { ...(p.provider_settings ?? {}) };
		this.autoReset = readAutoLimitReset(p.provider_settings);
		this.models = (p.models ?? []).map((mo) => ({ ...mo }));
		this.usageProbe = p.usage_probe ?? '';
		this.orig = {
			aliases: { ...(p.model_aliases ?? {}) },
			soft: softFlat(seedSoft(p)),
			rate: { ...this.rate },
			notices: { ...this.notices },
			settings: { ...this.settings },
			providerSettings: { ...this.providerSettings },
			autoReset: { ...this.autoReset },
			models: indexed(this.models),
			usageProbe: this.usageProbe
		};
	}

	seedWindows(keys: string[]) {
		for (const key of keys) {
			if (!(key in this.soft)) this.soft[key] = { cap: null, capUsd: null, bypass: null, paceCap: null };
		}
	}

	knobDiff(groups: KnobGroup[]): number {
		const knobs = groups.flatMap((g) => g.knobs);
		if (!knobs.length) return 0;
		const keys = knobKeyNames(knobs);
		const envs = knobEnvNames(knobs);
		return diffCount(
			settingsSlice(this.settings, keys, envs),
			settingsSlice(this.orig.settings, keys, envs)
		);
	}

	/** Changed settings no row stands for: raw JSON merged or removed on Advanced. */
	unclaimedDiff(groups: KnobGroup[]): number {
		const keys = claimedKeys(groups);
		const envs = new Set(knobEnvNames(groups.flatMap((g) => g.knobs)));
		const slice = (settings: Record<string, unknown>) =>
			Object.fromEntries([
				...looseSettings(settings, keys),
				...Object.entries(envObj(settings))
					.filter(([name]) => !envs.has(name))
					.map(([name, v]) => [`env.${name}`, v])
			]);
		return diffCount(slice(this.settings), slice(this.orig.settings));
	}

	/** A new alias row still missing a half: no change yet, but typed by the user. */
	get hasOpenAliasRow(): boolean {
		return this.aliasRows.some((r) => !r.alias.trim() || !r.model.trim());
	}

	changes(groups: KnobGroup[], page: PageId = this.page): number {
		const knobs = this.knobDiff(groups);
		switch (page) {
			case 'aliases':
				return diffCount(aliasObject(this.aliasRows), this.orig.aliases);
			case 'limits':
				return (
					diffCount(softFlat(this.soft), this.orig.soft) +
					diffCount({ ...this.rate }, { ...this.orig.rate }) +
					diffCount({ ...this.autoReset }, { ...this.orig.autoReset })
				);
			case 'models':
				return diffCount(indexed(this.models), this.orig.models);
			case 'gateway':
				return (
					knobs +
					diffCount({ ...this.notices }, { ...this.orig.notices }) +
					(this.isFireworks ? diffCount(this.providerSettings, this.orig.providerSettings) : 0)
				);
			case 'ui':
				return (
					knobs +
					(this.isAnthropic ? diffCount(this.providerSettings, this.orig.providerSettings) : 0)
				);
			case 'auto':
				return diffCount(
					settingsSlice(this.settings, ['autoMode'], []),
					settingsSlice(this.orig.settings, ['autoMode'], [])
				);
			case 'advanced':
				return (
					knobs +
					(this.baseUrl.trim() ? 1 : 0) +
					(this.credential.trim() ? 1 : 0) +
					(this.authScheme === 'keep' ? 0 : 1) +
					(this.usageProbe === this.orig.usageProbe ? 0 : 1)
				);
			default:
				return knobs;
		}
	}

	/** The gateway settings with the auto-redeem policy folded in: both first-
	 *  party families carry it, so both send the blob. */
	private providerSettingsOut(): Record<string, unknown> {
		return this.isAnthropic || this.isOpenai
			? writeAutoLimitReset(this.providerSettings, this.autoReset)
			: this.providerSettings;
	}

	/** Only what differs from the loaded row. The server replaces every field it
	 *  gets, so an untouched one would undo a change made elsewhere meanwhile. */
	body(): UpdateProvider {
		const out: UpdateProvider = {};
		const aliases = aliasObject(this.aliasRows);
		if (diffCount(aliases, this.orig.aliases)) out.model_aliases = aliases;
		if (diffCount(softFlat(this.soft), this.orig.soft)) {
			out.soft_limits = buildSoftLimits(this.soft);
		}
		if (diffCount({ ...this.rate }, { ...this.orig.rate })) {
			out.rate_limits = buildRateLimits(this.rate);
		}
		if (diffCount({ ...this.notices }, { ...this.orig.notices })) {
			out.usage_notices = buildUsageNotices(this.notices);
		}
		if (this.hasCatalog && diffCount(this.settings, this.orig.settings)) {
			out.settings_json = this.settings;
		}
		if (
			(this.hasCatalog || this.isFireworks) &&
			diffCount(this.providerSettings, this.orig.providerSettings) +
				diffCount({ ...this.autoReset }, { ...this.orig.autoReset })
		) {
			out.provider_settings = this.providerSettingsOut();
		}
		if (diffCount(indexed(this.models), this.orig.models)) {
			// The metered catalogs carry prices, which the plain list would strip.
			out.models =
				this.isFireworks || this.isGoogle ? fwModelList(this.models) : modelList(this.models);
		}
		if (this.isFireworks || this.isCompatible) {
			if (this.baseUrl.trim()) out.base_url = this.baseUrl.trim();
			if (this.credential.trim()) out.access_token = this.credential.trim();
			if (this.authScheme !== 'keep') out.auth_scheme = this.authScheme;
			// An empty value is how the probe is cleared.
			if (this.usageProbe !== this.orig.usageProbe) out.usage_probe = this.usageProbe;
		}
		return out;
	}
}
