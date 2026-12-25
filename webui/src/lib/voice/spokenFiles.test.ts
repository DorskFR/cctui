// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { SpokenFiles } from './spokenFiles';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

const file = (name: string, lastModified = 1) => new File(['x'], name, { lastModified });
const shot = file('shot.png');
const notes = file('notes.txt');
/** The same file as the store hands it back: another object. */
const again = () => file('shot.png');

let told: { session: string; id: string; files: string[] | null }[];
let staged: SpokenFiles;
const upload = vi.fn(async (files: File[]) => ({ paths: files.map((f) => `/up/${f.name}`) }));
const failed = vi.fn();
const field = { upload, failed };
const settle = async () => {
	for (let i = 0; i < 10; i++) await Promise.resolve();
};

beforeEach(() => {
	told = [];
	vi.clearAllMocks();
	staged = new SpokenFiles((session, id, files) => told.push({ session, id, files }));
});

describe('files attached while live voice runs', () => {
	it('are announced before they are uploaded, and leave the field with the message', async () => {
		const drop = vi.fn(() => true);
		staged.onGone(drop);
		staged.show('a', [shot, notes], false, field);
		expect(told).toMatchObject([{ session: 'a', files: null }]);
		await settle();
		expect(told[1]).toEqual({ session: 'a', id: told[0].id, files: ['/up/shot.png', '/up/notes.txt'] });
		staged.gone(told[0].id);
		expect(drop).toHaveBeenCalledWith('a', [shot, notes]);
	});

	it('are uploaded once, however often the field shows them', async () => {
		staged.show('a', [shot], false, field);
		await settle();
		staged.show('a', [again()], false, field);
		staged.show('a', [again()], false, { ...field });
		await settle();
		expect(told).toHaveLength(2);
		staged.show('a', [again(), notes], false, field);
		await settle();
		expect(upload.mock.calls.flat(2).map((f) => f.name)).toEqual(['shot.png', 'notes.txt']);
		expect(told.at(-1)?.files).toEqual(['/up/shot.png', '/up/notes.txt']);
	});

	it('are taken back when removed; a message that had them already still empties the field', async () => {
		const drop = vi.fn(() => true);
		staged.onGone(drop);
		staged.show('a', [shot], false, field);
		await settle();
		const { id } = told[0];
		staged.show('a', [], false, field);
		expect(told.at(-1)).toEqual({ session: 'a', id, files: [] });
		staged.show('a', [again()], false, field);
		staged.gone(id);
		expect(drop).toHaveBeenCalledTimes(1);
	});

	it('are waited for while a picture is made smaller, but not once its pane is closed', async () => {
		staged.show('a', [notes], true, field);
		expect(told.at(-1)?.files).toBeNull();
		expect(upload).not.toHaveBeenCalled();
		staged.left('a');
		await settle();
		expect(told.at(-1)?.files).toEqual(['/up/notes.txt']);
		staged.show('b', [], true, field);
		staged.left('b');
		expect(told.at(-1)).toMatchObject({ session: 'b', files: [] });
	});

	it('that cannot be uploaded stay in the field and are said once; the others go', async () => {
		upload.mockRejectedValueOnce(new Error('refused'));
		staged.show('a', [shot, notes], false, field);
		await settle();
		expect(failed).toHaveBeenCalledTimes(1);
		expect(told.at(-1)?.files).toEqual(['/up/notes.txt']);
		staged.show('a', [again(), notes], false, field);
		await settle();
		expect(upload).toHaveBeenCalledTimes(2);
		staged.show('a', [notes], false, field);
		staged.show('a', [shot, notes], false, field);
		await settle();
		expect(told.at(-1)?.files, 'attached anew, it is tried again').toEqual(['/up/shot.png', '/up/notes.txt']);
	});

	it('are announced anew to the next call, and still belong to the last message of the one before', async () => {
		const drop = vi.fn(() => true);
		staged.onGone(drop);
		staged.show('a', [shot], false, field);
		await settle();
		const { id } = told[0];
		staged.reset();
		staged.show('a', [shot], false, field);
		await settle();
		expect(told.at(-1)).toMatchObject({ session: 'a', files: ['/up/shot.png'] });
		expect(told.at(-1)?.id).not.toBe(id);
		expect(upload, 'the first upload may be gone by then').toHaveBeenCalledTimes(2);
		staged.gone(id);
		expect(drop).toHaveBeenCalledWith('a', [shot]);
	});

	it('are sent on when voice ends during the upload', async () => {
		let done: (v: { paths: string[] }) => void = () => {};
		upload.mockImplementationOnce(() => new Promise((r) => (done = r)));
		staged.show('a', [shot], false, field);
		done({ paths: ['/up/shot.png'] });
		await settle();
		expect(told.at(-1)?.files).toEqual(['/up/shot.png']);
	});

	it('leave the draft of a session nobody has open', async () => {
		staged.forget = vi.fn();
		staged.onGone((session) => session === 'b');
		staged.show('a', [shot], false, field);
		await settle();
		staged.gone(told[0].id);
		expect(staged.forget).toHaveBeenCalledWith('a', [shot]);
	});
});
