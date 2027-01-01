// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { composerKey, drafts } from '#lib/drafts.ts';
import type { ScrollController } from './scroll.svelte';
import ConversationComposer from './ConversationComposer.svelte';

const left = vi.hoisted(() => ({ answer: null as ((text: string) => void) | null }));
vi.mock('#lib/voice/dictationSession.svelte.ts', async (importOriginal) => {
	const real = await importOriginal<typeof import('#lib/voice/dictationSession.svelte.ts')>();
	return {
		...real,
		DictationSession: class extends real.DictationSession {
			leave(onleft: (text: string) => void) {
				left.answer = onleft;
			}
		}
	};
});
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
		useVoiceConfig: empty,
		useLending: empty,
		useLendActions: () => ({})
	};
});

let comp: ReturnType<typeof mount> | null = null;
const close = async () => {
	if (comp) await unmount(comp);
	comp = null;
	document.body.replaceChildren();
};
afterEach(async () => {
	await close();
	localStorage.clear();
});

async function open(id: string) {
	const session = { id, machine_id: 'm-1', adapter_id: 'claude-code', status: 'active' } as SessionListItem;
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
	});
	flushSync();
	await new Promise((r) => setTimeout(r, 0));
	flushSync();
}

it('puts words that come back late into the session they were said to', async () => {
	const [said, next] = ['aaaaaaaa-0000-0000-0000-000000000001', 'bbbbbbbb-0000-0000-0000-000000000002'];
	await open(said);
	await close();
	const answer = left.answer;
	await open(next);
	answer?.('buy some milk');
	flushSync();
	expect(drafts.get(composerKey(said))).toBe('buy some milk');
	expect(drafts.get(composerKey(next))).toBe('');
	expect(document.querySelector('textarea')?.value).toBe('');
});
