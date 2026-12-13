export const ALL_SCOPES = ['read', 'spawn', 'dispatch', 'enroll', 'admin'] as const;
export type ScopeName = (typeof ALL_SCOPES)[number];

export interface ScopeCell {
	name: ScopeName;
	granted: boolean;
}

export function scopeCells(granted: readonly string[]): ScopeCell[] {
	const held = new Set(granted);
	return ALL_SCOPES.map((name) => ({ name, granted: held.has(name) }));
}

export interface Revocable {
	revoked_at: string | null;
}

export function splitRevoked<T extends Revocable>(
	rows: readonly T[]
): { active: T[]; revoked: T[] } {
	const active: T[] = [];
	const revoked: T[] = [];
	for (const r of rows) (r.revoked_at ? revoked : active).push(r);
	return { active, revoked };
}

export function visibleRows<T extends Revocable>(rows: readonly T[], showRevoked: boolean): T[] {
	const { active, revoked } = splitRevoked(rows);
	return showRevoked ? [...active, ...revoked] : active;
}

export function filterByName<T extends { name: string }>(rows: readonly T[], query: string): T[] {
	const q = query.trim().toLowerCase();
	return q ? rows.filter((r) => r.name.toLowerCase().includes(q)) : [...rows];
}

export const keyIcon = (kind: string): 'tv' | 'user' => (kind === 'machine' ? 'tv' : 'user');

/** The scope a launch needs: a machine spawn needs `spawn`, a dispatch `dispatch`. */
export const launchScope = (target: 'machine' | 'dispatch'): 'spawn' | 'dispatch' =>
	target === 'machine' ? 'spawn' : 'dispatch';

/** Unknown scopes (still loading) never block: the server still decides. */
export function mayLaunch(scopes: readonly string[] | undefined, target: 'machine' | 'dispatch'): boolean {
	return !scopes || scopes.includes(launchScope(target));
}

/** What a key may be granted from this credential: the ceiling, capped by the caller's own scopes. */
export function delegable(ceiling: ReadonlySet<string>, mine: readonly string[] | undefined): Set<string> {
	if (!mine) return new Set(ceiling);
	const held = new Set(mine);
	return new Set([...ceiling].filter((s) => held.has(s)));
}

/** In the ceiling but not on this key: the key's holder cannot use it. */
export function lacking(keyScopes: readonly string[], ceiling: ReadonlySet<string>): string[] {
	const held = new Set(keyScopes);
	return ALL_SCOPES.filter((s) => ceiling.has(s) && !held.has(s));
}
