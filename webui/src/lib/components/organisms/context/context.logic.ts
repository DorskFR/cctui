import type { ContextItem } from '@bindings/ContextItem';
import type { ContextItemSpec } from '@bindings/ContextItemSpec';
import type { ContextMatch } from '@bindings/ContextMatch';
import type { BulkContextOutcome } from '@bindings/BulkContextOutcome';
import type { BulkContextUpdate } from '@bindings/BulkContextUpdate';
import type { ContextReach } from '@bindings/ContextReach';

export type ContextKind = 'rule' | 'memory' | 'prompt';

/** Mirrors the server's `clean_name`: a slug that is also a safe filename. */
const NAME_RE = /^[a-z0-9][a-z0-9-]{0,63}$/;
export const RULE_BODY_MAX = 4096;
export const BODY_MAX = 65536;

export const emptyMatch = (): ContextMatch => ({ machines: [], groups: [], paths: [], labels: [], adapters: [] });

export function newContextItem(kind: ContextKind): ContextItemSpec {
	return {
		kind,
		name: '',
		title: '',
		body: '',
		scope: 'user',
		scope_ref: null,
		match: emptyMatch(),
		tags: [],
		enabled: true
	};
}

/** The match as it goes back to the server: `group_machines` is read-only. */
export function cleanMatch(match: ContextMatch | null | undefined): ContextMatch {
	const { group_machines: _resolved, ...rest } = { ...emptyMatch(), ...match };
	return { ...rest, groups: rest.groups ?? [] };
}

export function toSpec(item: Pick<ContextItem, keyof ContextItemSpec>): ContextItemSpec {
	return {
		kind: item.kind,
		name: item.name,
		title: item.title,
		body: item.body,
		scope: item.scope,
		scope_ref: item.scope_ref ?? null,
		match: cleanMatch(item.match),
		tags: item.tags ?? [],
		enabled: item.enabled,
		must_deliver: item.must_deliver ?? false
	};
}

export function slugify(title: string): string {
	return title
		.toLowerCase()
		.normalize('NFD')
		.replace(/[̀-ͯ]/g, '')
		.replace(/[^a-z0-9]+/g, '-')
		.replace(/^-+|-+$/g, '')
		.slice(0, 64)
		.replace(/-+$/, '');
}

/** The server caps bodies in UTF-8 bytes, not characters. */
export const bodyBytes = (body: string) => new TextEncoder().encode(body).length;
export const bodyMax = (kind: string) => (kind === 'rule' ? RULE_BODY_MAX : BODY_MAX);

export const formatSize = (bytes: number) => (bytes < 1024 ? `${bytes} B` : `${(bytes / 1024).toFixed(1)} KB`);

const AGES: [number, number, string][] = [
	[3_600_000, 60_000, 'm'],
	[86_400_000, 3_600_000, 'h'],
	[7 * 86_400_000, 86_400_000, 'd'],
	[60 * 86_400_000, 7 * 86_400_000, 'w'],
	[365 * 86_400_000, 30 * 86_400_000, 'mo']
];

/** "3d ago", "5w ago", "4mo ago": always relative, never a calendar date. */
export function ago(iso: string, now: number): string {
	const ms = now - Date.parse(iso);
	if (!Number.isFinite(ms)) return '';
	if (ms < 60_000) return 'now';
	const [, unit, word] = AGES.find(([below]) => ms < below) ?? [0, 365 * 86_400_000, 'y'];
	return `${Math.floor(ms / unit)}${word} ago`;
}

export const parsePaths = (text: string) =>
	text
		.split('\n')
		.map((p) => p.trim())
		.filter(Boolean);

/** `title` is a title past the server's cap; a blank one is fine. */
export type Problem = 'title' | 'name' | 'abs_path' | 'body' | 'body_size';

export const TITLE_MAX = 120;

export { shownTitle } from '#lib/components/molecules/context.logic.ts';

