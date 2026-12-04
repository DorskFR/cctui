import type { ContextItemSpec } from '@bindings/ContextItemSpec';
import type { ContextMatch } from '@bindings/ContextMatch';
import type { ContextReach } from '@bindings/ContextReach';
import { bodyBytes, cleanMatch, RULE_BODY_MAX, toggleIn } from './context.logic';
import { ALL } from './coverage.logic';

export type TargetKind = 'builtin' | 'group' | 'machine';
export type DetailTab = 'content' | 'applies' | 'revisions';
export type BulkAction = 'enforce' | 'unenforce' | 'disable' | 'delete' | 'clear';
export type TargetColumn = { id: string; name: string; kind: TargetKind };

/** Picking a built-in resets to "everything" for that reach; a group or machine narrows. */
export function toggleTarget(match: ContextMatch, id: string, kind: TargetKind): ContextMatch {
	const m = cleanMatch(match);
	if (kind === 'builtin') {
		const reach: ContextReach = id === ALL ? 'all_users' : 'owner';
		return { ...m, reach, machines: [], groups: [] };
	}
	if (kind === 'group') return { ...m, groups: toggleIn(m.groups ?? [], id) };
	return { ...m, machines: toggleIn(m.machines, id) };
}

export function setReach(match: ContextMatch, reach: ContextReach): ContextMatch {
	return { ...cleanMatch(match), reach };
}

export const isEnforced = (spec: Pick<ContextItemSpec, 'kind'>) => spec.kind === 'rule';

export type EnforceResult = { ok: true; spec: ContextItemSpec } | { ok: false; reason: 'prompt' | 'body_size' };

export function setEnforced(spec: ContextItemSpec, on: boolean): EnforceResult {
	if (spec.kind === 'prompt') return { ok: false, reason: 'prompt' };
	if (on && bodyBytes(spec.body) > RULE_BODY_MAX) return { ok: false, reason: 'body_size' };
	return { ok: true, spec: { ...spec, kind: on ? 'rule' : 'memory' } };
}
