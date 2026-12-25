// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';
import { harnessCapabilities } from '#lib/harnesses.ts';
import { m } from '#lib/paraglide/messages.js';
import ConversationPane from '../ConversationPane.svelte';

const calls = vi.hoisted(() => ({ fork: vi.fn(), resume: vi.fn() }));
const blank = vi.hoisted(() => () => ({ default: () => ({}) }));

vi.mock('./DrawerHeader.svelte', blank);
vi.mock('./DrawerToolbar.svelte', blank);
vi.mock('./ActivityBanner.svelte', blank);
vi.mock('./DrawerBanners.svelte', blank);
vi.mock('./AutoArchiveNotice.svelte', blank);
vi.mock('./TaskPanel.svelte', blank);
vi.mock('./SessionEventsPanel.svelte', blank);
vi.mock('./Conversation.svelte', blank);
vi.mock('./PaneOverlays.svelte', blank);

vi.mock('./paneModel.svelte', () => ({
	PaneModel: class {
		constructor(private o: { opened: SessionListItem }) {}
		get session() {
			return this.o.opened;
		}
		get id() {
			return this.session.id;
		}
		get archived() {
			return this.session.status === 'archived';
		}
		get harnessCaps() {
			return harnessCapabilities(this.session.adapter_id);
		}
		lines = [];
		viewKey = 'v';
		scroll = { textarea: null };
		line = { members: new Set() };
		stream = {};
		search = {};
		sa = { resume: calls.resume };
		fork = { openDialog: calls.fork };
		forkSelect = {};
		pins = {};
		plugins = { current: null, open: null, buttons: [] };
		renderer = {};
		earlier = {};
		voice = { caps: {} };
		actions = {};
		history = {};
		thread = {};
		quickReplies = {};
		bookmarks = {};
	}
}));

vi.mock('#lib/queries/index.ts', async (importOriginal) => {
	const empty = () => ({ data: undefined });
	return {
		...(await importOriginal<typeof import('#lib/queries/index.ts')>()),
		useSessionAttachments: empty,
		useMachineResources: empty,
		useScheduledMessages: empty,
		useScheduledActions: () => ({})
	};
});

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	setCapabilitiesForTest(null);
	vi.clearAllMocks();
	document.body.innerHTML = '';
});

const buttons = () => [...document.querySelectorAll<HTMLButtonElement>('[data-journey="composer"] button')];
const text = (b: Element) => b.textContent?.trim();
const press = (label: string) => {
	buttons()
		.find((b) => text(b) === label)
		?.click();
	flushSync();
};

function open(adapter_id: string, off: ('machine_spawn' | 'automation')[] = []) {
	setCapabilitiesForTest({
		features: (['machine_spawn', 'automation'] as const).filter((f) => !off.includes(f)),
		switchable: ['machine_spawn', 'automation']
	});
	const session = { id: 's1', machine_id: 'm1', adapter_id, status: 'archived' } as SessionListItem;
	const onFollowup = vi.fn();
	comp = mount(ConversationPane, { target: document.body, props: { session, onFollowup } });
	flushSync();
	return {
		session,
		onFollowup,
		labels: buttons().map(text),
		primary: buttons()
			.filter((b) => b.classList.contains('btn-primary'))
			.map(text)
	};
}

const script = m.composer_new_from_script();
const fork = m.composer_fork();
const resume = m.composer_resume();
const followup = m.composer_followup_send();

describe('the composer of an archived session', () => {
	it.each([
		['claude-code', [script, fork, resume, followup]],
		['codex', [script, resume, followup]],
		['opencode', [script, followup]],
		['gemini', [script, resume, followup]],
		['a-harness-nobody-knows', [script, followup]]
	])('on %s offers what the harness can do, Follow-up first', (adapter, labels) => {
		expect(open(adapter)).toMatchObject({ labels, primary: [followup] });
	});

	it.each([
		['claude-code', [script, fork, resume], resume],
		['codex', [script, resume], resume],
		['opencode', [script], script]
	])('on %s without automation keeps one primary', (adapter, labels, primary) => {
		expect(open(adapter, ['automation'])).toMatchObject({ labels, primary: [primary] });
	});

	it('offers only the script without machine spawn', () => {
		expect(open('claude-code', ['machine_spawn'])).toMatchObject({ labels: [script], primary: [script] });
	});

	it('follows up on the archived session with no instruction', () => {
		const { session, onFollowup } = open('claude-code');
		press(followup);
		expect(onFollowup.mock.calls).toEqual([[session, undefined, undefined]]);
	});

	it('forks and resumes through the pane', () => {
		open('claude-code');
		press(fork);
		expect(calls.fork).toHaveBeenCalledTimes(1);
		press(resume);
		expect(calls.resume).toHaveBeenCalledTimes(1);
	});
});
