// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { ScrollController } from './scroll.svelte';
import { attachmentStore } from '#lib/attachmentStore.ts';
import ConversationComposer from './ConversationComposer.svelte';

const postFollowup = vi.hoisted(() => vi.fn());

vi.mock('#lib/queries/index.ts', async (importOriginal) => {
	const orig = await importOriginal<typeof import('#lib/queries/index.ts')>();
	const empty = () => ({ data: undefined });
	return {
		...orig,
		endpoints: { ...orig.endpoints, followup: postFollowup },
		useSessionAttachments: empty,
		useScheduledMessages: empty,
		useScheduledActions: () => ({}),
		useSessions: empty,
		useMe: empty,
		useVoiceConfig: empty
	};
});

const coldSession = {
	id: 'cccccccc-0000-0000-0000-000000000003',
	adapter_id: 'claude-code',
	status: 'active',
	last_activity_at: new Date(Date.now() - 24 * 3_600_000).toISOString()
} as SessionListItem;

type Composer = { addFiles: (files: File[]) => void };
let comp: (ReturnType<typeof mount> & Composer) | null = null;

beforeEach(async () => {
	localStorage.clear();
	await attachmentStore.clearAll();
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	vi.clearAllMocks();
	document.body.innerHTML = '';
});

const settle = () => new Promise((r) => setTimeout(r, 0));

async function render(onFollowup: (instruction?: string, files?: File[]) => void) {
	comp = mount(ConversationComposer, {
		target: document.body,
		props: {
			session: coldSession,
			archived: false,
			lastAgentAt: null,
			supportsAttachments: true,
			scroll: { textarea: null } as unknown as ScrollController,
			onsend: vi.fn(),
			stageFiles: async () => ({ paths: [] }),
			onNewFromScript: vi.fn(),
			onFollowup
		}
	}) as ReturnType<typeof mount> & Composer;
	flushSync();
	await settle();
	const box = document.querySelector('textarea') as HTMLTextAreaElement;
	box.value = 'why did this happen?';
	box.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
	return box;
}

const launch = (box: HTMLTextAreaElement) => {
	box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true }));
	flushSync();
};

describe('ConversationComposer cold follow-up with staged files', () => {
	it('hands the staged files to the follow-up instead of launching without them', async () => {
		const onFollowup = vi.fn();
		const box = await render(onFollowup);
		const notes = new File(['log'], 'notes.txt', { type: 'text/plain' });
		comp?.addFiles([notes]);
		flushSync();
		launch(box);
		expect(postFollowup).not.toHaveBeenCalled();
		expect(onFollowup).toHaveBeenCalled();
		const [instruction, files] = onFollowup.mock.lastCall ?? [];
		expect(instruction).toContain('why did this happen?');
		expect(instruction).toContain('[notes.txt]');
		expect((files as File[]).map((f) => f.name)).toEqual(['notes.txt']);
	});

	it('launches on the server when nothing is staged', async () => {
		postFollowup.mockResolvedValue({ state: 'pending' });
		const onFollowup = vi.fn();
		const box = await render(onFollowup);
		launch(box);
		await settle();
		expect(onFollowup).not.toHaveBeenCalled();
		expect(postFollowup).toHaveBeenCalledTimes(1);
		expect(postFollowup.mock.calls[0][1]).toMatchObject({ instruction: 'why did this happen?' });
	});
});
