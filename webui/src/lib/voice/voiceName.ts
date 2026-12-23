/** Short names the user calls voice sessions by, and how well they work aloud. */

export const MAX_NAME = 14;

/** Words that often open a sentence: without a pause they are no call. */
const OPENERS = new Set(
	'work home open test check build run show next stop start review plan page main help code design'.split(' ')
);

export type NameIssue = 'empty' | 'taken' | 'similar' | 'long' | 'opener';

export const plain = (name: string) =>
	name
		.normalize('NFD')
		.replace(/[\u0300-\u036f]/g, '')
		.toLowerCase()
		.replace(/[^a-z0-9]/g, '');

export function distance(a: string, b: string): number {
	let row = Array.from({ length: b.length + 1 }, (_, i) => i);
	for (let i = 1; i <= a.length; i++) {
		const next = [i];
		for (let j = 1; j <= b.length; j++) {
			next[j] = Math.min(row[j] + 1, next[j - 1] + 1, row[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
		}
		row = next;
	}
	return row[b.length];
}

/** The first thing wrong with `name`. The first two keep it from being used,
 *  the others are advice. */
export function nameIssue(name: string, others: readonly string[]): NameIssue | null {
	const said = plain(name);
	if (!said) return 'empty';
	const taken = others.map(plain);
	if (taken.includes(said)) return 'taken';
	if (taken.some((o) => distance(o, said) <= (Math.min(o.length, said.length) > 4 ? 2 : 1))) return 'similar';
	if (name.trim().length > MAX_NAME || name.trim().split(/\s+/).length > 2) return 'long';
	return OPENERS.has(said) ? 'opener' : null;
}

export const blocks = (issue: NameIssue | null) => issue === 'empty' || issue === 'taken';

/** A first proposal: a telling word of the session's title. */
export function proposeName(title: string, others: readonly string[]): string {
	const words = title.split(/[^\p{L}\p{N}]+/u).filter((w) => w.length > 3 && w.length <= MAX_NAME);
	const free = words.find((w) => !['taken', 'similar', 'empty'].includes(nameIssue(w, others) ?? ''));
	return free ? free[0].toUpperCase() + free.slice(1) : '';
}
