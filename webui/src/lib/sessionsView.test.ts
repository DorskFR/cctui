// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { LIST_VIEW } from './drafts';
import { parseViewMode, serializeViewMode, sessionsView } from './sessionsView.svelte';

afterEach(() => {
	sessionsView.mode = 'list';
});

describe('view mode parsing', () => {
	it('reads list and grid', () => {
		expect(parseViewMode('list')).toBe('list');
		expect(parseViewMode('grid')).toBe('grid');
		expect(serializeViewMode('list')).toBe('list');
	});

	it('reads the stored `card` as grid and keeps writing it', () => {
		expect(parseViewMode('card')).toBe('grid');
		expect(serializeViewMode('grid')).toBe('card');
	});

	it('opens the list for anything it does not know, the removed tiles view included', () => {
		for (const other of ['tiles', '', null, undefined, 'mosaic', '../../etc']) {
			expect(parseViewMode(other), String(other)).toBe('list');
		}
	});
});

describe('the view mode is its own persistence', () => {
	it('writes every change straight to storage', () => {
		sessionsView.mode = 'grid';
		expect(localStorage.getItem(LIST_VIEW)).toBe('card');
		sessionsView.mode = 'list';
		expect(localStorage.getItem(LIST_VIEW)).toBe('list');
	});
});
