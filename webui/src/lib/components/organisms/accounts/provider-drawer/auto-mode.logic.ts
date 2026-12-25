export const AUTO_LISTS = ['environment', 'allow', 'soft_deny', 'hard_deny'] as const;
export type AutoList = (typeof AUTO_LISTS)[number];

/** Claude Code puts its own rules where this entry stands; a list without it
 *  replaces them. */
export const DEFAULTS = '$defaults';

export interface AutoRules {
	rules: string[];
	/** Claude Code's own rules stay in force. */
	defaults: boolean;
}

type Settings = Record<string, unknown>;

function autoMode(settings: Settings): Settings {
	const v = settings.autoMode;
	return v && typeof v === 'object' && !Array.isArray(v) ? (v as Settings) : {};
}

function stored(settings: Settings, list: AutoList): string[] | null {
	const v = autoMode(settings)[list];
	return Array.isArray(v) ? v.filter((r): r is string => typeof r === 'string') : null;
}

export function readList(settings: Settings, list: AutoList): AutoRules {
	const rows = stored(settings, list);
	if (!rows) return { rules: [], defaults: true };
	return { rules: rows.filter((r) => r !== DEFAULTS), defaults: rows.includes(DEFAULTS) };
}

function write(settings: Settings, key: string, value: unknown): Settings {
	const mode = { ...autoMode(settings) };
	if (value === undefined) delete mode[key];
	else mode[key] = value;
	const next = { ...settings };
	if (Object.keys(mode).length) next.autoMode = mode;
	else delete next.autoMode;
	return next;
}

/** `$defaults` keeps the place it had among the rules, else it comes first. */
export function writeList(settings: Settings, list: AutoList, next: AutoRules): Settings {
	if (next.defaults && !next.rules.length) return write(settings, list, undefined);
	if (!next.defaults) return write(settings, list, next.rules);
	const at = Math.max(0, stored(settings, list)?.indexOf(DEFAULTS) ?? 0);
	return write(settings, list, [...next.rules.slice(0, at), DEFAULTS, ...next.rules.slice(at)]);
}

export const parseRules = (text: string): string[] =>
	text
		.split('\n')
		.map((r) => r.trim())
		.filter((r) => r && r !== DEFAULTS);

export const classifiesAllShell = (settings: Settings): boolean =>
	autoMode(settings).classifyAllShell === true;

export const setClassifyAllShell = (settings: Settings, on: boolean): Settings =>
	write(settings, 'classifyAllShell', on || undefined);