export function contextProblems(spec: ContextItemSpec): Problem[] {
	const out: Problem[] = [];
	if ([...(spec.title ?? '').trim()].length > TITLE_MAX) out.push('title');
	if (!NAME_RE.test(spec.name ?? '')) out.push('name');
	if ((spec.match?.paths ?? []).some((p) => !p.startsWith('/'))) out.push('abs_path');
	if (!spec.body?.trim()) out.push('body');
	else if (bodyBytes(spec.body) > bodyMax(spec.kind)) out.push('body_size');
	return out;
}

export const reachOf = (m: ContextMatch | null | undefined): ContextReach => m?.reach ?? 'owner';

export type ReachWords = { mine: string; allUsers: string; dispatches: string };

export function matchSummary(
	m: ContextMatch | null | undefined,
	words: ReachWords,
	names: { machine?: (id: string) => string; group?: (id: string) => string; label?: (id: string) => string } = {}
): string {
	const head = [reachOf(m) === 'all_users' ? words.allUsers : words.mine];
	if (m?.dispatch) head.push(words.dispatches);
	const parts = [head.join(' ')];
	if (!m) return parts[0];
	if (m.groups?.length) parts.push(m.groups.map(names.group ?? ((x) => x)).join(' | '));
	if (m.machines.length) parts.push(m.machines.map(names.machine ?? ((x) => x)).join(' | '));
	if (m.paths.length) parts.push(m.paths.join(' | '));
	if (m.labels.length) parts.push(m.labels.map(names.label ?? ((x) => x)).join(' | '));
	if (m.adapters.length) parts.push(m.adapters.join(' | '));
	if (m.dispatchers?.length) parts.push(m.dispatchers.join(' | '));
	if (m.profiles?.length) parts.push(m.profiles.join(' | '));
	return parts.join(' · ');
}

export type OwnedMachine = { id: string; owner: string; name: string };
export type OwnerMachines<T extends OwnedMachine = OwnedMachine> = { owner: string; mine: boolean; machines: T[] };

export function machinesByOwner<T extends OwnedMachine>(
	machines: readonly T[],
	me: string | null | undefined,
	ownerName: (id: string) => string = (id) => id
): OwnerMachines<T>[] {
	const byOwner = new Map<string, T[]>();
	for (const mc of machines) byOwner.set(mc.owner, [...(byOwner.get(mc.owner) ?? []), mc]);
	const buckets = [...byOwner].map(([owner, list]) => ({
		owner,
		mine: owner === me,
		machines: [...list].sort((a, b) => a.name.localeCompare(b.name))
	}));
	return buckets.sort(
		(a, b) => Number(b.mine) - Number(a.mine) || ownerName(a.owner).localeCompare(ownerName(b.owner))
	);
}

/** Listed machines that belong to someone else: they need the all-users reach. */
export const foreignMachines = (m: ContextMatch, machines: readonly OwnedMachine[], me: string | null | undefined) =>
	m.machines.filter((id) => {
		const owner = machines.find((x) => x.id === id)?.owner;
		return owner !== undefined && owner !== me;
	});

export type BulkKey = 'machines' | 'groups' | 'paths' | 'labels' | 'adapters';
export type BulkOp =
	| { op: 'add' | 'remove'; key: BulkKey; values: string[] }
	| { op: 'clear_machines' }
	| { op: 'reach'; reach: ContextReach }
	| { op: 'dispatch'; on: boolean }
	| { op: 'enforce'; on: boolean }
	| { op: 'disable' }
	| { op: 'delete' };

export function bulkRequest(ids: readonly string[], change: BulkOp): BulkContextUpdate {
	const req: BulkContextUpdate = { ids: [...new Set(ids)] };
	switch (change.op) {
		case 'add':
		case 'remove':
			req[change.op] = { [change.key]: change.values.map((v) => v.trim()).filter(Boolean) };
			break;
		case 'clear_machines':
			req.set = { clear_machines: true };
			break;
		case 'reach':
			req.set = { reach: change.reach };
			break;
		case 'dispatch':
			req.set = { dispatch: change.on };
			break;
		case 'enforce':
			req.kind = change.on ? 'rule' : 'memory';
			break;
		case 'disable':
			req.enabled = false;
			break;
		case 'delete':
			req.delete = true;
			break;
	}
	return req;
}

