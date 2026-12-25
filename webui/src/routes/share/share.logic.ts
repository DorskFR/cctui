export const SHARE_CACHE = 'cctui-share';
export const SHARE_STASH = '/__share/';

const SESSION_ID = /^[\w-]{1,64}$/;
const STASH_ID = /^[a-z0-9]{1,32}$/;
const FIELDS = ['title', 'text', 'url'] as const;

export interface Share {
	fields: (string | null)[];
	stash: string | null;
	/** The share did not get through. */
	lost: boolean;
}

/** What waits outside the address: files, text too long for it, and the session chosen in the share menu. */
export interface Stashed {
	files: File[];
	fields: (string | null)[];
	target: string | null;
}

export const NOTHING_STASHED: Stashed = { files: [], fields: [], target: null };

// Android often repeats the link inside the text.
export function sharedPrompt(parts: (string | null | undefined)[]): string {
	const kept: string[] = [];
	for (const raw of parts) {
		const part = raw?.trim();
		if (!part) continue;
		if (parts.some((other) => other && other.trim() !== part && other.includes(part))) continue;
		if (!kept.includes(part)) kept.push(part);
	}
	return kept.join('\n\n');
}

export const promptOf = (share: Share, stashed: Stashed): string =>
	sharedPrompt(FIELDS.map((_, i) => stashed.fields[i] ?? share.fields[i]));

export function readShare(params: Pick<URLSearchParams, 'get'>): Share {
	const stash = params.get('files');
	return {
		fields: FIELDS.map((key) => params.get(key)),
		stash: stash && STASH_ID.test(stash) ? stash : null,
		lost: params.get('lost') === '1'
	};
}

async function stashedParts(store: CacheStorage | undefined, stash: string) {
	if (!store || !(await store.has(SHARE_CACHE))) return null;
	const cache = await store.open(SHARE_CACHE);
	const prefix = `${SHARE_STASH}${stash}/`;
	const parts = new Map<string, Request>();
	for (const req of await cache.keys()) {
		const path = new URL(req.url, 'http://x').pathname;
		if (path.startsWith(prefix)) parts.set(path.slice(prefix.length), req);
	}
	return { cache, parts };
}

/** Null when nothing is there any more. It stays until `dropStash`: a reload before a session is chosen reads it again. */
export async function readStash(
	stash: string,
	store: CacheStorage | undefined = globalThis.caches
): Promise<Stashed | null> {
	const found = await stashedParts(store, stash);
	if (!found?.parts.size) return null;
	const { cache, parts } = found;
	const read = async (part: string) => {
		const req = parts.get(part);
		return req && (await cache.match(req));
	};
	const text = async (part: string) => (await (await read(part))?.text()) ?? null;
	const files: File[] = [];
	const indexes = [...parts.keys()].filter((part) => /^\d+$/.test(part)).map(Number);
	for (const index of indexes.sort((a, b) => a - b)) {
		const res = await read(String(index));
		if (!res) continue;
		const name = decodeURIComponent(res.headers.get('x-share-name') ?? '') || `shared-${index + 1}`;
		files.push(new File([await res.blob()], name, { type: res.headers.get('content-type') ?? '' }));
	}
	const target = await text('target');
	return {
		files,
		fields: await Promise.all(FIELDS.map(text)),
		target: target && SESSION_ID.test(target) ? target : null
	};
}

export async function dropStash(
	stash: string,
	store: CacheStorage | undefined = globalThis.caches
): Promise<void> {
	const found = await stashedParts(store, stash);
	for (const req of found?.parts.values() ?? []) await found?.cache.delete(req);
}
