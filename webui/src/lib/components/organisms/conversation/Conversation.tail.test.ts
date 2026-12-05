// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRawSnippet, mount, unmount } from 'svelte';
import Host from './Conversation.host.test.svelte';
import type { Line } from './types';

const flush = () => new Promise((r) => setTimeout(r, 0));

const stream = {
	answering: false,
	ask: null,
	plan: null,
	liveAskQuestions: null,
	perms: [],
	isDupeOfLiveAsk: () => false,
	retryFailed: () => {},
	answerQuestion: () => {},
	answerPlan: () => {}
};

function scrollStub() {
	return {
		scroller: null,
		stuck: true,
		gestures: 0,
		onScroll: () => {},
		markScrollGesture: () => {},
		markUserScroll: () => {},
		holdForPrepend: () => {},
		jumpToBottom: () => {},
		followIfStuck: vi.fn()
	};
}

function line(seq: number): Line {
	return {
		key: `k${seq}`,
		seq,
		role: 'assistant',
		text: `reply ${seq}`,
		html: `<p>reply ${seq}</p>`,
		ts: seq
	} as unknown as Line;
}

const tail = createRawSnippet(() => ({ render: () => '<p data-testid="tail">the outcome</p>' }));

const observed: { cb: ResizeObserverCallback; nodes: Element[]; disconnected: boolean }[] = [];
class FakeResizeObserver {
	entry: (typeof observed)[number];
	constructor(cb: ResizeObserverCallback) {
		this.entry = { cb, nodes: [], disconnected: false };
		observed.push(this.entry);
	}
	observe(node: Element) {
		this.entry.nodes.push(node);
	}
	unobserve() {}
	disconnect() {
		this.entry.disconnected = true;
	}
}

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => {
	observed.length = 0;
	vi.stubGlobal('ResizeObserver', FakeResizeObserver);
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.unstubAllGlobals();
});

async function render(extra: Record<string, unknown>) {
	comp = mount(Host, {
		target: document.body,
		props: {
			props: {
				stream,
				sessionId: 's1',
				isLoading: false,
				archived: false,
				askPreambleHtml: null,
				planPreambleHtml: null,
				onedit: () => {},
				onrespondperm: () => {},
				...extra
			}
		} as never
	});
	await flush();
}

const tailEl = () => document.querySelector('[data-testid="tail"]');
const lastLine = () => [...document.querySelectorAll('[data-journey="line"]')].at(-1);
const follows = (a: Element | null | undefined, b: Element | null | undefined) =>
	!!a && !!b && (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;

describe('conversation tail slot', () => {
	it('renders after the last line, inside the scroller', async () => {
		await render({ scroll: scrollStub(), lines: [line(1), line(2)], tail });
		const el = tailEl();
		expect(el?.textContent).toBe('the outcome');
		expect(el?.closest('.conv')).not.toBeNull();
		const last = lastLine();
		expect(last?.textContent).toContain('reply 2');
		expect(follows(last, el)).toBe(true);
	});

	it('stays at the end when the render window holds back older lines', async () => {
		const lines = Array.from({ length: 150 }, (_, i) => line(i + 1));
		await render({ scroll: scrollStub(), lines, tail });
		const texts = [...document.querySelectorAll('[data-journey="line"]')].map((l) => l.textContent ?? '');
		expect(texts).toHaveLength(60);
		expect(texts.some((t) => /reply 1(?!\d)/.test(t))).toBe(false);
		expect(document.querySelector('.older-row')).not.toBeNull();
		expect(lastLine()?.textContent).toContain('reply 150');
		expect(follows(lastLine(), tailEl())).toBe(true);
	});

	it('keeps a stuck view following the tail as it grows', async () => {
		const scroll = scrollStub();
		await render({ scroll, lines: [line(1)], tail });
		const ro = observed.find((o) => o.nodes.some((n) => n.contains(tailEl())));
		if (!ro || !comp) throw new Error('tail is not observed');
		ro.cb([], ro as never);
		expect(scroll.followIfStuck).toHaveBeenCalledTimes(1);
		unmount(comp);
		comp = null;
		expect(ro.disconnected).toBe(true);
	});

	it('waits for the transcript to load', async () => {
		await render({ scroll: scrollStub(), lines: [], isLoading: true, tail });
		expect(tailEl()).toBeNull();
	});
});

describe('latest assistant message', () => {
	it('is never folded, while older assistant messages are', async () => {
		const user = { key: 'u3', seq: 3, role: 'user', text: 'q', html: '<p>q</p>', ts: 3 } as unknown as Line;
		await render({ scroll: scrollStub(), lines: [line(1), line(2), user] });
		const bubbles = [...document.querySelectorAll('.bubble.assistant')];
		expect(bubbles.map((b) => b.classList.contains('clamped'))).toEqual([true, false]);
	});
});
