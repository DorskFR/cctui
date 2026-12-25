import { afterAll, expect, it } from 'vitest';
import { parseResultImages, renderResultImages, resultDisplayText, resultImageLabel } from './resultImages';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 10) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

/** Every sequence of up to `upto` blocks. */
function sequences<T>(blocks: readonly T[], upto: number): T[][] {
	const out: T[][] = [[]];
	for (let from = 0, n = 0; n < upto; n++) {
		const end = out.length;
		for (; from < end; from++) for (const b of blocks) out.push([...out[from], b]);
	}
	return out;
}

const HASH = 'ab'.repeat(32);
const image = (source: unknown) => ({ type: 'image', source });
const blob = (over: object = {}) => image({ type: 'cctui-blob', blob_id: HASH, size: 2048, media_type: 'image/png', ...over });
const inline = (data: unknown, media_type: unknown = 'image/png') => image({ type: 'base64', media_type, data });

type Block = { raw: unknown; text?: string; label?: string; drawn?: boolean };
/** Blocks with what they show: a text, or the label of an image that is drawn or not. The last four are none of ours. */
const BLOCKS: Block[] = [
	{ raw: { type: 'text', text: 'one\né' }, text: 'one\né' },
	{ raw: { type: 'text', text: '[{"type":"image"}]' }, text: '[{"type":"image"}]' },
	{ raw: blob(), label: '[image image/png 2 KB]', drawn: true },
	{ raw: blob({ encoding: 'base64', media_type: null }), label: '[image image 2 KB, unreadable]' },
	{ raw: inline('QUJD'), label: '[image image/png 3 B]', drawn: true },
	{ raw: inline('PHN2Zz4=', 'image/svg+xml'), label: '[image image/svg+xml, unreadable]' },
	{ raw: { type: 'resource', text: 'x' } },
	{ raw: 'text' },
	{ raw: null },
	{ raw: blob({ blob_id: `../${HASH}` }) }
];

// A result made of texts and images shows every text, draws every image it can and labels the rest; one
// other block and it is shown as it is. Every sequence of up to four of ten blocks.
it('takes a result apart without losing a block', () => {
	for (const blocks of sequences(BLOCKS, 4)) {
		const raw = JSON.stringify(blocks.map((b) => b.raw));
		const texts = blocks.flatMap((b) => (b.text === undefined ? [] : [b.text]));
		const labels = blocks.flatMap((b) => (b.label === undefined ? [] : [b]));
		const ours = blocks.length > 0 && texts.length + labels.length === blocks.length;
		const got = parseResultImages(raw);
		const beside = labels.filter((b) => !texts.length || !b.drawn).map((b) => b.label);
		same(raw, got && [got.text, got.images.map(resultImageLabel)], ours ? [[...texts, ...beside].join('\n\n'), labels.filter((b) => b.drawn).map((b) => b.label)] : null);
		same(raw, resultDisplayText(raw), ours ? [...texts, ...labels.map((b) => b.label)].join('\n\n') : raw);
	}
	settle();
});

// Text that only looks like a result stays as it is: a whole one cut at any place, or with something after
// it. Space before it doesn't matter.
it('leaves other text alone', () => {
	const raw = JSON.stringify(BLOCKS.slice(0, 6).map((b) => b.raw));
	for (let cut = 0; cut < raw.length; cut++) same(cut, resultDisplayText(raw.slice(0, cut)), raw.slice(0, cut));
	for (const text of [`${raw}x`, `x${raw}`, `{"content":${raw}}`, '[]', '["type"]', '{"type":"text","text":"a"}', '[{"type":"text"}]', '[{"type":"text","text":7}]', '[{"type":"image"}]', '[[{"type":"text","text":"a"}]]']) same(text, resultDisplayText(text), text);
	for (const space of ['\n', '  \t', '\r\n']) same(space, parseResultImages(space + raw + space), parseResultImages(raw));
	settle();
});

// The label tells the size of the image, with or without the padding base64 may drop, and data no browser
// can read is not drawn. Images of 1 to 1500 bytes, every way to pad them, every length of text to 64.
it('measures the inline data', () => {
	const label = (data: string) => parseResultImages(JSON.stringify([inline(data)]))?.labelled;
	for (let n = 1; n <= 1500; n++) {
		const data = Buffer.alloc(n, 0xfb).toString('base64');
		const size = n < 1024 ? `${n} B` : '1 KB';
		same([n, 'padded'], label(data), `[image image/png ${size}]`);
		same([n, 'bare'], label(data.replace(/=+$/, '')), `[image image/png ${size}]`);
		for (const bad of [`${data}=`, `${data}==`, `${data}A=`]) same([n, bad.slice(-4)], label(bad), '[image image/png, unreadable]');
	}
	for (let n = 0; n <= 64; n++) same(n, label('A'.repeat(n)), n === 0 || n % 4 === 1 ? '[image image/png, unreadable]' : `[image image/png ${Math.floor((n * 6) / 8)} B]`);
	for (const bad of ['QUJD[REDACTED:x]QUJD', 'QU JD', 'QUJ-', '=', 'é', '=QUJ', 'Q=JD', '"><script>']) same(bad, label(bad), '[image image/png, unreadable]');
	settle();
});

// Only the four raster types are drawn from the text itself, and nothing in a block or a session id breaks
// out of the tag. Every pair of a source and a session id.
it('draws nothing that can run', () => {
	for (const type of ['image/png', 'image/jpeg', 'image/gif', 'image/webp']) same(type, parseResultImages(JSON.stringify([inline('QUJD', type)]))?.images.length, 1);
	for (const type of ['image/svg+xml', 'text/html', 'image/png;x', 'IMAGE/PNG', '', null, 7, '"><img onerror=x>']) same(type, parseResultImages(JSON.stringify([inline('QUJD', type)]))?.images.length, 0);
	for (const id of ['x', HASH.slice(1), `${HASH}a`, HASH.toUpperCase(), `${HASH}\n`, null, 7]) same(id, parseResultImages(JSON.stringify([blob({ blob_id: id })])), null);
	for (const media_type of ['image/png', '"><script>x', "' onerror='x", null, 7]) for (const session of ['s1', 'a/b', '"><script>', "'&", 'é']) {
		const images = parseResultImages(JSON.stringify([blob({ media_type }), inline('QUJD')]))?.images ?? [];
		const html = renderResultImages(images, session);
		const src = `/api/v1/sessions/${encodeURIComponent(session).replace(/'/g, '&#39;')}/blobs/${HASH}`;
		same([media_type, session], html.match(/<[a-z]+/g), ['<img', '<img']);
		same([media_type, session], [...html.matchAll(/ (src|data-lightbox)="([^"]*)"/g)].map((x) => x[2]), [src, src, 'data:image/png;base64,QUJD', 'data:image/png;base64,QUJD']);
		same([media_type, session], html.replace(/ [a-z-]+="[^"]*"/g, ''), '<img /><img />');
	}
	settle();
});
