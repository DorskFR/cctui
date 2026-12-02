import { describe, expect, it } from 'vitest';
import { fakeCaches } from './share.fixture';
import { SHARE_CACHE, readShare, sharedPrompt, takeSharedFiles } from './share.logic';

const stashed = (body: string, name: string, type = 'text/plain') =>
	new Response(body, { headers: { 'content-type': type, 'x-share-name': encodeURIComponent(name) } });

describe('building the prompt from a share', () => {
	it('joins title, text and link with blank lines', () => {
		expect(sharedPrompt(['Bug', 'It crashes', 'https://x.test/1'])).toBe('Bug\n\nIt crashes\n\nhttps://x.test/1');
	});

	it('drops a part another part already contains, and blanks', () => {
		expect(sharedPrompt(['', 'see https://x.test/1', 'https://x.test/1'])).toBe('see https://x.test/1');
		expect(sharedPrompt(['Same', 'Same', null, undefined, '  '])).toBe('Same');
		expect(sharedPrompt([null, null, null])).toBe('');
	});

	it('reads the GET share params and accepts only a well-formed stash id', () => {
		const q = new URLSearchParams({ title: 'T', text: 'body', url: 'https://x.test', files: 'k3x9' });
		expect(readShare(q)).toEqual({ prompt: 'T\n\nbody\n\nhttps://x.test', stash: 'k3x9', lost: false });
		expect(readShare(new URLSearchParams('files=../etc')).stash).toBeNull();
		expect(readShare(new URLSearchParams('')).stash).toBeNull();
	});

	it('flags a share the server bounced because no service worker caught it', () => {
		expect(readShare(new URLSearchParams('lost=1'))).toEqual({ prompt: '', stash: null, lost: true });
		expect(readShare(new URLSearchParams('lost=yes')).lost).toBe(false);
	});
});

describe('taking the stashed files', () => {
	it('returns the stash in share order with names and types, then empties it', async () => {
		const { caches } = fakeCaches();
		const cache = await caches.open(SHARE_CACHE);
		await cache.put('/__share/abc/1', stashed('second', 'b.png', 'image/png'));
		await cache.put('/__share/abc/0', stashed('first', 'a file.txt'));
		await cache.put('/__share/other/0', stashed('stale', 'old.txt'));

		const files = await takeSharedFiles('abc', caches);
		expect(files.map((f) => [f.name, f.type])).toEqual([
			['a file.txt', 'text/plain'],
			['b.png', 'image/png']
		]);
		expect(await files[0].text()).toBe('first');
		expect(await caches.has(SHARE_CACHE)).toBe(false);
		expect(await takeSharedFiles('abc', caches)).toEqual([]);
	});

	it('returns nothing without a cache API', async () => {
		expect(await takeSharedFiles('abc', undefined)).toEqual([]);
	});
});
