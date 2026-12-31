// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { PluginInfo } from '@bindings/PluginInfo';
import type { SessionListItem } from '@bindings/SessionListItem';
import { attachmentStore } from '#lib/attachmentStore.ts';
import { composerKey, drafts } from '#lib/drafts.ts';
import { toasts } from '#lib/toast.svelte.ts';
import type { ScrollController } from './scroll.svelte';
import ConversationComposer from './ConversationComposer.svelte';

const lending = vi.hoisted(() => ({
	apps: [] as unknown[],
	machines: [] as unknown[],
	lend: vi.fn(async () => {}),
	takeBack: vi.fn(async () => {})
}));
vi.mock('#lib/queries/index.ts', async (importOriginal) => {
	const empty = () => ({ data: undefined });
	return {
		...(await importOriginal<typeof import('#lib/queries/index.ts')>()),
		useSessionAttachments: empty,
		useMachineResources: () => ({ data: lending.machines }),
		useScheduledMessages: empty,
		useScheduledActions: () => ({}),
		useSessions: empty,
		useMe: empty,
		useVoiceConfig: empty,
		useLending: () => ({ data: lending.apps }),
		useLendActions: () => lending
	};
});

const session = {
	id: 'dddddddd-0000-0000-0000-000000000009',
	machine_id: 'm-1',
	adapter_id: 'claude-code',
	status: 'active'
} as SessionListItem;

type Composer = ReturnType<typeof mount> & {
	addFiles: (files: File[]) => void;
	insertText: (text: string) => Promise<void>;
	sendText: (text: string, dictated?: boolean) => void;
	quickReply: (text: string) => void;
	insertQuote: (text: string) => Promise<void>;
};
let comp: Composer | null = null;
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
	vi.clearAllMocks();
});

async function render(lendable: PluginInfo[] = []) {
	const onsend = vi.fn();
	comp = mount(ConversationComposer, {
		target: document.body,
		props: {
			session,
			archived: false,
			lastAgentAt: null,
			supportsAttachments: true,
			scroll: { textarea: null } as unknown as ScrollController,
			onsend,
			stageFiles: async (files: File[]) => ({ paths: files.map((f) => `/tmp/${f.name}`) }),
			onNewFromScript: vi.fn(),
			lendable
		}
	}) as Composer;
	await settle();
	const box = document.querySelector('textarea') as HTMLTextAreaElement;
	box.focus();
	return { box, onsend };
}

/** As the browser tells of it. */
async function input(box: HTMLTextAreaElement, text: string, inputType = 'insertText') {
	box.value = text;
	const e = new InputEvent('input', { bubbles: true, inputType });
	Object.defineProperty(e, 'isTrusted', { value: true });
	box.dispatchEvent(e);
	await settle();
}
async function enter(box: HTMLTextAreaElement) {
	box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
	await settle();
}
const typedOf = (onsend: ReturnType<typeof vi.fn>) => onsend.mock.calls.map((c) => [c[0], c[3] === true]);

describe('the mark of the own words', () => {
	it('is on what is typed, and on the next one after a paste was sent', async () => {
		const { box, onsend } = await render();
		await input(box, 'send ');
		await input(box, 'send it');
		await enter(box);
		await input(box, 'yes', 'insertFromPaste');
		await enter(box);
		await input(box, 'yes');
		await enter(box);
		expect(typedOf(onsend)).toEqual([['send it', true], ['yes', false], ['yes', true]]);
	});

	it('is not on what a script writes the way a key would', async () => {
		const { box, onsend } = await render();
		await input(box, 'send ');
		box.dataset.scripted = '1';
		await input(box, 'send it');
		delete box.dataset.scripted;
		await input(box, 'send it!');
		await enter(box);
		expect(typedOf(onsend)).toEqual([['send it!', false]]);
	});

	it('is not on a text that a pane, a quote or a restored draft is part of', async () => {
		drafts.set(composerKey(session.id), 'from before');
		const { box, onsend } = await render();
		expect(box.value).toBe('from before');
		await input(box, `${box.value}!`);
		await enter(box);
		await comp!.insertText('yes');
		await input(box, `${box.value}!`);
		await enter(box);
		await input(box, 'ok');
		await comp!.insertQuote('send it');
		await settle();
		await input(box, `${box.value}!`);
		await enter(box);
		expect(onsend.mock.calls.length).toBe(3);
		expect(typedOf(onsend).every(([, typed]) => typed === false)).toBe(true);
	});

	it('is not on what goes out without the field, nor with files', async () => {
		const { box, onsend } = await render();
		comp!.sendText('yes', true);
		comp!.quickReply('yes');
		await settle();
		await input(box, 'send it');
		comp!.addFiles([new File(['x'], 'a.txt', { type: 'text/plain' })]);
		await settle();
		await enter(box);
		expect(onsend).toHaveBeenCalledTimes(3);
		expect(typedOf(onsend).every(([, typed]) => typed === false)).toBe(true);
	});
});

describe('an app that can be lent', () => {
	const plugin = (id: string, name: string) =>
		({ id, name, lend: { heard: [id], picture: ['M2 2h4', 'M2 6h4'] } }) as unknown as PluginInfo;
	const buttons = () => [...document.querySelectorAll<HTMLElement>('[data-journey="lend"]')];

	it('has a button only where it runs, and is taken back with the same one', async () => {
		const apps = [plugin('demo', 'Demo'), plugin('away', 'Away')];
		lending.apps = [
			{ app: 'demo', machine_id: 'm-1', session_id: null },
			{ app: 'away', machine_id: 'm-2', session_id: null }
		];
		await render(apps);
		expect(buttons().map((b) => [b.dataset.app, b.dataset.lend])).toEqual([['demo', 'free']]);
		expect(buttons()[0].querySelectorAll('path')).toHaveLength(2);
		buttons()[0].click();
		await settle();
		expect(lending.lend).toHaveBeenCalledWith(session.id, 'demo');

		unmount(comp!);
		lending.apps = [{ app: 'demo', machine_id: 'm-1', session_id: session.id }];
		await render(apps);
		expect(buttons()[0].dataset.lend).toBe('mine');
		expect(buttons()[0].getAttribute('aria-pressed')).toBe('true');
		buttons()[0].click();
		await settle();
		expect(lending.takeBack).toHaveBeenCalledWith(session.id, 'demo');
	});

	it.each([
		[false, 'MacBook is asleep or switched off. Wake it up to lend Demo.'],
		[true, "Demo doesn't answer. Unlock MacBook and see if Demo is running."]
	])("keeps its button and says why it can't be lent (computer connected: %s)", async (connected, why) => {
		lending.apps = [{ app: 'demo', machine_id: 'm-1', session_id: null, runs: false }];
		lending.machines = [{ machine_id: 'm-1', name: 'mbp', display_name: 'MacBook', connected }];
		const said = vi.spyOn(toasts, 'info');
		await render([plugin('demo', 'Demo')]);
		const [button] = buttons();
		expect(button.dataset.lend).toBe('silent');
		expect(button.getAttribute('aria-disabled')).toBe('true');
		expect(button.getAttribute('aria-label')).toBe(why);
		button.click();
		await settle();
		expect(said).toHaveBeenCalledWith(why);
		expect(lending.lend).not.toHaveBeenCalled();
	});
});
