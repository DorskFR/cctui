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

async function render(
	onFollowup: (instruction?: string, files?: File[]) => void,
	stageFiles: (files: File[]) => Promise<{ paths: string[] }> = async () => ({ paths: [] })
) {
	comp = mount(ConversationComposer, {
		target: document.body,
		props: {
			session: coldSession,
			archived: false,
			lastAgentAt: null,
			supportsAttachments: true,
			scroll: { textarea: null } as unknown as ScrollController,
			onsend: vi.fn(),
			stageFiles,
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
	it('uploads the staged files and launches the follow-up with them, never opening the form', async () => {
		postFollowup.mockResolvedValue({ state: 'pending' });
		const onFollowup = vi.fn();
		const path = `/tmp/cctui-uploads/${coldSession.id}/notes.txt`;
		const stageFiles = vi.fn(async (_files: File[]) => ({ paths: [path] }));
		const box = await render(onFollowup, stageFiles);
		comp?.addFiles([new File(['log'], 'notes.txt', { type: 'text/plain' })]);
		flushSync();
		launch(box);
		await vi.waitFor(() => expect(postFollowup).toHaveBeenCalledTimes(1));
		expect(onFollowup).not.toHaveBeenCalled();
		expect(stageFiles.mock.calls[0]?.[0].map((f) => f.name)).toEqual(['notes.txt']);
		const { instruction } = postFollowup.mock.calls[0][1];
		expect(instruction).toContain('why did this happen?');
		expect(instruction).toContain(path);
	});

	it('does not launch when the upload fails', async () => {
		const onFollowup = vi.fn();
		const stageFiles = vi.fn(async () => {
			throw new Error('upload refused');
		});
		const box = await render(onFollowup, stageFiles);
		comp?.addFiles([new File(['log'], 'notes.txt', { type: 'text/plain' })]);
		flushSync();
		launch(box);
		await vi.waitFor(() => expect(stageFiles).toHaveBeenCalled());
		await settle();
		expect(postFollowup).not.toHaveBeenCalled();
		expect(onFollowup).not.toHaveBeenCalled();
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
