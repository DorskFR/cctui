// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SendFollowup } from '@bindings/SendFollowup';
import { composerKey } from '#lib/drafts.ts';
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

const A = 'aaaaaaaa-0000-0000-0000-000000000001';
const B = 'bbbbbbbb-0000-0000-0000-000000000002';
const session = (id: string) => ({ id, adapter_id: 'claude-code', status: 'active' }) as SessionListItem;
const settled = async () => {
	for (let i = 0; i < 20; i++) await Promise.resolve();
	flushSync();
};

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => localStorage.clear());
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

/** A composer whose upload ends when the test says so, and where each message went. */
async function uploading(text: string) {
	const sent: { to: string; body: string }[] = [];
	let done!: (r: { paths: string[] }) => void;
	const props = $state({
		session: session(A),
		archived: false,
		lastAgentAt: null,
		supportsAttachments: true,
		scroll: { textarea: null } as unknown as ScrollController,
		// As the pane does: to the session it shows by then.
		onsend: (body: string) => void sent.push({ to: props.session.id, body }),
		onsendfrom: (from: string, body: string, _dictated?: boolean, _followup?: SendFollowup) =>
			void sent.push({ to: from, body }),
		stageFiles: () => new Promise<{ paths: string[] }>((r) => (done = r)),
		onNewFromScript: vi.fn()
	});
	const composer = mount(ConversationComposer, { target: document.body, props });
	comp = composer;
	flushSync();
	await settled();
	const box = () => document.querySelector('textarea') as HTMLTextAreaElement;
	const type = (value: string) => {
		box().value = value;
		box().dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
	};
	type(text);
	(composer as unknown as { addFiles(f: File[]): void }).addFiles([new File(['x'], 'plan.txt', { type: 'text/plain' })]);
	await settled();
	const written = box().value;
	box().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true }));
	await settled();
	expect(done, 'the upload has begun').toBeTypeOf('function');
	return { sent, props, box, type, written, finish: async () => (done({ paths: ['/tmp/cctui-uploads/a/plan.txt'] }), settled()) };
}

describe('a message whose file is still going up', () => {
	it('goes to the session it was written in, though another one is shown by then', async () => {
		localStorage.setItem(composerKey(B), 'B half-written');
		const c = await uploading('look at this');
		c.props.session = session(B);
		flushSync();
		await settled();
		await c.finish();
		expect(c.sent.map((s) => s.to)).toEqual([A]);
		expect(c.sent[0].body).toContain('/tmp/cctui-uploads/a/plan.txt');
		expect(c.box().value).toBe('B half-written');
		expect(localStorage.getItem(composerKey(B))).toBe('B half-written');
		expect(localStorage.getItem(composerKey(A))).toBeNull();
	});

	it('goes there too when its message field is gone', async () => {
		localStorage.setItem(composerKey(B), 'B half-written');
		const c = await uploading('look at this');
		c.props.session = session(B);
		if (comp) unmount(comp);
		comp = null;
		await c.finish();
		expect(c.sent.map((s) => s.to)).toEqual([A]);
		expect(localStorage.getItem(composerKey(B))).toBe('B half-written');
		expect(localStorage.getItem(composerKey(A))).toBeNull();
	});

	it('leaves what was typed meanwhile in the field', async () => {
		const c = await uploading('look at this');
		c.type(`${c.written} and one more thing`);
		await c.finish();
		expect(c.sent).toHaveLength(1);
		expect(c.box().value).toBe('and one more thing');
	});

	it('empties the field when nothing was typed since', async () => {
		const c = await uploading('look at this');
		await c.finish();
		expect(c.box().value).toBe('');
		expect(localStorage.getItem(composerKey(A))).toBeNull();
	});
});
