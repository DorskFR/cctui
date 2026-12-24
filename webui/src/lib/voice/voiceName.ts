import { m } from '#lib/paraglide/messages.js';
import type { VoiceCall } from '#lib/settings.svelte.ts';

/** Short names the user calls voice sessions by, and how well they work aloud. */

export const MAX_NAME = 14;

/** Words that often open a sentence: without a pause they are no call. */
const OPENERS = new Set(
	'work home open test check build run show next stop start review plan page main help code design super top parfait'.split(' ')
);

/** What one says to steer voice, or to answer it. */
const COMMANDS = new Set(
	'yes no yeah nope okay ok stop cancel next wait switch back oui non annule suivant retour session voice everyone'.split(' ')
);

export type NameIssue = 'command' | 'empty' | 'taken' | 'similar' | 'long' | 'opener';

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

/** The first thing wrong with `name`. An empty, taken or command word is not used,
 *  the others are advice. */
export function nameIssue(name: string, others: readonly string[]): NameIssue | null {
	const said = plain(name);
	if (!said) return 'empty';
	const taken = others.map(plain);
	if (COMMANDS.has(said)) return 'command';
	if (taken.includes(said)) return 'taken';
	if (taken.some((o) => distance(o, said) <= (Math.min(o.length, said.length) > 4 ? 2 : 1))) return 'similar';
	if (name.trim().length > MAX_NAME || name.trim().split(/\s+/).length > 2) return 'long';
	return OPENERS.has(said) ? 'opener' : null;
}

export const blocks = (issue: NameIssue | null) => issue === 'empty' || issue === 'taken' || issue === 'command';

/** One line on `issue`, or on how the name is used. */
export function nameHint(issue: NameIssue | null, name: string): string {
	const said = { name: name.trim() };
	switch (issue) {
		case 'empty':
			return m.voice_name_empty();
		case 'command':
			return m.voice_name_command();
		case 'taken':
			return m.voice_name_taken();
		case 'similar':
			return m.voice_name_similar();
		case 'long':
			return m.voice_name_long();
		case 'opener':
			return m.voice_name_opener(said);
		default:
			return m.voice_name_ok(said);
	}
}

/** A first proposal: a telling word of the session's title. */
export function proposeName(title: string, others: readonly string[]): string {
	const words = title.split(/[^\p{L}\p{N}]+/u).filter((w) => w.length > 3 && w.length <= MAX_NAME);
	const free = words.find((w) => !['taken', 'similar', 'empty', 'command'].includes(nameIssue(w, others) ?? ''));
	return free ? free[0].toUpperCase() + free.slice(1) : '';
}

const KEY = 'cctui.voice-names';
const KEPT = 30;
type Kept = Pick<VoiceCall, 'id' | 'name' | 'color' | 'voice'>;

function kept(): Kept[] {
	try {
		const all: unknown = JSON.parse(localStorage.getItem(KEY) ?? '[]');
		return Array.isArray(all) ? all : [];
	} catch {
		return [];
	}
}

/** What a session was called before voice was ended in it, on this device. */
export function remembered(id: string, others: readonly string[]): Kept | undefined {
	return kept().find((k) => k.id === id && !blocks(nameIssue(k.name, others)));
}

export function remember(call: Kept) {
	try {
		localStorage.setItem(KEY, JSON.stringify([call, ...kept().filter((k) => k.id !== call.id)].slice(0, KEPT)));
	} catch {
		/* private browsing: it is asked for again */
	}
}
