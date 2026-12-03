// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { ScrollController } from './scroll.svelte';
import { attachmentStore } from '#lib/attachmentStore.ts';
import ConversationComposer from './ConversationComposer.svelte';

const postFollowup = vi.hoisted(() => vi.fn());
const machines = vi.hoisted(() => ({ data: undefined as unknown }));
const toastInfo = vi.hoisted(() => vi.fn());
vi.mock('#lib/toast.svelte.ts', async (importOriginal) => {
	const orig = await importOriginal<typeof import('#lib/toast.svelte.ts')>();
	return { ...orig, toasts: { ...orig.toasts, info: toastInfo, error: vi.fn() } };
});

vi.mock('#lib/queries/index.ts', async (importOriginal) => {
	const orig = await importOriginal<typeof import('#lib/queries/index.ts')>();
	const empty = () => ({ data: undefined });
	return {
		...orig,
		endpoints: { ...orig.endpoints, followup: postFollowup },
		useSessionAttachments: empty,
		useMachineResources: () => machines,
		useScheduledMessages: empty,
		useScheduledActions: () => ({}),
		useSessions: empty,
		useMe: empty,
		useVoiceConfig: empty
	};
});

const coldSession = {
	id: 'cccccccc-0000-0000-0000-000000000003',
	machine_id: 'm1',
	machine_name: 'workbench',
	adapter_id: 'claude-code',
	status: 'active',
	last_activity_at: new Date(Date.now() - 24 * 3_600_000).toISOString()
} as SessionListItem;

type Composer = { addFiles: (files: File[]) => void; restoreDraft: (text: string) => void };
let comp: (ReturnType<typeof mount> & Composer) | null = null;

beforeEach(async () => {
	localStorage.clear();
	await attachmentStore.clearAll();
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	machines.data = undefined;
	vi.clearAllMocks();
	document.body.innerHTML = '';
});

const settle = () => new Promise((r) => setTimeout(r, 0));

async function render(
	onFollowup: (instruction?: string, files?: File[]) => void,
	stageFiles: (files: File[]) => Promise<{ paths: string[] }> = async () => ({ paths: [] }),
	onfollowupstarted = vi.fn()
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
			onFollowup,
			onfollowupstarted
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

describe('ConversationComposer failed cold follow-up', () => {
	const offline = Object.assign(new Error('daemon for that machine is offline'), { status: 503 });
	const ask = 'why did this happen?';

	const restore = (text: string) => {
		comp?.restoreDraft(text);
		flushSync();
	};

	it('keeps one copy when the failed event lands after the launch fails', async () => {
		postFollowup.mockRejectedValue(offline);
		const box = await render(vi.fn());
		launch(box);
		await vi.waitFor(() => expect(postFollowup).toHaveBeenCalledTimes(1));
		await settle();
		restore(ask);
		expect(box.value).toBe(ask);
	});

	it('keeps one copy when the failed event lands before the launch fails', async () => {
		let reject!: (e: unknown) => void;
		postFollowup.mockReturnValue(new Promise((_, r) => (reject = r)));
		const box = await render(vi.fn());
		launch(box);
		await vi.waitFor(() => expect(postFollowup).toHaveBeenCalledTimes(1));
		restore(ask);
		reject(offline);
		await settle();
		flushSync();
		expect(box.value).toBe(ask);
	});

	it('keeps one copy across repeated failed retries', async () => {
		postFollowup.mockRejectedValue(offline);
		const box = await render(vi.fn());
		for (let i = 1; i <= 3; i++) {
			launch(box);
			await vi.waitFor(() => expect(postFollowup).toHaveBeenCalledTimes(i));
			await settle();
			restore(ask);
		}
		expect(box.value).toBe(ask);
		expect(postFollowup.mock.calls.map((c) => c[1].instruction)).toEqual([ask, ask, ask]);
	});

	it('keeps one copy of a staged launch whichever way the failure arrives', async () => {
		const path = `/tmp/cctui-uploads/${coldSession.id}/notes.txt`;
		const stageFiles = vi.fn(async (_files: File[]) => ({ paths: [path] }));
		let reject!: (e: unknown) => void;
		postFollowup.mockReturnValue(new Promise((_, r) => (reject = r)));
		const box = await render(vi.fn(), stageFiles);
		comp?.addFiles([new File(['log'], 'notes.txt', { type: 'text/plain' })]);
		flushSync();
		launch(box);
		await vi.waitFor(() => expect(postFollowup).toHaveBeenCalledTimes(1));
		const sent: string = postFollowup.mock.calls[0][1].instruction;
		restore(sent);
		reject(offline);
		await settle();
		flushSync();
		expect(box.value).toBe(sent);
		restore(sent);
		expect(box.value).toBe(sent);
	});

	it('puts the message back once ahead of something else typed since', async () => {
		const box = await render(vi.fn());
		box.value = 'something else';
		box.dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
		restore(ask);
		expect(box.value).toBe(`${ask}\n\nsomething else`);
		restore(ask);
		expect(box.value).toBe(`${ask}\n\nsomething else`);
	});
});

describe('ConversationComposer cold follow-up to an offline machine', () => {
	const machine = (connected: boolean) => [
		{ machine_id: 'm1', name: 'workbench', display_name: null, liveness: connected ? 'online' : 'offline', connected }
	];
	const notice = () => document.querySelector('[data-testid="machine-offline"]');

	it('says before Send that the machine is offline', async () => {
		machines.data = machine(false);
		await render(vi.fn());
		expect(notice()?.textContent).toContain('workbench is offline — Send queues the follow-up until it reconnects');
	});

	it('says nothing for a connected machine', async () => {
		machines.data = machine(true);
		await render(vi.fn());
		expect(notice()).toBeNull();
	});

	it('a queued follow-up clears the box, toasts and waits for no session', async () => {
		machines.data = machine(false);
		postFollowup.mockResolvedValue({
			followup_id: 'f1',
			from: coldSession.id,
			to: null,
			state: 'queued',
			error: null,
			queued_session_id: 'q1'
		});
		const started = vi.fn();
		const box = await render(vi.fn(), undefined, started);
		launch(box);
		await vi.waitFor(() => expect(toastInfo).toHaveBeenCalledWith('Follow-up queued until workbench reconnects'));
		flushSync();
		expect(box.value).toBe('');
		expect(started).not.toHaveBeenCalled();
	});
});
