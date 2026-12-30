import { describe, expect, it } from 'vitest';
import { crashReport, crashText, reportCrash } from './crash.ts';

describe('crashText', () => {
	it('reads what SvelteKit hands a boundary', () => {
		expect(crashText({ status: 500, message: 'https://svelte.dev/e/each_key_duplicate' })).toBe(
			'https://svelte.dev/e/each_key_duplicate'
		);
	});
	it('never says [object Object]', () => {
		expect(crashText({ code: 1 })).toBe('Unknown error (code)');
		expect(crashText(undefined)).toBe('Unknown error ()');
		expect(crashText(new TypeError(''))).toBe('TypeError');
	});
});

describe('crashReport', () => {
	it('keeps where it broke and drops what was quoted', () => {
		const e = new SyntaxError(`Unexpected token 'h', "hello mum, " is not valid JSON`);
		e.stack = `SyntaxError: hello mum\n    at f (https://x.test/_app/immutable/chunks/Ab-1.js:3:42)\ng@https://x.test/_app/immutable/chunks/B.js:1:7`;
		const r = crashReport(e, '/sessions/[id]');
		expect(r).toMatchObject({ kind: 'SyntaxError', at: ['Ab-1.js:3:42', 'B.js:1:7'], route: '/sessions/[id]' });
		expect(JSON.stringify(r)).not.toContain('hello');
	});
	it('drops a quotation that was cut off, and queries', () => {
		expect(crashReport(new Error('bad "hello mum'), '').message).not.toContain('hello');
		expect(crashReport(new Error('GET /search?q=hello failed'), '').message).toBe('GET … failed');
		expect(crashReport(new Error('at https://x.test/a?q=b for me@x.test'), '').message).toBe('at … for …');
		expect(crashReport(new Error('https://svelte.dev/e/each_key_duplicate'), '').message).toBe('svelte each_key_duplicate');
	});
	it('tells only the status of what a server refused', () => {
		const e = Object.assign(new Error('no session hello mum'), { status: 404 });
		expect(crashReport(e, '').message).toBe('HTTP 404');
	});
	it("keeps an engine's own apostrophes", () => {
		expect(crashReport(new TypeError("can't access property of undefined"), null).message).toBe(
			"can't access property of undefined"
		);
	});
});

describe('reportCrash', () => {
	it('survives an error that cannot be read', () => {
		const hostile = new Error('x');
		Object.defineProperty(hostile, 'message', {
			get() {
				throw new Error('no');
			}
		});
		expect(() => reportCrash(hostile, '')).not.toThrow();
	});
});
