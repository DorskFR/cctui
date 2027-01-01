// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import { attachmentStore } from '#lib/attachmentStore.ts';
import type { ScrollController } from './scroll.svelte';
import ConversationComposer from './ConversationComposer.svelte';

vi.mock('#lib/queries/index.ts', async (importOriginal) => {
	const empty = () => ({ data: undefined });
	return {
		...(await importOriginal<typeof import('#lib/queries/index.ts')>()),
		useSessionAttachments: empty,
		useMachineResources: empty,
		useScheduledMessages: empty,
		useScheduledActions: () => ({}),
		useSessions: empty,
		useMe: empty,
		useVoiceConfig: empty
	};
});

const session = {
	id: 'dddddddd-0000-0000-0000-000000000004',
	adapter_id: 'claude-code',
	status: 'active'
} as SessionListItem;

let comp: (ReturnType<typeof mount> & { addFiles: (files: File[]) => void }) | null = null;
const settle = async () => {
	flushSync();
	await new Promise((r) => setTimeout(r, 0));
	flushSync();
};

beforeEach(async () => {
	localStorage.clear();
	await attachmentStore.clearAll();
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

async function render(text = '') {
	comp = mount(ConversationComposer, {
		target: document.body,
		props: {
			session,
			archived: false,
			lastAgentAt: null,
			supportsAttachments: true,
			scroll: { textarea: null } as unknown as ScrollController,
			onsend: vi.fn(),
			stageFiles: async () => ({ paths: [] }),
			onNewFromScript: vi.fn()
		}
	}) as typeof comp;
	await settle();
	const box = document.querySelector('textarea') as HTMLTextAreaElement;
	box.focus();
	box.value = text;
	box.dispatchEvent(new Event('input', { bubbles: true }));
	await settle();
	return box;
}

const selected = (box: HTMLTextAreaElement) => box.value.slice(box.selectionStart, box.selectionEnd);

describe('ConversationComposer quote toggle', () => {
	async function press(box: HTMLTextAreaElement, init: KeyboardEventInit) {
		const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
		box.dispatchEvent(e);
		await settle();
		return e;
	}

	it('mod+/ quotes the selected lines, keeps them selected and undoes itself', async () => {
		const box = await render('one\ntwo\nask');
		box.setSelectionRange(1, 6);
		const e = await press(box, { key: '/', metaKey: true });
		expect(e.defaultPrevented).toBe(true);
		expect(box.value).toBe('> one\n> two\nask');
		expect(selected(box)).toBe('> one\n> two');
		await press(box, { key: '/', ctrlKey: true });
		expect(box.value).toBe('one\ntwo\nask');
		expect(selected(box)).toBe('one\ntwo');
	});

	it('goes by the character: a slash typed with Shift counts, the slash key alone does not', async () => {
		const box = await render('one');
		await press(box, { key: '-', code: 'Slash', ctrlKey: true });
		await press(box, { key: '/', code: 'Slash' });
		expect(box.value).toBe('one');
		await press(box, { key: '/', code: 'Digit7', ctrlKey: true, shiftKey: true });
		expect(box.value).toBe('> one');
	});
});

describe('ConversationComposer formatting', () => {
	async function press(box: HTMLTextAreaElement, init: KeyboardEventInit) {
		const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ctrlKey: true, ...init });
		box.dispatchEvent(e);
		await settle();
		return e;
	}
	const chords = [
		['bold', { key: 'b' }, 'a **foo** b'],
		['italic', { key: 'i' }, 'a _foo_ b'],
		['strikethrough', { key: 'X', shiftKey: true }, 'a ~~foo~~ b']
	] as const;

	it.each(chords)('%s: formats the selection, keeps it, and a second press takes it back', async (_name, init, want) => {
		const box = await render('a foo b');
		box.setSelectionRange(2, 5);
		expect((await press(box, init)).defaultPrevented).toBe(true);
		expect(box.value).toBe(want);
		expect(selected(box)).toBe('foo');
		await press(box, init);
		expect(box.value).toBe('a foo b');
		expect(selected(box)).toBe('foo');
	});

	it.each(chords)('%s: leaves the browser its shortcut when nothing is selected', async (_name, init) => {
		const box = await render('a foo b');
		box.setSelectionRange(3, 3);
		expect((await press(box, init)).defaultPrevented).toBe(false);
		expect(box.value).toBe('a foo b');
	});
});

describe('ConversationComposer insert as text', () => {
	const insert = () =>
		[...document.querySelectorAll('button')].find((b) => b.textContent?.includes('as text'));

	it('turns a masked paste back into the draft and drops the chip', async () => {
		const box = await render('see ');
		const long = 'log line\n'.repeat(400);
		const e = new Event('paste', { bubbles: true, cancelable: true });
		Object.assign(e, { clipboardData: { items: [], files: [], getData: () => long } });
		box.dispatchEvent(e);
		await settle();
		expect(box.value).toBe('see [paste-1.txt]');
		expect(insert()?.textContent?.trim()).toBe('Insert paste-1.txt as text');
		insert()?.click();
		await vi.waitFor(() => expect(box.value).toBe(`see ${long}`));
		await settle();
		expect(document.querySelector('[data-tsu="AttachmentList"]')).toBeNull();
		expect(insert()).toBeUndefined();
	});

	it('is not offered on an attached file, whatever its name', async () => {
		await render();
		comp?.addFiles([new File(['x'], 'paste-1.txt', { type: 'text/plain' })]);
		await settle();
		expect(document.querySelector('[data-tsu="AttachmentList"]')).not.toBeNull();
		expect(insert()).toBeUndefined();
	});
});
