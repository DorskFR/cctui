import { describe, expect, it } from 'vitest';
import { fakeCaches } from './share.fixture';
import { NOTHING_STASHED, SHARE_CACHE, dropStash, promptOf, readShare, readStash, sharedPrompt } from './share.logic';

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
		const share = readShare(new URLSearchParams({ title: 'T', text: 'body', url: 'https://x.test', files: 'k3x9' }));
		expect([share.stash, share.lost]).toEqual(['k3x9', false]);
		expect(promptOf(share, NOTHING_STASHED)).toBe('T\n\nbody\n\nhttps://x.test');
		expect(readShare(new URLSearchParams('files=../etc')).stash).toBeNull();
		expect(readShare(new URLSearchParams('')).stash).toBeNull();
	});

	it('flags a share that did not get through', () => {
		expect(readShare(new URLSearchParams('lost=1')).lost).toBe(true);
		expect(readShare(new URLSearchParams('lost=yes')).lost).toBe(false);
	});
});

describe('the stash of a share', () => {
	it('gives files in share order with names and types, and stays until it is dropped', async () => {
		const { caches } = fakeCaches();
		const cache = await caches.open(SHARE_CACHE);
		await cache.put('/__share/abc/1', stashed('second', 'b.png', 'image/png'));
		await cache.put('/__share/abc/0', stashed('first', 'a file.txt'));
		await cache.put('/__share/abc/target', new Response('s-1'));
		await cache.put('/__share/other/0', stashed('stale', 'old.txt'));

		const found = await readStash('abc', caches);
		expect(found?.files.map((f) => [f.name, f.type])).toEqual([
			['a file.txt', 'text/plain'],
			['b.png', 'image/png']
		]);
		expect(await found?.files[0].text()).toBe('first');
		expect(found?.target).toBe('s-1');
		expect((await readStash('abc', caches))?.files).toHaveLength(2);
		await dropStash('abc', caches);
		expect(await readStash('abc', caches)).toBeNull();
		expect((await readStash('other', caches))?.files).toHaveLength(1);
	});

	it('takes only a well-formed session id', async () => {
		const { caches } = fakeCaches();
		await (await caches.open(SHARE_CACHE)).put('/__share/abc/target', new Response('../settings'));
		expect((await readStash('abc', caches))?.target).toBeNull();
	});

	it('is nothing without a cache API', async () => {
		expect(await readStash('abc', undefined)).toBeNull();
	});
});
