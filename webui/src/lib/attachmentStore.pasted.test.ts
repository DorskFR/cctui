import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { isMaskedPaste, maskedPaste } from './attachments';
import { attachmentStore } from './attachmentStore';

const db = vi.hoisted(() => new Map<string, { files: File[] }>());
// IndexedDB hands back copies of the files, never the objects that were stored.
vi.mock('idb-keyval', () => ({
	get: async (key: string) => db.get(key),
	set: async (key: string, rec: { files: File[] }) => {
		db.set(key, { ...rec, files: rec.files.map((f) => new File([f], f.name, { type: f.type })) });
	},
	del: async (key: string) => void db.delete(key),
	keys: async () => [...db.keys()]
}));

beforeEach(() => vi.stubGlobal('indexedDB', {}));
afterEach(() => vi.unstubAllGlobals());

it('still tells a masked paste from an attached file after a reload', async () => {
	const paste = maskedPaste('x'.repeat(2500), [], '') as File;
	const attached = new File(['x'], 'paste-7.txt', { type: 'text/plain' });
	await attachmentStore.set('draft', [paste, attached]);
	const { files } = await attachmentStore.get('draft');
	expect(files[0]).not.toBe(paste);
	expect(files.map((f) => [f.name, isMaskedPaste(f)])).toEqual([
		['paste-1.txt', true],
		['paste-7.txt', false]
	]);
});
