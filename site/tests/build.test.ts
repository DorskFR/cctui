/** Checks the result of `npm run build`, for a site with and without a base path. */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { ORDER } from '../src/lib/nav.ts';
import { search, type Section } from '../src/lib/search.ts';

const file = (path: string) => readFileSync(new URL(`../build/${path}`, import.meta.url), 'utf8');
const base = file('index.html').match(/<a class="brand[^"]*" href="([^"]*)\/"/)?.[1] ?? '';
const index: Section[] = JSON.parse(file('search.json'));

test('every entry leads to a page and a heading that exist, below the base path', () => {
	assert.equal(index.filter((section) => !section.heading).length, ORDER.length);
	for (const { href } of index) {
		assert.ok(href.startsWith(`${base}/`), href);
		const [path, id] = href.slice(base.length + 1).split('#');
		const html = file(`${path}index.html`);
		if (id) assert.ok(html.includes(`id="${id}"`), href);
	}
});

test('the index holds text, not markup, and no page loads it before a search', () => {
	for (const { text } of index)
		for (const line of text) assert.doesNotMatch(line, /<\/?(p|code|strong|a|td)\b|&(amp|lt|gt|quot);/);
	assert.doesNotMatch(file('index.html'), /search\.json/);
});

test('common questions find their page first', () => {
	for (const [query, slug] of [
		['quick start', ''],
		['back up', 'install/#back-up'],
		['full disk access', 'enroll/#full-disk-access-on-a-mac'],
		['permissions', 'permissions/'],
		['CCTUI_TRUSTED_PROXY_HOPS', 'configuration/'],
		['notificatoins', 'notifications/']
	])
		assert.ok(search(index, query)[0]?.href.startsWith(`${base}/${slug}`), `${query}: ${search(index, query)[0]?.href}`);
});
