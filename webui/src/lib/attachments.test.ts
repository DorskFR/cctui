import { describe, expect, it } from 'vitest';
import {
	appendFileTokens,
	attachFiles,
	expandFileToken,
	insertTokens,
	supportsAttachments,
	legacyMarkersToNames,
	removeFileToken,
	DEFAULT_UPLOAD_CAPS,
	extForType,
	fileCapError,
	isHeic,
	isMaskedPaste,
	normalizePicked,
	makeClipboardFiles,
	mergeFiles,
	mergeFilesRenamed,
	nextPasteIndex,
	maskedPaste,
	maskedPasteText,
	PASTE_MASK_CHARS,
	prefixImageTokens,
	rewriteFileTokens
} from './attachments';

const f = (name: string) => new File(['x'], name, { type: 'text/plain' });

describe('appendFileTokens', () => {
	it('appends a bracketed token per file to empty text', () => {
		expect(appendFileTokens('', [f('a.png'), f('b.csv')])).toBe('[a.png] [b.csv]');
	});

	it('separates from existing text with a space', () => {
		expect(appendFileTokens('see this:', [f('a.png')])).toBe('see this: [a.png]');
	});

	it('does not double a trailing space or newline', () => {
		expect(appendFileTokens('line one\n', [f('a.png')])).toBe('line one\n[a.png]');
		expect(appendFileTokens('word ', [f('a.png')])).toBe('word [a.png]');
	});

	it('skips names already referenced in the text', () => {
		expect(appendFileTokens('about [a.png] here', [f('a.png'), f('b.csv')])).toBe(
			'about [a.png] here [b.csv]'
		);
	});

	it('is idempotent on a re-pick of the same file', () => {
		const once = appendFileTokens('', [f('a.png')]);
		expect(appendFileTokens(once, [f('a.png')])).toBe(once);
	});
});

describe('mergeFiles', () => {
	it('keeps distinct names in order', () => {
		expect(mergeFiles([f('a.txt')], [f('b.txt')]).map((x) => x.name)).toEqual(['a.txt', 'b.txt']);
	});

	it('renames a duplicate instead of replacing it', () => {
		const { files, added } = mergeFilesRenamed([f('a.txt')], [f('a.txt')]);
		expect(files.map((x) => x.name)).toEqual(['a.txt', 'a-2.txt']);
		expect(added.map((x) => x.name)).toEqual(['a-2.txt']);
	});

	it('skips suffixes already taken, including within one batch', () => {
		const out = mergeFiles([f('a.txt'), f('a-2.txt')], [f('a.txt'), f('a.txt'), f('noext')]);
		expect(out.map((x) => x.name)).toEqual(['a.txt', 'a-2.txt', 'a-3.txt', 'a-4.txt', 'noext']);
		expect(mergeFiles([f('noext')], [f('noext')]).map((x) => x.name)).toEqual(['noext', 'noext-2']);
	});
});

describe('attachFiles', () => {
	it('rewrites the token to the renamed file', () => {
		const { files, text } = attachFiles([f('a.txt')], '[a.txt]', [f('a.txt')], 'name');
		expect(files.map((x) => x.name)).toEqual(['a.txt', 'a-2.txt']);
		expect(text).toBe('[a.txt] [a-2.txt]');
	});

	it('leaves the text untouched when not tokenizing', () => {
		const { files, text } = attachFiles([], 'hello', [f('a.txt'), f('b.txt')], false);
		expect(files.map((x) => x.name)).toEqual(['a.txt', 'b.txt']);
		expect(text).toBe('hello');
	});
});

describe('file name tokens', () => {
	it('marks each attached file with its name at the caret', () => {
		const shots = [1, 2].map((i) => f(`Screenshot 2026-10-02 at 11.3${i}.22.png`));
		const { files, text, caret } = attachFiles([], 'before after', shots, 'name', 6);
		expect(files).toHaveLength(2);
		const tokens = '[Screenshot 2026-10-02 at 11.31.22.png] [Screenshot 2026-10-02 at 11.32.22.png]';
		expect(text).toBe(`before ${tokens} after`);
		expect(caret).toBe(`before ${tokens}`.length);
	});

	it('names a renamed duplicate by its new name and appends without a caret', () => {
		const { text } = attachFiles([f('a.png')], 'see [a.png]', [f('a.png')]);
		expect(text).toBe('see [a.png] [a-2.png]');
	});

	it("drops a removed file's token and leaves the others", () => {
		expect(removeFileToken('a [x.png] b [y.png]', 'x.png')).toBe('a b [y.png]');
		expect(removeFileToken('[x.png] text', 'x.png')).toBe('text');
	});

	it("turns an older draft's numbered markers into names", () => {
		expect(legacyMarkersToNames('second [#2] then [📎1]', ['a.png', 'b.png'])).toBe(
			'second [b.png] then [a.png]'
		);
		expect(legacyMarkersToNames('stray [#9] here', ['a.png'])).toBe('stray here');
	});
});

