// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/queries/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/queries/index.ts')>()),
	useAccounts: () => ({ data: undefined })
}));
import type { SessionListItem } from '@bindings/SessionListItem';
import { flushSync, mount, unmount } from 'svelte';
import SessionCard from '../SessionCard.svelte';

let comp: ReturnType<typeof mount> | null = null;

afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function row(extra: Partial<SessionListItem> = {}): HTMLElement {
	const session = {
		id: 'sess-1',
		parent_id: null,
		machine_id: 'm1',
		machine_name: 'dev1',
		working_dir: '/w/app',
		status: 'active',
		liveness: 'active',
		bucket: 'working',
		token_usage: {
			tokens_in: 1_000_000,
			tokens_out: 58_000,
			cache_read_tokens: 23_000_000,
			cache_creation_tokens: 942_000,
			cost_usd: 2.38
		},
		metadata: {},
		adapter_id: 'claude-code',
		model: 'claude-opus-4-8',
		effort: 'high',
		auto_approve: false,
		cache_cold: false,
		hibernated: false,
		pinned: false,
		labels: [],
		unread_count: 0,
		tool_use_count: 0,
		has_token_credentials: false,
		account_traffic_observed: false,
		pr_links: [],
		last_message_text: 'hello',
		...extra
	} as SessionListItem;
	const host = document.createElement('div');
	document.body.appendChild(host);
	comp = mount(SessionCard, { target: host, props: { session, onopen: () => {}, variant: 'row' } });
	flushSync();
	return host;
}

const shown = (host: HTMLElement) => host.querySelector('.time time')?.getAttribute('datetime');

describe('list row time', () => {
	const lastMessage = '2026-11-22T09:00:00.000Z';
	const archived = '2026-12-22T09:00:00.000Z';

	it('shows an archived row its archive time when that came after its last message', () => {
		const host = row({ status: 'archived', last_message_at: lastMessage, archived_at: archived });
		expect(shown(host)).toBe(archived);
	});

	it('keeps the last message when it came after the archive', () => {
		const host = row({ status: 'archived', last_message_at: archived, archived_at: lastMessage });
		expect(shown(host)).toBe(archived);
	});

	it('keeps the last message on a row that is not archived', () => {
		expect(shown(row({ last_message_at: lastMessage }))).toBe(lastMessage);
	});

	it('shows the archive time of an archived row that never had a message', () => {
		expect(shown(row({ status: 'archived', archived_at: archived }))).toBe(archived);
	});
});
