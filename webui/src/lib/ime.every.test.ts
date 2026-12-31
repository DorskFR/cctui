import { expect, it } from 'vitest';

const sources = import.meta.glob(['../**/*.svelte', '../**/*.ts', '!../**/*.test.*', '!../lib/bindings/**'], {
	query: '?raw',
	import: 'default',
	eager: true
}) as Record<string, string>;

/** Enter on a button, a list or with a modifier: no text is written there. */
const NO_TEXT = [
	'AccountBadge.svelte',
	'SessionGlyphs.svelte',
	'profilePickerKeys.ts',
	'dictationSession.svelte.ts',
	'platform.ts',
	'ConversationComposer.svelte'
];

it('every text field with an Enter of its own leaves the one of a conversion alone', () => {
	const reads = /key\s*[!=]==?\s*['"]Enter['"]|case ['"]Enter['"]/;
	const own = Object.entries(sources).filter(([, s]) => reads.test(s));
	expect(own.length).toBeGreaterThan(NO_TEXT.length);
	const careless = own
		.filter(([path, s]) => !NO_TEXT.some((f) => path.endsWith(`/${f}`)) && !s.includes('isComposing(e)'))
		.map(([path]) => path);
	expect(careless, 'use the kit\'s onenter, or isComposing of ime.ts').toEqual([]);
});