describe('insertTokens', () => {
	it('pads the tokens off the words around the caret', () => {
		expect(insertTokens('ab', ['[t]'], 1)).toEqual({ text: 'a [t] b', caret: 5 });
		expect(insertTokens('a ', ['[t]'], 2)).toEqual({ text: 'a [t]', caret: 5 });
		expect(insertTokens('', ['[t]', '[u]'])).toEqual({ text: '[t] [u]', caret: 7 });
	});
});

describe('maskedPaste', () => {
	it('collapses a long paste into the next paste-N.txt', async () => {
		const text = 'y'.repeat(PASTE_MASK_CHARS);
		const file = maskedPaste(text, [f('paste-1.txt')], '');
		expect(file?.name).toBe('paste-2.txt');
		expect(file?.type).toBe('text/plain');
		expect(await file?.text()).toBe(text);
	});

	it('leaves a short or empty paste alone', () => {
		expect(maskedPaste('y'.repeat(PASTE_MASK_CHARS - 1), [], '')).toBeNull();
		expect(maskedPaste('', [], '')).toBeNull();
	});
});

describe('nextPasteIndex', () => {
	const paste = (files: File[], text: string) => {
		const name = `paste-${nextPasteIndex(files, text)}.txt`;
		return attachFiles(files, text, [f(name)], 'name');
	};

	it('numbers consecutive pastes paste-1, paste-2', () => {
		const a = paste([], '');
		const b = paste(a.files, a.text);
		expect(b.files.map((x) => x.name)).toEqual(['paste-1.txt', 'paste-2.txt']);
		expect(b.text).toBe('[paste-1.txt] [paste-2.txt]');
	});

	it('continues from tokens in the draft after a remount with no attachments', () => {
		expect(nextPasteIndex([], 'notes [paste-1.txt] more')).toBe(2);
		expect(paste([], '[paste-3.txt] [paste-1.txt]').text).toBe(
			'[paste-3.txt] [paste-1.txt] [paste-4.txt]'
		);
	});

	it('ignores non-paste names', () => {
		expect(nextPasteIndex([f('clipboard-7.png'), f('mypaste-2.txt')], '')).toBe(1);
	});

	it('skips names the session already staged', () => {
		expect(nextPasteIndex([], '', ['paste-1.txt'])).toBe(2);
		expect(nextPasteIndex([], '', ['paste-1.txt', 'paste-1-1.txt', 'shot.png'])).toBe(2);
		expect(nextPasteIndex([f('paste-4.txt')], '', ['paste-2.txt'])).toBe(5);
	});
});

describe('rewriteFileTokens', () => {
	it('points a token at the name staging returned', () => {
		const text = 'look\n\n[paste-1.txt]\n\nplease';
		const out = rewriteFileTokens(text, [f('paste-1.txt')], [
			'/tmp/cctui-uploads/s/paste-1-1.txt'
		]);
		expect(out).toBe('look\n\n[paste-1-1.txt]\n\nplease');
	});

	it('rewrites every occurrence and leaves unrenamed files alone', () => {
		const files = [f('paste-1.txt'), f('shot.png')];
		const paths = ['/tmp/cctui-uploads/s/paste-1-2.txt', '/tmp/cctui-uploads/s/shot.png'];
		expect(rewriteFileTokens('[paste-1.txt] a [shot.png] b [paste-1.txt]', files, paths)).toBe(
			'[paste-1-2.txt] a [shot.png] b [paste-1-2.txt]'
		);
	});

	it('leaves the text untouched when nothing was staged', () => {
		expect(rewriteFileTokens('[paste-1.txt]', [], [])).toBe('[paste-1.txt]');
	});
});

