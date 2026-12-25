// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PrivacyScanJob } from '@bindings/PrivacyScanJob';
import type { RescrubRequest } from '@bindings/RescrubRequest';

const rescrub = vi.hoisted(() => ({
	start: vi.fn(),
	poll: vi.fn(),
	cancel: vi.fn(),
	settled: vi.fn()
}));
vi.mock('#lib/queries/settings.ts', () => ({ useRescrub: () => rescrub }));
vi.mock('#lib/settings.svelte.ts', () => ({ settings: { secretScrubOutbound: false } }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));

import RescrubPanel from './RescrubPanel.svelte';
import { m } from '#lib/paraglide/messages.js';
import { ApiError } from '#lib/api.ts';
import { toasts } from '#lib/toast.svelte.ts';

const SINCE = '2026-12-18T12:00:00Z';
const preview: PrivacyScanJob = {
	id: 'job-1',
	status: 'completed',
	dry_run: true,
	cancel_requested: false,
	rows_total: 40,
	rows_scanned: 40,
	rows_changed: 12,
	substitutions: 15,
	by_category: {},
	categories: [],
	error: null,
	created_at: '2026-12-25T12:00:00Z',
	finished_at: '2026-12-25T12:00:05Z',
	local_transcripts: null,
	session_ids: null,
	since: SINCE
};

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

const button = (label: string, scope: ParentNode = document) =>
	[...scope.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === label);
const applyButton = () => button(m.settings_rescrub_apply({ count: 12 }));

/** The panel as it opens after a reload: the server still has the preview. */
async function reopen() {
	rescrub.poll.mockResolvedValue(preview);
	rescrub.start.mockImplementation(async (req: RescrubRequest) => ({ ...preview, ...req, id: 'job-2' }));
	comp = mount(RescrubPanel, { target: document.body });
	await vi.waitFor(() => expect(applyButton()).toBeTruthy());
}

describe('RescrubPanel', () => {
	it('applies the period of the preview, not the one the control shows', async () => {
		await reopen();
		applyButton()?.click();
		await vi.waitFor(() => expect(document.querySelector('dialog[open]')).toBeTruthy());
		button(m.settings_rescrub_confirm_ok(), document.querySelector('dialog[open]') as HTMLElement)?.click();
		await vi.waitFor(() => expect(rescrub.start).toHaveBeenCalledOnce());
		expect(rescrub.start).toHaveBeenCalledWith({ dry_run: false, session_ids: null, since: SINCE, preview: 'job-1' });
	});

	it('asks for a new preview when the server refuses the old one', async () => {
		await reopen();
		rescrub.start.mockRejectedValue(new ApiError(409, 'conflict', 'preview_patterns'));
		applyButton()?.click();
		await vi.waitFor(() => expect(document.querySelector('dialog[open]')).toBeTruthy());
		button(m.settings_rescrub_confirm_ok(), document.querySelector('dialog[open]') as HTMLElement)?.click();
		await vi.waitFor(() => expect(applyButton()).toBeUndefined());
		expect(toasts.error).toHaveBeenCalledWith(m.settings_rescrub_preview_again());
	});

	it('shows the scan of another tab when that one is in the way', async () => {
		await reopen();
		rescrub.start.mockRejectedValue(new ApiError(409, 'conflict', 'scan_running'));
		rescrub.poll.mockResolvedValue({ ...preview, id: 'job-9', status: 'running', finished_at: null });
		applyButton()?.click();
		await vi.waitFor(() => expect(document.querySelector('dialog[open]')).toBeTruthy());
		button(m.settings_rescrub_confirm_ok(), document.querySelector('dialog[open]') as HTMLElement)?.click();
		await vi.waitFor(() => expect(button(m.settings_rescrub_cancel())).toBeTruthy());
		expect(toasts.error).toHaveBeenCalledWith(m.settings_rescrub_running_elsewhere());
	});

	it('drops the preview when another period is picked', async () => {
		await reopen();
		button(m.settings_rescrub_scope_30d())?.click();
		flushSync();
		expect(applyButton()).toBeUndefined();
		expect(rescrub.start).not.toHaveBeenCalled();
	});
});
