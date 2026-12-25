import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Doc } from '../src/lib/docs.server.ts';
import { oneTypo, search, sectionsOf } from '../src/lib/search.ts';

const doc = (slug: string, title: string, blocks: Doc['blocks']): Doc => ({
	slug,
	title,
	description: `About ${title.toLowerCase()}.`,
	blocks
});
const heading = (text: string) =>
	({ kind: 'heading', level: 2, id: text.toLowerCase().replace(/ /g, '-'), text }) as const;
const text = (html: string) => ({ kind: 'text', html }) as const;

const index = [
	...sectionsOf(
		doc('install', 'Install', [
			text('<p>Docker runs the server. A backup is wise.</p>'),
			heading('Back up'),
			text('<ul><li>Keep the <strong>database</strong> &amp; the key.</li><li>Then restore it.</li></ul>'),
			{ kind: 'code', code: 'make local/up\ncp deploy/local/.env cctui.env' }
		]),
		'/cctui/install/'
	),
	...sectionsOf(
		doc('rooms', 'Rooms', [
			text('<p>Sessions talk to each other.</p>'),
			heading('Permissions'),
			text('<p>Who may enter the database of rooms.</p>')
		]),
		'/cctui/rooms/'
	)
];
const found = (query: string) => search(index, query).map((result) => result.href);
const marked = (query: string) =>
	search(index, query)[0].excerpt.filter((part) => part.hit).map((part) => part.text);

test('the index has a section per page start and heading, as plain lines, with the base path', () => {
	assert.deepEqual(
		index.map((section) => section.href),
		['/cctui/install/', '/cctui/install/#back-up', '/cctui/rooms/', '/cctui/rooms/#permissions']
	);
	assert.deepEqual(index[1].text, [
		'Keep the database & the key.',
		'Then restore it.',
		'make local/up',
		'cp deploy/local/.env cctui.env'
	]);
});

test('every word must match, in any order and by its beginning', () => {
	assert.deepEqual(found('key database'), ['/cctui/install/#back-up']);
	assert.deepEqual(found('datab ke'), ['/cctui/install/#back-up']);
	assert.deepEqual(found('database zebra'), []);
	assert.deepEqual(found('  '), []);
	assert.deepEqual(found('?!'), []);
});

test('a word of two letters does not mark longer words that begin with it', () => {
	const up = sectionsOf(doc('x', 'X', [text('<p>Upload it. Then back it up.</p>')]), '/x/');
	assert.deepEqual(
		search(up, 'up')[0].excerpt.filter((part) => part.hit).map((part) => part.text),
		['up']
	);
	assert.ok(found('se').length);
});

test('a heading or a title counts more than the text', () => {
	assert.equal(found('rooms')[0], '/cctui/rooms/');
	assert.equal(found('install')[0], '/cctui/install/');
	assert.deepEqual(found('back'), ['/cctui/install/#back-up', '/cctui/install/']);
});

test('the title of the page helps to find a section, but does not find it alone', () => {
	assert.deepEqual(found('rooms permissions'), ['/cctui/rooms/#permissions']);
	assert.deepEqual(found('install'), ['/cctui/install/']);
});

test('one typing mistake is forgiven, and only when nothing matches as written', () => {
	assert.equal(found('permisions')[0], '/cctui/rooms/#permissions');
	assert.equal(found('databsae').length, 2);
	assert.equal(found('dokcer')[0], '/cctui/install/');
	assert.deepEqual(found('kye'), []);
	assert.ok(oneTypo('room', 'rooms') && oneTypo('romo', 'room') && !oneTypo('romos', 'broom'));
});

test('the excerpt is the sentence with the words, and marks them', () => {
	const [result] = search(index, 'restore');
	assert.equal(result.excerpt.map((part) => part.text).join(''), 'Then restore it.');
	assert.deepEqual(marked('restore'), ['restore']);
	assert.deepEqual(marked('datab key'), ['database', 'key']);
	assert.deepEqual(search(index, 'back up')[0].heading, [
		{ text: 'Back', hit: true },
		{ text: ' ', hit: false },
		{ text: 'up', hit: true }
	]);
});

test('a long sentence is cut around the word', () => {
	const long = `${'before '.repeat(60)}needle ${'after '.repeat(60)}`.trim();
	const [result] = search(sectionsOf(doc('x', 'X', [text(long)]), '/x/'), 'needle');
	const shown = result.excerpt.map((part) => part.text).join('');
	assert.ok(shown.length < 160 && shown.includes('needle') && /^… .* …$/.test(shown), shown);
});