describe('extForType', () => {
	it('maps known MIME types', () => {
		expect(extForType('image/png')).toBe('png');
		expect(extForType('application/pdf')).toBe('pdf');
	});
	it('falls back to the sanitised subtype, then bin', () => {
		expect(extForType('text/x-log; charset=utf-8')).toBe('xlog');
		expect(extForType('')).toBe('bin');
	});
});

describe('makeClipboardFiles', () => {
	const item = (file: File | null, kind = 'file') =>
		({ kind, getAsFile: () => file }) as unknown as DataTransferItem;
	const dt = (items: DataTransferItem[], files: File[] = []) =>
		({ items, files }) as unknown as DataTransfer;

	it('names nameless blobs uniquely per surface', () => {
		const fromClipboard = makeClipboardFiles();
		const blob = new File(['x'], '', { type: 'image/png' });
		const a = fromClipboard(dt([item(blob)]));
		const b = fromClipboard(dt([item(blob)]));
		expect(a.map((f) => f.name)).toEqual(['clipboard-1.png']);
		expect(b.map((f) => f.name)).toEqual(['clipboard-2.png']);
	});

	it('keeps named files and ignores string items', () => {
		const fromClipboard = makeClipboardFiles();
		const named = new File(['x'], 'shot.png', { type: 'image/png' });
		const out = fromClipboard(dt([item(null, 'string'), item(named)]));
		expect(out).toEqual([named]);
	});

	it('falls back to .files when items carry no file', () => {
		const fromClipboard = makeClipboardFiles();
		const f = new File(['x'], 'a.txt', { type: 'text/plain' });
		expect(fromClipboard(dt([item(null, 'string')], [f]))).toEqual([f]);
	});
});

describe('fileCapError', () => {
	const sized = (name: string, size: number) =>
		new File([new Uint8Array(size)], name, { type: 'application/octet-stream' });
	const caps = { max_files: 2, max_file_bytes: 1024, max_total_bytes: 1536 };

	it('accepts a list inside the injected caps', () => {
		expect(fileCapError([sized('a', 1024), sized('b', 512)], caps)).toBe('');
	});

	it('reports the injected per-file cap, not the built-in one', () => {
		const msg = fileCapError([sized('a', 1025)], caps);
		expect(msg).toContain('per-file cap');
		expect(msg).toContain('1 KB');
		expect(fileCapError([sized('a', 1025)])).toBe('');
	});

	it('reports the injected count cap', () => {
		expect(fileCapError([sized('a', 1), sized('b', 1), sized('c', 1)], caps)).toBe(
			'Too many files (max 2)'
		);
	});

	it('reports the injected total cap', () => {
		expect(fileCapError([sized('a', 1024), sized('b', 1024)], caps)).toContain('total cap');
	});

	it('falls back to the built-in caps when none are injected', () => {
		expect(DEFAULT_UPLOAD_CAPS).toEqual({
			max_files: 10,
			max_file_bytes: 5 * 1024 * 1024,
			max_total_bytes: 20 * 1024 * 1024
		});
		expect(fileCapError([sized('a', 5 * 1024 * 1024 + 1)])).toContain('5.0 MB per-file cap');
		expect(fileCapError(Array.from({ length: 11 }, (_, i) => sized(String(i), 1)))).toBe(
			'Too many files (max 10)'
		);
	});
});

describe('prefixImageTokens', () => {
	const img = (name: string) => new File(['x'], name, { type: 'image/png' });

	it('leads the body with the staged name of each image', () => {
		const files = [img('Screenshot 1.png'), img('b.png'), f('notes.txt')];
		const paths = ['/tmp/u/s/Screenshot 1.png', '/tmp/u/s/b-1.png', '/tmp/u/s/notes.txt'];
		expect(prefixImageTokens('look', files, paths)).toBe('[Screenshot 1.png] [b-1.png]\nlook');
		expect(prefixImageTokens('', files, paths)).toBe('[Screenshot 1.png] [b-1.png]');
	});

	it('skips names the leading run already carries, not ones later in the prose', () => {
		const files = [img('a.png'), img('b.png')];
		const paths = ['/tmp/a.png', '/tmp/b.png'];
		expect(prefixImageTokens('[a.png] see [b.png]', files, paths)).toBe('[b.png]\n[a.png] see [b.png]');
		expect(prefixImageTokens('[a.png] [b.png] hi', files, paths)).toBe('[a.png] [b.png] hi');
	});

	it('leaves a body without images untouched', () => {
		expect(prefixImageTokens('hi', [f('a.txt')], ['/tmp/a.txt'])).toBe('hi');
	});
});

