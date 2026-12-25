import type { EnvVar } from '@bindings/EnvVar';
import type { SettingKey } from '@bindings/SettingKey';
import type { Preset } from '@bindings/Preset';
import type { SettingsCatalogResponse } from '@bindings/SettingsCatalogResponse';
import { groupPage, type PageId } from './pages.logic';

export type KnobControl = 'tristate' | 'toggle' | 'enum' | 'number' | 'string';

export interface Knob {
	id: string;
	label: string;
	sub: string;
	care: boolean;
	control: KnobControl;
	loc: 'setting' | 'env';
	name: string;
	values?: string[];
	/** Env twin of a settings key: read when the key is unset, cleared when the
	 *  row is set, and written when the value is outside the key's own enum
	 *  (mirrors the daemon's effortLevel / CLAUDE_CODE_EFFORT_LEVEL split). */
	envName?: string;
	settingsValues?: string[];
	note: string;
}

export interface KnobGroup {
	title: string;
	page: PageId;
	knobs: Knob[];
}

/** A grouped settings key. Booleans render tri-state (unset / on / off); a
 *  string key with an enum renders as a picker whose blank option is unset; a
 *  number takes a numeric input. A number MUST NOT fall through to tri-state —
 *  that writes a boolean into a numeric key, which the codex config renderer
 *  then drops as wrong-typed, silently losing the setting. */
function settingKnob(k: SettingKey, twin?: EnvVar): Knob {
	const values = k.enum ? k.enum.split(',').map((v) => v.trim()) : undefined;
	const control: KnobControl =
		k.type === 'string' ? (values ? 'enum' : 'string') : k.type === 'number' ? 'number' : 'tristate';
	return {
		id: `s:${k.name}`,
		label: k.label ?? k.name,
		sub: twin ? `${k.name} · ${twin.name}` : k.name,
		care: k.tag === 'care',
		control,
		loc: 'setting',
		name: k.name,
		values,
		envName: twin?.name,
		note: k.notes ?? ''
	};
}

function envKnob(e: EnvVar, enumOf: (name: string) => string[] | undefined): Knob {
	const control: KnobControl =
		e.kind === 'flag'
			? 'toggle'
			: e.kind === 'number'
				? 'number'
				: e.kind === 'enum'
					? 'enum'
					: 'string';
	return {
		id: `e:${e.name}`,
		label: e.label ?? e.name,
		sub: e.settings_equiv ? `${e.name} · ${e.settings_equiv}` : e.name,
		care: e.tag === 'care',
		control,
		loc: e.settings_equiv ? 'setting' : 'env',
		name: e.settings_equiv ?? e.name,
		values: e.values ?? undefined,
		envName: e.settings_equiv ? e.name : undefined,
		settingsValues: e.settings_equiv ? enumOf(e.settings_equiv) : undefined,
		note: e.notes ?? ''
	};
}

/** Curated boolean settings groups first (each with its env twin merged in),
 *  then the remaining curated env vars by their own group. Exact aliases and
 *  vars already merged into a boolean row are dropped, so a knob renders once. */
export function knobGroups(catalog: SettingsCatalogResponse | undefined): KnobGroup[] {
	if (!catalog) return [];
	const keys = catalog.keys ?? [];
	const env: EnvVar[] = catalog.env ?? [];
	const grouped = keys.filter((k) => k.group !== null);
	const twins = new Map(
		env.filter((e) => e.settings_equiv).map((e) => [e.settings_equiv as string, e])
	);
	const enumOf = (name: string) => {
		const k = keys.find((x) => x.name === name);
		return k?.enum ? k.enum.split(',').map((v) => v.trim()) : undefined;
	};

	const out: KnobGroup[] = [];
	for (const title of [...new Set(grouped.map((k) => k.group as string))]) {
		out.push({
			title,
			page: groupPage(title),
			knobs: grouped
				.filter((k) => k.group === title)
				.map((k) => settingKnob(k, twins.get(k.name)))
		});
	}
	const groupedNames = new Set(grouped.map((k) => k.name));
	const rest = env.filter(
		(e) => !e.env_alias_of && !(e.settings_equiv && groupedNames.has(e.settings_equiv))
	);
	for (const title of [...new Set(rest.map((e) => e.group))]) {
		out.push({
			title,
			page: groupPage(title),
			knobs: rest.filter((e) => e.group === title).map((e) => envKnob(e, enumOf))
		});
	}
	return out;
}

