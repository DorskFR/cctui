// @vitest-environment happy-dom
import { QueryClient } from '@tanstack/svelte-query';
import { mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const { get, post } = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock('#lib/api.ts', async (original) => ({
	...(await original<typeof import('#lib/api.ts')>()),
	api: { get, post }
}));

import Host from './WorkerJobRows.host.test.svelte';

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

it('shows nothing when no job was lost and none waits', async () => {
	get.mockResolvedValue({ needs_you: [], waiting: [] });
	render();
	await vi.waitFor(() => expect(get).toHaveBeenCalledWith('/dispatch-records/worker-jobs'));
	expect(document.querySelector('section')).toBeNull();
});

it('lists lost jobs under "Needs you" and says what a waiting one waits for', async () => {
	get.mockResolvedValue({ needs_you: [lost], waiting: [waiting] });
	render();
	await vi.waitFor(() => expect(text()).toContain('Needs you'));
	expect(text()).toContain('Not known if it had pushed or posted.');
	expect(text()).toContain('Nightly');
	expect(text()).toMatch(/Waits for memory since 12\/2[67]\/26/);
});

it('runs a job again through its record and reads the list anew', async () => {
	get.mockResolvedValueOnce({ needs_you: [lost], waiting: [] });
	get.mockResolvedValue({ needs_you: [], waiting: [] });
	render();
	await vi.waitFor(() => expect(text()).toContain('Run it again'));
	[...document.querySelectorAll('button')].find((b) => b.textContent?.includes('Run it again'))?.click();
	await vi.waitFor(() => expect(document.querySelector('section')).toBeNull());
	expect(post).toHaveBeenCalledExactlyOnceWith('/dispatch-records/s-1/redispatch', {});
});