describe('supportsAttachments', () => {
	it('accepts every staging harness and refuses unknown ones', () => {
		for (const a of ['claude-code', 'codex', 'opencode', 'gemini'])
			expect(supportsAttachments(a)).toBe(true);
		expect(supportsAttachments('kilo')).toBe(false);
		expect(supportsAttachments(null)).toBe(false);
	});
});

describe('a masked paste put back as text', () => {
	const expand = (marked: string) => {
		const at = marked.indexOf('|');
		const out = expandFileToken(
			marked.replace('|', ''),
			'paste-1.txt',
			'A\nB',
			at === -1 ? undefined : at
		);
		return `${out.text.slice(0, out.caret)}|${out.text.slice(out.caret)}`;
	};

	it('replaces the token the caret touches, keeping the spacing around it', () => {
		expect(expand('ab [paste-1.txt]| cd')).toBe('ab A\nB| cd');
		expect(expand('ab |[paste-1.txt] cd')).toBe('ab A\nB| cd');
		expect(expand('[paste-1.txt]')).toBe('A\nB|');
	});

	it('inserts at a caret elsewhere and drops the token, apart from the words around', () => {
		expect(expand('one| two [paste-1.txt] three')).toBe('one A\nB| two three');
		expect(expand('[paste-1.txt] sum this up|')).toBe('sum this up A\nB|');
	});

	it('goes to the end without a caret, token or not', () => {
		expect(expand('one\n')).toBe('one\nA\nB|');
		expect(expand('')).toBe('A\nB|');
	});

	it('leaves a token the pasted text itself holds', () => {
		expect(expandFileToken('[paste-1.txt]', 'paste-1.txt', 'x [paste-1.txt]').text).toBe(
			'x [paste-1.txt]'
		);
	});

	it('reads the text back with line breaks as a field holds them', async () => {
		const text = `\uFEFFé\r\n\tend ${'x'.repeat(PASTE_MASK_CHARS)} \n`;
		const file = maskedPaste(text, [], '') as File;
		expect(await maskedPasteText(file)).toBe(text.replace('\r\n', '\n'));
	});

	it('knows a masked paste from an attached file, through a rename', () => {
		const paste = maskedPaste('x'.repeat(PASTE_MASK_CHARS), [], '') as File;
		const { added } = mergeFilesRenamed([f('paste-1.txt')], [paste, f('paste-1.txt')]);
		expect(added.map((x) => [x.name, isMaskedPaste(x)])).toEqual([
			['paste-1-2.txt', true],
			['paste-1-3.txt', false]
		]);
	});
});

describe('normalizePicked', () => {
	const pick = (name: string, type: string) => new File(['x'], name, { type });

	it('types a camera JPEG that arrives with an empty MIME type', () => {
		const f = normalizePicked(pick('IMG_20261117.JPG', ''));
		expect([f.name, f.type, f.size]).toEqual(['IMG_20261117.JPG', 'image/jpeg', 1]);
	});

	it('keeps a HEIC capture and recognises it', () => {
		const typed = pick('IMG_0001.HEIC', 'image/heic');
		expect(normalizePicked(typed)).toBe(typed);
		expect(isHeic(typed)).toBe(true);
		const untyped = normalizePicked(pick('IMG_0002.heic', ''));
		expect(untyped.type).toBe('image/heic');
		expect(isHeic(pick('IMG_0003.heif', ''))).toBe(true);
		expect(isHeic(pick('a.jpg', 'image/jpeg'))).toBe(false);
	});

	it('names a nameless capture', () => {
		expect(normalizePicked(pick('', 'image/jpeg')).name).toBe('photo.jpg');
		expect(normalizePicked(pick('', '')).name).toBe('file.bin');
	});

	it('leaves an unknown extension untyped', () => {
		expect(normalizePicked(pick('notes.xyz', '')).type).toBe('');
	});
});
