// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SessionSettings } from '@bindings/SessionSettings';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';
import SessionSettingsModal from './SessionSettingsModal.svelte';

const h = vi.hoisted(() => ({
	settings: undefined as unknown,
	guard: undefined as unknown,
	set: vi.fn(async () => ({})),
	archive: vi.fn(async () => {})
}));
vi.mock('#lib/queries/index.ts', () => ({ useSessionActions: () => ({ setAutoArchive: h.archive }) }));
vi.mock('#lib/queries/sessionSettings.ts', () => ({
	useSessionSettings: () => ({ data: h.settings, isLoading: false, error: null }),
	useSessionSettingsActions: () => ({ set: h.set })
}));
vi.mock('#lib/queries/toolGuard.ts', () => ({
	useToolGuard: () => ({ data: h.guard }),
	useToolGuardActions: () => ({ set: vi.fn() })
}));

const settings = (over: Partial<SessionSettings> = {}): SessionSettings => ({
	skip_rules: false,
	allow_worktrees: false,
	worktrees_blocked: true,
	locked: [
		{ setting: 'hook_policy', on: true },
		{ setting: 'soft_limits', on: true },
		{ setting: 'secret_scrubbing', on: false }
	],
	...over
});

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => setCapabilitiesForTest(null));
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

function render(adapter_id = 'claude-code') {
	comp = mount(SessionSettingsModal, {
		target: document.body,
		props: {
			session: { id: 's1', adapter_id } as SessionListItem,
			onkeepalive: vi.fn(),
			onclose: vi.fn()
		}
	});
	flushSync();
}
const row = (key: string) => document.querySelector<HTMLElement>(`[data-setting="${key}"]`);
const press = (key: string) => {
	row(key)!.querySelector<HTMLElement>('input, [role="switch"]')!.click();
	flushSync();
};

it('lifts the worktree block for this session only', () => {
	h.settings = settings();
	render();
	press('worktrees');
	expect(h.set).toHaveBeenCalledWith('s1', { allow_worktrees: true });
});

it('shows the safety settings without anything to press', () => {
	h.settings = settings();
	render();
	for (const key of ['hook_policy', 'soft_limits', 'secret_scrubbing']) {
		expect(row(key), key).not.toBeNull();
		expect(row(key)!.querySelector('input, button, [role="switch"]'), key).toBeNull();
	}
});

it('offers no worktree switch where nothing is blocked', () => {
	h.settings = settings({ worktrees_blocked: false });
	render();
	expect(row('worktrees')).toBeNull();
	h.settings = settings();
	if (comp) unmount(comp);
	render('codex');
	expect(row('worktrees')).toBeNull();
});
