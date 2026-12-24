import { afterAll, afterEach, expect, it, vi } from 'vitest';
import { compressImage, needsImageCompression } from './compressImage';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));
afterEach(() => vi.unstubAllGlobals());

const LIMIT = 100;
const file = (size: number, name: string, type: string) => new File([new Uint8Array(size)], name, { type, lastModified: 7 });

// Only an image over the limit is made smaller, known by its type, or by its name when it has none.
it('knows what to compress', () => {
	const images = ['png', 'jpg', 'jpeg', 'webp', 'gif', 'bmp', 'avif', 'heic', 'heif', 'tif', 'tiff', 'JPG'];
	for (const size of [0, LIMIT, LIMIT + 1])
		for (const ending of [...images, 'pdf', 'pngx', ''])
			for (const type of ['', 'image/x', 'text/plain'])
				same([size, ending, type], needsImageCompression(file(size, `a.${ending}`, type), LIMIT), size > LIMIT && (type === 'image/x' || (type === '' && images.includes(ending))));
	same('no dot', needsImageCompression(file(LIMIT + 1, 'png', ''), LIMIT), false);
	settle();
});

// Quality goes down before size: three qualities at each of eight sizes, each three quarters of the
// one before, from at most 4096 on the longer side; the first that fits is the result. The image and
// the canvas are let go whatever happens. Every number of tries, for four shapes, and every failure.
it('tries quality, then size', async () => {
	for (const [w, h] of [[8192, 4096], [100, 50], [1, 9000], [4096, 4096]])
		for (let fits = 1; fits <= 25; fits++) {
			const log = browser(w, h, (n) => new Blob([new Uint8Array(n < fits ? LIMIT + 1 : LIMIT)], { type: 'image/jpeg' }));
			const got = await compressImage(file(LIMIT + 1, 'a.b.png', 'image/png'), LIMIT).catch((e: Error) => e);
			const tries = Math.min(fits, 24);
			const side = (n: number, i: number) => Math.max(1, Math.round(n * Math.min(1, 4096 / Math.max(w, h)) * 0.75 ** Math.floor(i / 3)));
			same([w, h, fits], log.tries, Array.from({ length: tries }, (_, i) => [side(w, i), side(h, i), [0.92, 0.85, 0.75][i % 3]]));
			same([w, h, fits], got instanceof File ? [got.name, got.type, got.size, got.lastModified] : got.message,
				fits > 24 ? 'Image still exceeds attachment limit' : ['a.b.jpg', 'image/jpeg', LIMIT, 7]);
			const sizes = Array.from({ length: Math.ceil(tries / 3) }, (_, i) => [0, 0, side(w, 3 * i), side(h, 3 * i)]);
			same([w, h, fits], log.drawn, sizes.flatMap((size) => [size, size]));
			same([w, h, fits], [log.open, log.canvas.width, log.canvas.height], [0, 0, 0]);
		}
	const fail = async (why: string, w: number, blob: () => Blob | null, broken = '') => {
		const log = browser(w, 10, blob, broken);
		same(why, await compressImage(file(LIMIT + 1, '.png', 'image/png'), LIMIT).then((f) => f.name, (e: Error) => e.message), why);
		same(why, log.open, 0);
	};
	const jpeg = () => new Blob([], { type: 'image/jpeg' });
	await fail('image.jpg', 10, jpeg);
	await fail('Invalid image dimensions', 0, jpeg);
	await fail('JPEG encoding failed', 10, () => null);
	await fail('JPEG encoding unavailable', 10, () => new Blob([], { type: 'image/png' }));
	await fail('Canvas unavailable', 10, jpeg, 'canvas');
	await fail('Unsupported image', 10, jpeg, 'image');
	const small = file(LIMIT, 'a.png', 'image/png');
	same('small enough', (await compressImage(small, LIMIT)) === small, true);
	settle();
});

/** A browser whose nth encoding gives `encode(n)`. */
function browser(naturalWidth: number, naturalHeight: number, encode: (n: number) => Blob | null, broken = '') {
	const log = { open: 0, tries: [] as number[][], drawn: [] as number[][], canvas: { width: 1, height: 1 } };
	const canvas = Object.assign(log.canvas, {
		getContext: () => (broken === 'canvas' ? null : { fillRect: (...a: number[]) => void log.drawn.push(a), drawImage: (_: unknown, ...a: number[]) => void log.drawn.push(a) }),
		toBlob: (done: (b: Blob | null) => void, _type: string, quality: number) => {
			log.tries.push([canvas.width, canvas.height, quality]);
			done(encode(log.tries.length));
		}
	});
	vi.stubGlobal('document', { createElement: () => canvas });
	vi.stubGlobal('Image', class {
		naturalWidth = naturalWidth;
		naturalHeight = naturalHeight;
		decode = async () => {
			if (broken === 'image') throw new Error('Unsupported image');
		};
	});
	vi.stubGlobal('URL', { createObjectURL: () => `blob:${++log.open}`, revokeObjectURL: () => void log.open-- });
	return log;
}
