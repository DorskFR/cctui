import { describe, expect, it } from 'vitest';
import { findUrls, isOpenableUrl, rowLinks } from './terminalLinks';

describe('findUrls', () => {
	it('finds http(s) links and drops trailing punctuation', () => {
		const text = 'see https://claude.com/cai/oauth/authorize?state=a1. and (http://x.example/p) or ftp://no';
		expect(findUrls(text).map((h) => h.url)).toEqual([
			'https://claude.com/cai/oauth/authorize?state=a1',
			'http://x.example/p'
		]);
	});

	it('reports offsets into the text', () => {
		const [hit] = findUrls('go https://a.example/x now');
		expect(hit).toEqual({ url: 'https://a.example/x', from: 3, to: 22 });
	});
});

describe('isOpenableUrl', () => {
	it('accepts only http and https', () => {
		expect(isOpenableUrl('https://a.example')).toBe(true);
		expect(isOpenableUrl('javascript:alert(1)')).toBe(false);
		expect(isOpenableUrl('not a url')).toBe(false);
	});
});

describe('rowLinks', () => {
	const cols = 10;
	// "https://a.example/abcdefg" soft-wrapped over three 10-column rows after "x ".
	const rows = ['x https://', 'a.example/', 'abcdefg'];

	it('maps a wrapped URL to its start and end cells on every row it touches', () => {
		const want = [{ url: 'https://a.example/abcdefg', start: { x: 3, y: 5 }, end: { x: 7, y: 7 } }];
		expect(rowLinks(rows, cols, 5, 5)).toEqual(want);
		expect(rowLinks(rows, cols, 5, 6)).toEqual(want);
		expect(rowLinks(rows, cols, 5, 7)).toEqual(want);
	});

	it('returns nothing for a row without a link', () => {
		expect(rowLinks(['plain text'], cols, 1, 1)).toEqual([]);
	});
});
