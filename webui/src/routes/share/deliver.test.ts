// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { attachmentStore } from '#lib/attachmentStore.ts';
import { composerKey, drafts } from '#lib/drafts.ts';
import { putIntoDraft } from './deliver';

const KEY = composerKey('s1');
const file = (name: string, body = 'x') => new File([body], name, { type: 'text/plain' });
const stored = async () => (await attachmentStore.get(KEY)).files.map((f) => f.name);

describe('putting a share into the draft of a session', () => {
	beforeEach(async () => {
		vi.restoreAllMocks();
		localStorage.clear();
		await attachmentStore.clear(KEY);
	});

	it('adds text and files after what is typed there', async () => {
		drafts.set(KEY, 'half typed');
		expect(await putIntoDraft('s1', 'look', [file('a.png')], true)).toBeNull();
		expect(drafts.get(KEY)).toMatch(/^half typed\n\nlook\s+\[a\.png\]$/);
		expect(await stored()).toEqual(['a.png']);
	});

	it('renames a file whose name the draft already has, and marks it by the new name', async () => {
		await putIntoDraft('s1', '', [file('image.jpg', 'old')], true);
		await putIntoDraft('s1', '', [file('image.jpg', 'new')], true);
		expect(drafts.get(KEY)).toBe('[image.jpg] [image-2.jpg]');
		const { files } = await attachmentStore.get(KEY);
		expect(await Promise.all(files.map((f) => f.text()))).toEqual(['old', 'new']);
	});

	it('leaves the draft alone and says why when it is too much', async () => {
		drafts.set(KEY, 'half typed');
		const many = Array.from({ length: 11 }, (_, i) => file(`${i}.txt`));
		expect(await putIntoDraft('s1', 'look', many, true)).toEqual(expect.any(String));
		expect([drafts.get(KEY), await stored()]).toEqual(['half typed', []]);
	});

	it('takes everything back when the device keeps no files', async () => {
		drafts.set(KEY, 'half typed');
		vi.spyOn(attachmentStore, 'get').mockResolvedValue({ files: [], missing: [] });
		expect(await putIntoDraft('s1', 'look', [file('a.png')], true)).toEqual(expect.any(String));
		expect(drafts.get(KEY)).toBe('half typed');
	});

	it('makes a long text a file only where files are taken', async () => {
		const long = 'word '.repeat(4000);
		await putIntoDraft('s1', long, [], false);
		expect(drafts.get(KEY)).toContain(long.trim());
		drafts.clear(KEY);
		await putIntoDraft('s1', long, [], true);
		expect(await stored()).toEqual(['paste-1.txt']);
	});
});
