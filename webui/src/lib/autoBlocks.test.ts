import { expect, it } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { autoBlocksOf } from './autoBlocks';

it('reads the refusals in a row, and none from any other shape', () => {
	const of = (metadata: unknown) => autoBlocksOf({ metadata } as SessionListItem);
	expect(of({ auto_blocks: 2 })).toBe(2);
	expect([null, {}, [], 'x', { auto_blocks: '2' }].map(of)).toEqual([0, 0, 0, 0, 0]);
});