export type BulkItemAction = 'enforce' | 'unenforce' | 'disable' | 'delete';

/** A prompt has no Enforced flag, so an enforce leaves it out; `null` when nothing is left. */
export function bulkActionRequest(
	action: BulkItemAction,
	picked: readonly Pick<ContextItem, 'id' | 'kind'>[]
): BulkContextUpdate | null {
	const enforce = action === 'enforce' || action === 'unenforce';
	const ids = picked.filter((i) => !enforce || i.kind !== 'prompt').map((i) => i.id);
	if (!ids.length) return null;
	const op: BulkOp = enforce ? { op: 'enforce', on: action === 'enforce' } : { op: action };
	return bulkRequest(ids, op);
}

export type BulkResult = { updated: number; failed: { id: string; error: string }[] };

export const bulkResult = (outcomes: readonly BulkContextOutcome[]): BulkResult => ({
	updated: outcomes.filter((o) => o.item).length,
	failed: outcomes
		.filter((o) => !o.item)
		.map((o) => ({ id: o.id, error: o.error ?? String(o.status ?? '') }))
});

export const toggleIn = (list: readonly string[], v: string) =>
	list.includes(v) ? list.filter((x) => x !== v) : [...list, v];

export type DiffLine = { op: 'same' | 'add' | 'del'; text: string };

export function lineDiff(before: string, after: string): DiffLine[] {
	const a = before.split('\n');
	const b = after.split('\n');
	const lcs: number[][] = Array.from({ length: a.length + 1 }, () => new Array(b.length + 1).fill(0));
	for (let i = a.length - 1; i >= 0; i--)
		for (let j = b.length - 1; j >= 0; j--)
			lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
	const out: DiffLine[] = [];
	let i = 0;
	let j = 0;
	while (i < a.length && j < b.length) {
		if (a[i] === b[j]) {
			out.push({ op: 'same', text: a[i] });
			i++;
			j++;
		} else if (lcs[i + 1][j] >= lcs[i][j + 1]) out.push({ op: 'del', text: a[i++] });
		else out.push({ op: 'add', text: b[j++] });
	}
	while (i < a.length) out.push({ op: 'del', text: a[i++] });
	while (j < b.length) out.push({ op: 'add', text: b[j++] });
	return out;
}

export type FieldChange = {
	field: 'kind' | 'title' | 'name' | 'enabled' | 'match' | 'tags';
	before: string;
	after: string;
};

export function pendingChanges(
	live: Pick<ContextItemSpec, 'kind' | 'title' | 'name' | 'enabled' | 'match' | 'tags'>,
	next: ContextItemSpec,
	summary: (m: ContextMatch) => string
): FieldChange[] {
	const rows: FieldChange[] = [
		{ field: 'kind', before: live.kind, after: next.kind },
		{ field: 'title', before: live.title, after: next.title },
		{ field: 'name', before: live.name, after: next.name },
		{ field: 'enabled', before: String(live.enabled), after: String(next.enabled) },
		{ field: 'match', before: summary(cleanMatch(live.match)), after: summary(cleanMatch(next.match)) },
		{ field: 'tags', before: (live.tags ?? []).join(', '), after: (next.tags ?? []).join(', ') }
	];
	return rows.filter((r) => r.before !== r.after);
}

export function sameSpec(a: ContextItemSpec, b: ContextItemSpec): boolean {
	const norm = (s: ContextItemSpec) => {
		const m = cleanMatch(s.match);
		return JSON.stringify({
			...s,
			must_deliver: !!s.must_deliver,
			scope_ref: s.scope_ref ?? null,
			match: {
				...m,
				reach: reachOf(m),
				dispatch: !!m.dispatch,
				dispatchers: m.dispatchers ?? [],
				profiles: m.profiles ?? []
			}
		});
	};
	return norm(a) === norm(b);
}
