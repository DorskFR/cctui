export const SHARE_CACHE = 'cctui-share';
export const SHARE_STASH = '/__share/';

const STASH_ID = /^[a-z0-9]{1,32}$/;

export interface Share {
	prompt: string;
	stash: string | null;
	/** The share reached the server instead of the service worker. */
	lost: boolean;
}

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

export function readShare(params: Pick<URLSearchParams, 'get'>): Share {
	const stash = params.get('files');
	return {
		prompt: sharedPrompt([params.get('title'), params.get('text'), params.get('url')]),
		stash: stash && STASH_ID.test(stash) ? stash : null,
		lost: params.get('lost') === '1'
	};
}

function stashIndex(url: string, prefix: string): number | null {
	const path = new URL(url, 'http://x').pathname;
	if (!path.startsWith(prefix)) return null;
	const rest = path.slice(prefix.length);
	return /^\d+$/.test(rest) ? Number(rest) : null;
}

export async function takeSharedFiles(
	stash: string,
	store: CacheStorage | undefined = globalThis.caches
): Promise<File[]> {
	if (!store || !(await store.has(SHARE_CACHE))) return [];
	const cache = await store.open(SHARE_CACHE);
	const prefix = `${SHARE_STASH}${stash}/`;
	const found: { index: number; req: Request }[] = [];
	for (const req of await cache.keys()) {
		const index = stashIndex(req.url, prefix);
		if (index !== null) found.push({ index, req });
	}
	found.sort((a, b) => a.index - b.index);
	const files: File[] = [];
	for (const { index, req } of found) {
		const res = await cache.match(req);
		if (!res) continue;
		const name = decodeURIComponent(res.headers.get('x-share-name') ?? '') || `shared-${index + 1}`;
		const type = res.headers.get('content-type') ?? '';
		files.push(new File([await res.blob()], name, { type }));
	}
	await store.delete(SHARE_CACHE);
	return files;
}
