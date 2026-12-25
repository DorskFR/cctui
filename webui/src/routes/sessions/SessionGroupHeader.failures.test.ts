// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { FailedDispatch } from '@bindings/FailedDispatch';

const { failures } = vi.hoisted(() => ({ failures: { list: [] as FailedDispatch[] } }));
vi.mock('#lib/queries/failedDispatches.ts', async (importOriginal) => {
	const real = await importOriginal<typeof import('#lib/queries/failedDispatches.ts')>();
	return {
		...real,
		// Like the shared query: its cached list is there even when switched off.
		useFailedDispatches: () => ({
			get data() {
				return failures.list;
			}
		})
	};
});

import { m } from '#lib/paraglide/messages.js';
import type { SessionsPage } from './sessionsPage.svelte';
import SessionGroupHeader from './SessionGroupHeader.svelte';

const failure = (id: string, over: Partial<FailedDispatch> = {}): FailedDispatch =>
	({ session_id: id, dispatched_at: new Date().toISOString(), ...over }) as FailedDispatch;
const sp = {
	sortOf: () => ({ sort: 'activity', sortDir: 'desc' }),
	selectSort: () => {},
	hiddenSections: new Set<string>(),
	toggleSection: () => {},
	archiveSection: () => {},
	archiving: false
} as unknown as SessionsPage;

let comp: ReturnType<typeof mount> | null = null;
afterEach(async () => {
	if (comp) await unmount(comp);
	comp = null;
	document.body.replaceChildren();
});

function render(key: string, list: FailedDispatch[]) {
	failures.list = list;
	comp = mount(SessionGroupHeader, { target: document.body, props: { sp, key, label: key, count: 2, bucket: key } });
	flushSync();
	return document.querySelector('a[href="/dispatch-failures"]');
}

describe('failed dispatches in the section header', () => {
	it('are counted in the Dispatched section, without the dismissed and rerun ones', () => {
		const link = render('dispatched', [
			failure('a'),
			failure('b', { dispatched_at: '2026-01-01T00:00:00Z' }),
			failure('gone', { dismissed: true }),
			failure('rerun', { superseded_by: 'next' })
		]);
		expect(link?.textContent?.trim()).toBe(m.dispatch_failed_count({ count: 2 }));
	});

	it('leave no trace elsewhere or when there are none', async () => {
		expect(render('working', [failure('a')])).toBeNull();
		await unmount(comp!);
		expect(render('dispatched', [failure('gone', { dismissed: true })])).toBeNull();
	});
});
