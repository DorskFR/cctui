/** Read by the server's `deny_rules.rs`. */
export interface DenyRule {
	/** Claude Code's permission rule syntax, `Bash(npm publish *)`. */
	rule: string;
	on: boolean;
}

export type SuggestionId = 'aws' | 'ssh' | 'force_push';

/** Offered and off until switched on. `--force-with-lease` stays allowed: a
 *  space before `*` ends the word. */
export const SUGGESTIONS: Record<SuggestionId, readonly string[]> = {
	aws: ['Read(~/.aws/**)'],
	ssh: ['Read(~/.ssh/**)'],
	force_push: [
		'Bash(git push --force)',
		'Bash(git push --force *)',
		'Bash(git push * --force)',
		'Bash(git push * --force *)',
		'Bash(git push -f)',
		'Bash(git push -f *)',
		'Bash(git push * -f)',
		'Bash(git push * -f *)',
		'Bash(git push * +*)'
	]
};
export const SUGGESTION_IDS = Object.keys(SUGGESTIONS) as SuggestionId[];
const suggested = new Set(Object.values(SUGGESTIONS).flat());

const RULE =
	/^(?:[A-Z][A-Za-z0-9]*(?:\([^()\n]*[^()\s][^()\n]*\))?|mcp__[A-Za-z0-9_.*-]+)$/;

/** The server's check: a rule Claude Code cannot read voids all of them. */
export function isDenyRule(rule: string): boolean {
	if (!RULE.test(rule) || rule.length > 500) return false;
	const at = rule.startsWith('mcp__') ? -1 : rule.indexOf(':*');
	return at < 0 || at === rule.length - 3;
}

export function clampDenyRules(v: unknown): DenyRule[] {
	if (!Array.isArray(v)) return [];
	return v
		.filter((e): e is Record<string, unknown> => !!e && typeof e === 'object')
		.filter((e) => typeof e.rule === 'string' && e.rule.trim())
		.map((e) => ({ rule: (e.rule as string).trim(), on: e.on === true }));
}

export const ownRules = (rules: DenyRule[]): DenyRule[] => rules.filter((r) => !suggested.has(r.rule));

export const suggestionOn = (rules: DenyRule[], id: SuggestionId): boolean =>
	SUGGESTIONS[id].every((rule) => rules.some((r) => r.rule === rule && r.on));

export function setSuggestion(rules: DenyRule[], id: SuggestionId, on: boolean): DenyRule[] {
	const mine = new Set(SUGGESTIONS[id]);
	const rest = rules.filter((r) => !mine.has(r.rule));
	return on ? [...rest, ...SUGGESTIONS[id].map((rule) => ({ rule, on }))] : rest;
}

export const setRule = (rules: DenyRule[], rule: string, on: boolean): DenyRule[] =>
	rules.map((r) => (r.rule === rule ? { ...r, on } : r));

export const addRule = (rules: DenyRule[], rule: string): DenyRule[] =>
	rules.some((r) => r.rule === rule) ? setRule(rules, rule, true) : [...rules, { rule, on: true }];

export const removeRule = (rules: DenyRule[], rule: string): DenyRule[] =>
	rules.filter((r) => r.rule !== rule);

export const activeCount = (rules: DenyRule[]): number =>
	SUGGESTION_IDS.filter((id) => suggestionOn(rules, id)).length + ownRules(rules).filter((r) => r.on).length;
