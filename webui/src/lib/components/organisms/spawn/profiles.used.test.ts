import { describe, expect, it } from 'vitest';
import type { AccountUsageEntry, OAuthAccount } from '#lib/queries/index.ts';
import { accountUsedPct } from './profiles';

const accounts = [
	{
		id: 'both',
		name: 'both',
		providers: [
			{ id: 'claude', provider: 'anthropic', soft_limits: null },
			{ id: 'chatgpt', provider: 'openai', soft_limits: { session: { cap_pct: 20 } } }
		]
	}
] as unknown as OAuthAccount[];
const usage = (account_id: string, session: number, weekly: number) =>
	({
		account: 'both',
		account_id,
		windows: [
			{ key: 'session', kind: 'session', utilization: session },
			{ key: 'weekly_all', kind: 'weekly_all', utilization: weekly }
		]
	}) as unknown as AccountUsageEntry;

describe('how full an account is', () => {
	const rows = [usage('claude', 30, 95), usage('chatgpt', 25, 60)];

	it('is the number of the login the harness uses, against its own cap', () => {
		expect(accountUsedPct(rows, accounts, 'both', 'claude-code')).toBe(95);
		expect(accountUsedPct(rows, accounts, 'both', 'codex')).toBe(25);
	});

	it('is unknown without a reading or a login for the harness', () => {
		expect(accountUsedPct([rows[0]], accounts, 'both', 'codex')).toBeNull();
		expect(accountUsedPct(rows, accounts, 'both', 'gemini')).toBeNull();
		expect(accountUsedPct(rows, accounts, 'gone', 'codex')).toBeNull();
	});
});
