import { drafts } from '#lib/drafts.ts';

const KEY = 'cctui_needs_you_open';
const KEPT = 200;

function read(): string[] {
	try {
		const stored: unknown = JSON.parse(drafts.get(KEY) || '[]');
		return Array.isArray(stored) ? (stored as string[]) : [];
	} catch {
		return [];
	}
}

/** Whether somebody left the session's card open on this device. */
export function leftOpen(session: string): boolean {
	return read().includes(session);
}

export function rememberOpen(session: string, open: boolean) {
	const others = read().filter((id) => id !== session);
	const ids = open ? [...others, session] : others;
	drafts.set(KEY, ids.length ? JSON.stringify(ids.slice(-KEPT)) : '');
}
