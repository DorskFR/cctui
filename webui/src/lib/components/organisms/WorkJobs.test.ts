// @vitest-environment happy-dom
import { QueryClient } from '@tanstack/svelte-query';
import { mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const { get, post } = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock('#lib/api.ts', async (original) => ({
	...(await original<typeof import('#lib/api.ts')>()),
	api: { get, post }
}));

import Host from './WorkJobs.host.test.svelte';

const lost = {
	session_id: 's-1',
	has_session: true,
	name: 'Answer comments #7',
	end: 'out_of_memory',
	dispatched_at: '2026-12-26T08:00:00Z',
	after_secs: 860,
	progress: { pushed: false, posted: false, known: false }
};
const waiting = {
	session_id: 's-2',
	name: 'Nightly',
	rooms: ['memory'],
	since: '2026-12-26T10:00:00Z'
};

let comp: ReturnType<typeof mount> | null = null;
let client: QueryClient;
beforeEach(() => {
	client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	get.mockReset();
	post.mockReset().mockResolvedValue({});
});
afterEach(async () => {
	if (comp) await unmount(comp);
	comp = null;
	client.clear();
	document.body.replaceChildren();
});

function render() {
	comp = mount(Host, { target: document.body, props: { client } });
}
const text = () => document.body.textContent ?? '';

const second = { ...lost, session_id: 's-3', name: 'Review #12', progress: { pushed: true, posted: true, known: true } };
const button = (label: string | RegExp) =>
	[...document.querySelectorAll('button')].find((b) =>
		typeof label === 'string' ? b.textContent?.trim() === label : label.test(b.textContent ?? '')
	) as HTMLButtonElement;
const boxes = () => [...document.querySelectorAll<HTMLInputElement>('input[type=checkbox]')];
const bell = () => document.querySelector<HTMLElement>('[data-tsu="NotificationCenter"] [aria-haspopup="dialog"]');
const openBell = () =>
	document
		.querySelector('[popover]')
		?.dispatchEvent(Object.assign(new Event('toggle'), { newState: 'open' }));
const entry = () => [...document.querySelectorAll<HTMLElement>('[data-id="work-jobs"]')];
async function opened(needs_you: object[], waits: object[] = []) {
	get.mockImplementation((path: string) =>
		Promise.resolve(path === '/dispatch-records/worker-jobs' ? { needs_you, waiting: waits } : {})
	);
	render();
	openBell();
	await vi.waitFor(() => expect(entry()).toHaveLength(1));
	[...entry()[0].querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Open')?.click();
	await vi.waitFor(() => expect(document.querySelector('[data-journey="lost-job"]')).toBeTruthy());
}

it('is one entry and one count in the bell however many there are, and names a single one', async () => {
	get.mockImplementation((path: string) =>
		Promise.resolve(
			path === '/dispatch-records/worker-jobs'
				? { needs_you: Array.from({ length: 9 }, (_, n) => ({ ...lost, session_id: `s-${n}` })), waiting: [waiting] }
				: {}
		)
	);
	render();
	await vi.waitFor(() => expect(bell()?.textContent).toContain('1'));
	expect(document.querySelector('dialog[open]')).toBeNull();
	openBell();
	await vi.waitFor(() => expect(entry()[0]?.textContent).toContain('9 work jobs stopped · 1 waits for room'));
	client.setQueryData(['dispatch-records', 'worker-jobs'], { needs_you: [lost], waiting: [] });
	await vi.waitFor(() => expect(entry()[0].textContent).toContain('Answer comments #7 · Out of memory after 14 min'));
});

it('says only what is out of the ordinary, and what a waiting one waits for', async () => {
	await opened([{ ...lost, progress: { pushed: false, posted: false, known: true } }, second], [waiting]);
	const rows = [...document.querySelectorAll('[data-journey="lost-job"]')].map((r) => r.textContent ?? '');
	expect(rows[0]).not.toMatch(/push|post/);
	expect(rows[1]).toContain('had already pushed and posted');
	expect(text()).toMatch(/Waits for memory since 12\/2[67]\/26/);
});

it('runs one again at once, and asks before several or one that had acted', async () => {
	await opened([{ ...lost, progress: { pushed: false, posted: false, known: true } }, second]);
	expect(button('Run again').disabled).toBe(true);
	boxes()[1].click();
	await vi.waitFor(() => expect(button('Run again').disabled).toBe(false));
	button('Run again').click();
	await vi.waitFor(() => expect(post).toHaveBeenCalledExactlyOnceWith('/dispatch-records/s-1/redispatch', {}));

	await vi.waitFor(() => expect(boxes()[0].disabled).toBe(false));
	boxes()[0].click();
	await vi.waitFor(() => expect(button('Run 2 again')).toBeTruthy());
	button('Run 2 again').click();
	await vi.waitFor(() => expect(text()).toContain('1 had already pushed or posted.'));
	expect(post).toHaveBeenCalledTimes(1);
});

it('takes dismissed jobs off at once, and tells the server only without Undo', async () => {
	await opened([lost, second]);
	boxes()[0].click();
	await vi.waitFor(() => expect(button('Dismiss 2')).toBeTruthy());
	button('Dismiss 2').click();
	await vi.waitFor(() => expect(text()).toContain('2 dismissed'));
	expect(document.querySelector('[data-journey="lost-job"]')).toBeNull();
	button('Undo').click();
	await vi.waitFor(() => expect(document.querySelectorAll('[data-journey="lost-job"]')).toHaveLength(2));
	expect(post).not.toHaveBeenCalled();

	await vi.waitFor(() => expect(boxes().length).toBe(3));
	boxes()[1].click();
	await vi.waitFor(() => expect(button('Dismiss').disabled).toBe(false));
	button('Dismiss').click();
	await vi.waitFor(() => expect(text()).toContain('1 dismissed'));
	window.dispatchEvent(new Event('pagehide'));
	await vi.waitFor(() => expect(post).toHaveBeenCalledExactlyOnceWith('/dispatch-records/s-1/dismiss', {}));
});

it('offers no second start for a job that cannot be run from here', async () => {
	await opened([{ ...lost, rerun_blocked: 'env', has_session: false }]);
	expect(text()).toContain('can’t be run again from here');
	expect(document.querySelector('[data-journey="lost-job"] a')).toBeNull();
	boxes()[0].click();
	await vi.waitFor(() => expect(button('Dismiss').disabled).toBe(false));
	expect(button('Run again').disabled).toBe(true);
});
