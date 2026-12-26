// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import LostJobCard from './LostJobCard.svelte';
import { endText, roomsText, spanText } from '#lib/workerJobText.ts';
import type { LostWorkerJob } from '@bindings/LostWorkerJob';

const flush = () => new Promise((r) => setTimeout(r, 0));

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const text = () => document.body.textContent ?? '';
const button = (label: string) =>
	[...document.querySelectorAll('button')].find((b) => b.textContent?.includes(label));

function job(over: Partial<LostWorkerJob> = {}): LostWorkerJob {
	return {
		session_id: '0d4c1f2e-9a7b-4c3d-8e1f-2a3b4c5d6e7f',
		has_session: true,
		name: 'Answer comments #7',
		end: 'out_of_memory',
		detail: 'OOMKilled (memory limit 8Gi)',
		dispatched_at: '2026-12-26T08:00:00Z',
		after_secs: 860,
		progress: { pushed: false, posted: false, known: true },
		...over
	} as LostWorkerJob;
}

async function render(j: LostWorkerJob, onrerun = vi.fn(async () => {}), ondismiss = vi.fn(async () => {})) {
	comp = mount(LostJobCard, { target: document.body, props: { job: j, onrerun, ondismiss } });
	await flush();
	return { onrerun, ondismiss };
}

describe('LostJobCard', () => {
	it('says what ended the job, how far it got, and links its session', async () => {
		await render(job());
		expect(text()).toContain('Ran out of memory after 14 minutes.');
		expect(text()).toContain('No push and no post seen in its log.');
		expect(document.querySelector('a')?.getAttribute('href')).toBe(
			'/sessions/0d4c1f2e-9a7b-4c3d-8e1f-2a3b4c5d6e7f'
		);
	});

	it('runs it again once for two quick clicks, and dismisses it', async () => {
		let done = () => {};
		const onrerun = vi.fn(() => new Promise<void>((r) => (done = r)));
		const { ondismiss } = await render(job(), onrerun);
		button('Run it again')?.click();
		button('Run it again')?.click();
		await flush();
		expect(onrerun).toHaveBeenCalledExactlyOnceWith(job().session_id);
		done();
		await flush();
		button('Dismiss')?.click();
		await flush();
		expect(ondismiss).toHaveBeenCalledExactlyOnceWith(job().session_id);
	});

	it('says on the button that the job had already posted', async () => {
		await render(job({ progress: { pushed: true, posted: true, known: true } }));
		expect(button('Already posted: run it again anyway')).toBeTruthy();
	});

	it('shows why nothing was started', async () => {
		await render(
			job(),
			vi.fn(async () => {
				throw new Error('already started again');
			})
		);
		button('Run it again')?.click();
		await flush();
		expect(text()).toContain('already started again');
	});

	it('has no session link for a job that never started, and no button when blocked', async () => {
		await render(
			job({ end: 'never_started', has_session: false, after_secs: null, rerun_blocked: 'env' })
		);
		expect(document.querySelector('a')).toBeNull();
		expect(button('Run it again')).toBeUndefined();
		expect(text()).toContain('It had not begun its work.');
		expect(text()).toContain("Can't be run again from here");
	});
});

it('puts ends, spans and shortages in words', () => {
	expect(endText(job({ end: 'no_room', after_secs: 14400, rooms: ['memory', 'disk'] }))).toBe(
		'Found no room in 4 hours: not enough memory and disk space.'
	);
	expect(endText(job({ end: 'evicted', after_secs: null }))).toBe('Was taken off its node.');
	expect(spanText(40, 'en')).toBe('40 seconds');
	expect(spanText(5400, 'en')).toBe('1.5 hours');
	expect(roomsText(['cpu'], 'en')).toBe('processor time');
});