export function envObj(settings: Record<string, unknown>): Record<string, string> {
	const e = settings.env;
	return e && typeof e === 'object' && !Array.isArray(e) ? (e as Record<string, string>) : {};
}

export function setSetting(
	settings: Record<string, unknown>,
	name: string,
	v: unknown
): Record<string, unknown> {
	const next = { ...settings };
	if (v === undefined || v === '') delete next[name];
	else next[name] = v;
	return next;
}

export function setEnv(
	settings: Record<string, unknown>,
	name: string,
	v: string
): Record<string, unknown> {
	const env = { ...envObj(settings) };
	if (v === '') delete env[name];
	else env[name] = v;
	const next = { ...settings };
	if (Object.keys(env).length) next.env = env;
	else delete next.env;
	return next;
}

export function getKnob(settings: Record<string, unknown>, k: Knob): string {
	if (k.control === 'tristate') {
		const v = settings[k.name];
		if (typeof v === 'boolean') return String(v);
		const env = k.envName ? envObj(settings)[k.envName] : undefined;
		return env ? String(/^(1|true|yes|on)$/i.test(env)) : '';
	}
	if (k.loc === 'setting') {
		const v = settings[k.name];
		if (typeof v === 'string') return v;
		if (k.control === 'number' && typeof v === 'number') return String(v);
		return k.envName ? (envObj(settings)[k.envName] ?? '') : '';
	}
	return envObj(settings)[k.name] ?? '';
}

export function setKnob(
	settings: Record<string, unknown>,
	k: Knob,
	v: string
): Record<string, unknown> {
	const setKey = (value: unknown) => {
		const next = setSetting(settings, k.name, value);
		return k.envName ? setEnv(next, k.envName, '') : next;
	};
	if (k.control === 'tristate') {
		return setKey(v === 'true' ? true : v === 'false' ? false : undefined);
	}
	if (k.loc !== 'setting') return setEnv(settings, k.name, v);
	// A numeric settings key must persist as a JSON number: the config renderer
	// type-checks each value and silently drops a stringified or fractional one.
	if (k.control === 'number') {
		const n = Number(v);
		return setKey(v === '' || !Number.isFinite(n) ? undefined : Math.trunc(n));
	}
	if (k.envName && k.settingsValues && v !== '' && !k.settingsValues.includes(v)) {
		return setEnv(setSetting(settings, k.name, undefined), k.envName, v);
	}
	return setKey(v);
}

export function overriddenCount(settings: Record<string, unknown>, knobs: Knob[]): number {
	return knobs.filter((k) => getKnob(settings, k) !== '').length;
}

export function applyPreset(
	settings: Record<string, unknown>,
	preset: Preset | undefined,
	knobs: Knob[]
): Record<string, unknown> {
	if (!preset) return settings;
	const keys = new Set(knobKeyNames(knobs));
	const envs = new Set(knobEnvNames(knobs));
	let next = settings;
	for (const [name, v] of Object.entries(preset.settings)) {
		if (keys.has(name)) next = setSetting(next, name, v);
	}
	for (const [name, v] of Object.entries(preset.env)) {
		if (envs.has(name)) next = setEnv(next, name, v);
	}
	return next;
}

export function knobKeyNames(knobs: Knob[]): string[] {
	return knobs.filter((k) => k.loc === 'setting').map((k) => k.name);
}

/** Settings names some page renders: the rows, the env block and auto mode. */
export function claimedKeys(groups: KnobGroup[]): Set<string> {
	return new Set(groups.flatMap((g) => knobKeyNames(g.knobs)).concat(['env', 'autoMode']));
}

export function knobEnvNames(knobs: Knob[]): string[] {
	return knobs.map((k) => (k.loc === 'setting' ? k.envName : k.name)).filter((n): n is string => !!n);
}
