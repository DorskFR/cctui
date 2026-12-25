// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';
import Host from './Conversation.host.test.svelte';
import LineDelivery from './LineDelivery.svelte';
import { ScrollController } from './scroll.svelte';
import type { ConversationStream } from './stream.svelte';
import type { Line } from './types';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

it('shows that something is being written down, and nothing of it afterwards', () => {
	const props = $state({
		stream: { perms: [], ask: null, plan: null, todos: null } as unknown as ConversationStream,
		scroll: new ScrollController(),
		sessionId: 's',
		lines: [],
		isLoading: false,
		archived: false,
		askPreambleHtml: null,
		planPreambleHtml: null,
		onedit: vi.fn(),
		onrespondperm: vi.fn(),
		writing: false
	});
	comp = mount(Host, { target: document.body, props: { props } });
	flushSync();
	const before = document.querySelector('.conv')?.textContent;
	props.writing = true;
	flushSync();
	expect(document.querySelector('[data-journey="voice-writing"]')?.textContent?.trim()).toBe('Writing down…');
	props.writing = false;
	flushSync();
	expect(document.querySelector('.conv')?.textContent).toBe(before);
});

it.each([
	[false, 1],
	[true, 0]
])('a message the server delivers by itself offers no edit: %s', (handed, buttons) => {
	const ln: Line = { role: 'user', ts: 1, text: 'go', pending: true, handed };
	comp = mount(LineDelivery, {
		target: document.body,
		props: { ln, archived: false, queueWaiting: false, onretry: vi.fn(), onedit: vi.fn() }
	});
	flushSync();
	expect(document.body.textContent).toContain('sending…');
	expect(document.querySelectorAll('button')).toHaveLength(buttons);
});
