import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';

/** The owner's decision (DESIGN.md, "The Sessions page shows sessions only").
 *  Don't add to this list without asking them. */
const ROWS = ['SessionRows', 'ArchivedRows', 'DraftRows'];
const STARTING = ['PendingSpawnRows'];
const FRAME = ['Container', 'SessionGroupHeader', 'Spinner', 'Button'];
/** Why the list is empty or could not be read, in its place. */
const INSTEAD = ['Text', 'Callout', 'FirstRunChecklist'];

const read = (file: string) => readFileSync(new URL(file, import.meta.url), 'utf8');
const tags = (markup: string) =>
	[
		...new Set([...markup.replace(/<script[\s\S]*?<\/script>/g, '').matchAll(/<([A-Z]\w*)/g)].map((t) => t[1]))
	].sort();

it('puts nothing but sessions into the session list', () => {
	expect(tags(read('./SessionSections.svelte'))).toEqual([...ROWS, ...STARTING, ...FRAME, ...INSTEAD].sort());
});

it('puts nothing between the controls and the list, or into a heading', () => {
	const page = read('./+page.svelte');
	const [, below] = page.split(/<SessionControls\b[\s\S]*?\n\/>/);
	const [above] = below.split('<SessionSections');
	expect(tags(above)).toEqual(['ListBoundary', 'SessionsBulkBar']);
	expect(tags(read('./SessionGroupHeader.svelte'))).toEqual(['Dot', 'MachineBadge', 'SessionSectionHeader']);
});
