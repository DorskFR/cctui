import { drafts } from '#lib/drafts.ts';

const KEY = 'cctui_needs_you_folded';
const KEPT = 200;

type Folds = [session: string, blocking: string[]][];

function read(): Folds {
	try {
		const stored: unknown = JSON.parse(drafts.get(KEY) || '[]');
		return Array.isArray(stored) ? (stored as Folds) : [];
	} catch {
		return [];
	}
}

/** The blocking items that were there when the session's card was folded on
 *  this device, `null` while it is open. */
export function foldOf(session: string | undefined): string[] | null {
	return read().find(([id]) => id === session)?.[1] ?? null;
}

export function rememberFold(session: string | undefined, blocking: string[] | null) {
	if (!session) return;
	const others = read().filter(([id]) => id !== session);
	const folds: Folds = blocking ? [...others, [session, blocking]] : others;
	drafts.set(KEY, folds.length ? JSON.stringify(folds.slice(-KEPT)) : '');
}
