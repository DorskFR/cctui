// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import type { UserAction } from '@bindings/UserAction';
import ActivityBanner from './ActivityBanner.svelte';
import type { ConversationStream } from './stream.svelte';

vi.mock('./SessionEventsPanel.svelte', async () => await import('./SessionEventsPanel.stub.svelte'));

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => vi.useFakeTimers());
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.useRealTimers();
});

const item = (over: Partial<UserAction>) => ({ id: 'q', title: 'Ship it?', status: 'open', ...over }) as UserAction;

it('the last answer given above the line keeps its Undo in sight until it has gone out', () => {
	const stream = $state({ working: false, ask: null, plan: null, perms: [], userActions: [item({})] });
	const props = $state({
		stream: stream as unknown as ConversationStream,
		needsYouOpen: true,
		prompts: createRawSnippet(() => ({ render: () => '<p>the card</p>' }))
	});
	comp = mount(ActivityBanner, { target: document.body, props });
	flushSync();
	const dock = () => document.querySelector('[data-testid="needs-you-dock"]');
	expect(dock()).not.toBeNull();

	stream.userActions = [item({ status: 'done', undo_until: '2026-12-31T00:00:06Z' })];
	flushSync();
	expect(dock(), 'Undo is in there').not.toBeNull();

	vi.advanceTimersByTime(7000);
	flushSync();
	expect(dock(), 'nothing left to take back').toBeNull();
	expect(props.needsYouOpen).toBe(false);
});
