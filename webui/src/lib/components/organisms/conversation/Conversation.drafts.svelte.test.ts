// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';
import Host from './Conversation.host.test.svelte';
import { closeFence } from './lineRender.svelte';
import { ScrollController } from './scroll.svelte';
import type { ConversationStream } from './stream.svelte';
import type { Line } from './types';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

it('draws an answer under way as its finished message will be', () => {
	const said = { role: 'assistant' as const, ts: 5, html: '<p>Hello</p>', text: 'Hello' };
	const props = $state({
		stream: {
			perms: [],
			ask: null,
			plan: null,
			todos: null,
			draftOf: (ts: number, text: string) => (ts === 5 && text === 'Hello' ? 'gw:a:1' : undefined)
		} as unknown as ConversationStream,
		scroll: new ScrollController(),
		sessionId: 's',
		lines: [] as Line[],
		drafts: [{ ...said, key: 'draft:gw:a:1', draft: true }] as Line[],
		isLoading: false,
		archived: false,
		askPreambleHtml: null,
		planPreambleHtml: null,
		onedit: vi.fn(),
		onrespondperm: vi.fn()
	});
	comp = mount(Host, { target: document.body, props: { props } });
	flushSync();
	const line = () => document.querySelector('.line.assistant');
	const drawn = [line()?.className, line()?.querySelector('.bubble')?.outerHTML, line()?.querySelector('time')?.outerHTML];
	expect(document.querySelectorAll('.line')).toHaveLength(1);
	expect(document.querySelector('.line-foot')?.textContent).toBe('writing…');
	const element = line();
	props.lines = [{ ...said, key: 'text:5' }];
	props.drafts = [];
	flushSync();
	expect(line(), 'the same element').toBe(element);
	expect(document.querySelector('.line-foot')).toBeNull();
	expect(document.querySelectorAll('.line')).toHaveLength(1);
	expect([line()?.className, line()?.querySelector('.bubble')?.outerHTML, line()?.querySelector('time')?.outerHTML]).toEqual(drawn);
});

it('closes a code block still being written', () => {
	expect(closeFence('a\n```ts\nlet x')).toBe('a\n```ts\nlet x\n```');
	expect(closeFence('a\n```ts\nlet x\n```')).toBe('a\n```ts\nlet x\n```');
});
