import { apiFetch } from './api.ts';
import { apiBase } from './config.ts';

/** What the server's log gets of an error: never what was on the page. */
export interface CrashReport {
	kind: string;
	message: string;
	at: string[];
	route: string;
	version: string;
}

const MESSAGE_MAX = 200;
const FRAMES_MAX = 8;
const PER_PAGE = 10;

/** SvelteKit hands a boundary `{ status, message }`, not the error itself. */
export function crashText(error: unknown): string {
	if (typeof error === 'string') return error;
	const { message } = Object(error) as { message?: unknown };
	if (typeof message === 'string' && message) return message;
	return error instanceof Error ? error.name : `Unknown error (${Object.keys(Object(error)).join(', ')})`;
}

/** Engines quote the values they fail on, which may be the user's own words.
 *  Addresses go too; of Svelte's own only the name of the error stays. */
function withoutContent(text: string): string {
	return text
		.replace(/https:\/\/svelte\.dev\/e\/(\w+)/g, 'svelte $1')
		.replace(/\S*(:\/\/|@)\S*|(?<!\S)\/\S+/g, '…')
		.replace(/"[^"]*"|“[^”]*”|`[^`]*`|(?<!\w)'[^']*'/g, '…')
		.replace(/["“`].*$/s, '…')
		.slice(0, MESSAGE_MAX);
}

/** Script, line and column only: a stack starts with the message. */
function frames(stack: string | undefined): string[] {
	return [...(stack ?? '').matchAll(/\/([\w.-]+\.m?js):(\d+):(\d+)/g)].slice(0, FRAMES_MAX).map((f) => f.slice(1).join(':'));
}

export function crashReport(error: unknown, route: string | null | undefined): CrashReport {
	const known = error instanceof Error;
	const { status } = Object(error) as { status?: unknown };
	return {
		kind: known ? error.name : typeof error,
		// What a server answered may name anything.
		message: typeof status === 'number' ? `HTTP ${status}` : withoutContent(crashText(error)),
		at: frames(known ? error.stack : undefined),
		route: route ?? '',
		version: typeof __CLIENT_VERSION__ === 'string' ? __CLIENT_VERSION__ : ''
	};
}

const told = new Set<string>();

/** Never throws: it is called while an error is being handled. */
export function reportCrash(error: unknown, route: string | null | undefined): void {
	try {
		const body = JSON.stringify(crashReport(error, route));
		if (told.has(body) || told.size >= PER_PAGE) return;
		told.add(body);
		void apiFetch(`${apiBase()}/page-errors`, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body
		}).catch(() => {});
	} catch {
		/* the error itself is still shown */
	}
}
