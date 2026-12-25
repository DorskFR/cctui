import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, test } from 'vitest';
import { checkMessages } from './check-messages.mjs';
import { isStale, STEPS } from './codegen-ensure.mjs';

let dir;
beforeEach(() => {
	dir = mkdtempSync(join(tmpdir(), 'check-messages-'));
	for (const d of ['messages', 'src/lib/paraglide/messages']) mkdirSync(join(dir, d), { recursive: true });
	writeFileSync(join(dir, 'messages/en.json'), JSON.stringify({ $schema: 'x', hello: 'Hello', bye: 'Bye' }));
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

const compiled = (index) => {
	writeFileSync(join(dir, 'src/lib/paraglide/messages/_index.js'), index);
	writeFileSync(join(dir, 'src/lib/paraglide/runtime.js'), '');
};

test.each([
	['locale-modules', 'export const hello = () => 1\nexport const bye = () => 1\n'],
	['message-modules', "export * from './hello.js'\nexport * from './bye.js'\n"]
])('accepts a whole catalogue as %s', (_, index) => {
	compiled(index);
	expect(checkMessages(dir)).toBe(2);
	expect(isStale(STEPS[0], dir)).toBe(false);
});

test.each([
	['empty', '/* eslint-disable */\n'],
	['incomplete', 'export const hello = () => 1\n']
])('rejects an %s catalogue, and codegen runs again', (_, index) => {
	compiled(index);
	expect(() => checkMessages(dir)).toThrow(/of 2 messages/);
	expect(isStale(STEPS[0], dir)).toBe(true);
});

test('rejects a project without messages', () => {
	writeFileSync(join(dir, 'messages/en.json'), '{}');
	compiled('');
	expect(() => checkMessages(dir)).toThrow();
});

test('no plugin is loaded from the network', () => {
	const settings = JSON.parse(readFileSync(new URL('../project.inlang/settings.json', import.meta.url), 'utf8'));
	expect(settings.modules).not.toHaveLength(0);
	for (const module of settings.modules) expect(module).toMatch(/^\.\/vendor\//);
});
