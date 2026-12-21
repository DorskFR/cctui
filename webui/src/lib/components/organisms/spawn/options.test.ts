import { describe, expect, it } from 'vitest';
import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';
import {
	accountAdapters,
	accountBacksAdapter,
	accountPickOptions,
	adapterForProvider,
	adapterLabel,
	compatiblePools,
	effectiveAdapterFor,
	NO_ACCOUNT,
	poolName,
	POOL_PREFIX,
	staleAccountPick,
	poolValue,
	providerForAdapter,
	contextPackEnv,
	CONTEXT_PACK_ENV,
	withAliasTargets,
	autoHint,
	modes,
	modesFor
} from './options';

const provider = (p: string): AccountProvider => ({ provider: p, id: `id-${p}` }) as AccountProvider;
const account = (...providers: string[]): OAuthAccount =>
	({ name: 'acct', providers: providers.map(provider) }) as OAuthAccount;

describe('adapterForProvider', () => {
	it('maps the openai family to codex, everything else to claude-code', () => {
		expect(adapterForProvider('openai')).toBe('codex');
		expect(adapterForProvider('openai-compatible')).toBe('codex');
		expect(adapterForProvider('anthropic')).toBe('claude-code');
		expect(adapterForProvider('anthropic-compatible')).toBe('claude-code');
	});

	// Mirrors the server's Family: fireworks is its own family, run by OpenCode
	// only. Mapped to claude-code, a fireworks-only account was offered under
	// Claude Code and the spawn failed with "has no anthropic provider".
	it('maps fireworks to opencode, never to claude-code', () => {
		expect(adapterForProvider('fireworks')).toBe('opencode');
	});
});

describe('adapterLabel', () => {
	it('names every harness and never calls an unknown one Claude Code', () => {
		expect(adapterLabel('claude-code')).toBe('Claude Code');
		expect(adapterLabel('codex')).toBe('Codex');
		expect(adapterLabel('opencode')).toBe('OpenCode');
		expect(adapterLabel('gemini')).toBe('Gemini CLI');
		expect(adapterLabel('kilo')).toBe('kilo');
	});
});

describe('accountAdapters', () => {
	it('is the provider-family union, in stable order', () => {
		expect(accountAdapters(account('anthropic', 'openai'))).toEqual([
			'claude-code',
			'codex',
			'qwen',
			'goose'
		]);
		expect(accountAdapters(account('openai', 'anthropic-compatible'))).toEqual([
			'claude-code',
			'codex',
			'qwen',
			'goose'
		]);
		expect(accountAdapters(account('anthropic'))).toEqual(['claude-code']);
		expect(accountAdapters(account('openai-compatible'))).toEqual(['codex', 'qwen', 'goose']);
		expect(accountAdapters(account())).toEqual([]);
	});

	it('an openai credential backs the OpenAI-wire ACP agents too', () => {
		expect(accountBacksAdapter(account('openai'), 'qwen')).toBe(true);
		expect(accountBacksAdapter(account('anthropic'), 'goose')).toBe(false);
	});

	it('gives a fireworks account the opencode harness only', () => {
		expect(accountAdapters(account('fireworks'))).toEqual(['opencode']);
		expect(accountAdapters(account('anthropic', 'fireworks'))).toEqual(['claude-code', 'opencode']);
		expect(accountBacksAdapter(account('fireworks'), 'claude-code')).toBe(false);
		expect(accountBacksAdapter(account('fireworks'), 'codex')).toBe(false);
		expect(accountBacksAdapter(account('fireworks'), 'opencode')).toBe(true);
	});
});

describe('compatiblePools', () => {
	const acct = (id: string, ...providers: string[]): OAuthAccount =>
		({ id, name: id, providers: providers.map(provider) }) as unknown as OAuthAccount;
	const pool = (id: string, ...members: string[]) => ({
		id,
		members: members.map((account_id) => ({ account_id }))
	});
	const accounts = [acct('claude', 'anthropic'), acct('spark', 'fireworks'), acct('gpt', 'openai')];

	it('drops a pool whose known members all lack the harness family', () => {
		const pools = [pool('spark-only', 'spark'), pool('mixed', 'spark', 'claude'), pool('gpt', 'gpt')] as never[];
		const ids = (h: string) => compatiblePools(pools, accounts, h).map((p: { id: string }) => p.id);
		expect(ids('claude-code')).toEqual(['mixed']);
		expect(ids('codex')).toEqual(['gpt']);
	});

	it('keeps a pool with a member it cannot see, and an empty pool', () => {
		const pools = [pool('shared', 'spark', 'someone-else'), pool('empty')] as never[];
		expect(compatiblePools(pools, accounts, 'claude-code')).toHaveLength(2);
	});
});

describe('providerForAdapter', () => {
	it('returns the credential backing the harness family', () => {
		const a = account('anthropic', 'openai');
		expect(providerForAdapter(a, 'claude-code')?.provider).toBe('anthropic');
		expect(providerForAdapter(a, 'codex')?.provider).toBe('openai');
	});
	it('is undefined without an account or a matching family', () => {
		expect(providerForAdapter(undefined, 'codex')).toBeUndefined();
		expect(providerForAdapter(account('anthropic'), 'codex')).toBeUndefined();
	});
});

describe('effectiveAdapterFor', () => {
	it('keeps the user pick with no account', () => {
		expect(effectiveAdapterFor(undefined, 'codex')).toBe('codex');
	});
	it('keeps the user pick when the account offers that family', () => {
		expect(effectiveAdapterFor(account('anthropic', 'openai'), 'codex')).toBe('codex');
	});
	it('falls back to the account first family when the pick is not offered', () => {
		expect(effectiveAdapterFor(account('anthropic'), 'codex')).toBe('claude-code');
		expect(effectiveAdapterFor(account('openai-compatible'), 'claude-code')).toBe('codex');
	});
});

describe('accountBacksAdapter', () => {
	// The submitted harness is the user's pick, gated by this predicate, NOT
	// rewritten by effectiveAdapterFor. A named anthropic-only account that
	// can't back codex blocks the spawn instead of silently submitting claude.
	it('is true with no account (Auto / No account runs any harness)', () => {
		expect(accountBacksAdapter(undefined, 'codex')).toBe(true);
		expect(accountBacksAdapter(undefined, 'claude-code')).toBe(true);
	});
	it('is true only when the account has a provider of that family', () => {
		expect(accountBacksAdapter(account('anthropic', 'openai'), 'codex')).toBe(true);
		expect(accountBacksAdapter(account('anthropic'), 'claude-code')).toBe(true);
	});
	it('is false when the account cannot back the picked harness', () => {
		// The exact regression: anthropic-only account + codex pick. The old
		// effectiveAdapterFor would coerce this to claude-code; the predicate now
		// rejects it so the submitted adapter_id is never silently swapped.
		expect(accountBacksAdapter(account('anthropic'), 'codex')).toBe(false);
		expect(effectiveAdapterFor(account('anthropic'), 'codex')).toBe('claude-code');
		expect(accountBacksAdapter(account('openai-compatible'), 'claude-code')).toBe(false);
	});
});

describe('withAliasTargets', () => {
	it('annotates aliased families and leaves the rest untouched', () => {
		const models = [
			{ v: '', label: 'Default', disabled: false },
			{ v: 'opus', label: 'Opus', disabled: false },
			{ v: 'sonnet', label: 'Sonnet', disabled: false }
		];
		expect(withAliasTargets(models, { opus: 'claude-opus-4-8[1m]' })).toEqual([
			{ v: '', label: 'Default', disabled: false },
			{ v: 'opus', label: 'Opus (claude-opus-4-8[1m])', disabled: false },
			{ v: 'sonnet', label: 'Sonnet', disabled: false }
		]);
		expect(withAliasTargets(models, null)).toEqual(models);
	});
});

describe('pool picker values', () => {
	it('round-trips a pool name through the sentinel', () => {
		expect(poolName(poolValue('personal'))).toBe('personal');
		// A pool named exactly like an account must stay distinguishable: the
		// value carries the kind, the name alone never does.
		expect(poolValue('acct')).not.toBe('acct');
	});

	it('reads every other picker value as not-a-pool', () => {
		expect(poolName('')).toBeUndefined();
		expect(poolName('acct')).toBeUndefined();
		expect(poolName(NO_ACCOUNT)).toBeUndefined();
	});
});

describe('contextPackEnv', () => {
	const pack = (over: Partial<Record<string, string>> = {}) => ({
		context_pack_url: '',
		context_pack_ref: '',
		context_pack_subdir: '',
		context_pack_token: '',
		...over
	});

	it('maps only the filled fields, trimmed', () => {
		expect(contextPackEnv(pack({ context_pack_url: '  https://x/y  ' }))).toEqual({
			CONTEXT_PACK_URL: 'https://x/y'
		});
	});

	it('is empty when nothing is set (blanks add no env)', () => {
		expect(contextPackEnv(pack({ context_pack_ref: '   ' }))).toEqual({});
	});

	it('overrides a duplicate raw env row when spread last', () => {
		const raw = { CONTEXT_PACK_URL: 'https://typo', OTHER: 'keep' };
		expect({ ...raw, ...contextPackEnv(pack({ context_pack_url: 'https://real' })) }).toEqual({
			CONTEXT_PACK_URL: 'https://real',
			OTHER: 'keep'
		});
	});

	it('emits keys the env-key pattern accepts', () => {
		for (const key of Object.values(CONTEXT_PACK_ENV)) expect(key).toMatch(/^[A-Z_][A-Z0-9_]*$/);
	});
});

describe('staleAccountPick', () => {
	const accounts = [account('anthropic')];

	it('flags a named account that no longer exists', () => {
		expect(staleAccountPick('gone', accounts)).toBe(true);
		expect(staleAccountPick('acct', accounts)).toBe(false);
	});

	it('never flags Auto, no-account, or a pool pick', () => {
		// A pool is neither Auto nor a named account: it must survive the
		// stale-account sweep or the picker snaps back to Auto on every click.
		expect(staleAccountPick('', accounts)).toBe(false);
		expect(staleAccountPick(NO_ACCOUNT, accounts)).toBe(false);
		expect(staleAccountPick(poolValue('personal'), accounts)).toBe(false);
		expect(staleAccountPick(poolValue('personal'), [])).toBe(false);
	});
});

describe('accountPickOptions', () => {
	const acct = (id: string, providers: string[] = ['anthropic']): OAuthAccount =>
		({ id, name: id, emoji: null, providers: providers.map(provider) }) as unknown as OAuthAccount;
	const build = (over: Partial<Parameters<typeof accountPickOptions>[0]> = {}) =>
		accountPickOptions({
			accounts: [acct('alpha'), acct('beta')],
			pools: [{ id: 'p1', name: 'work' }] as never,
			harness: 'claude-code',
			usedPct: (id) => (id === 'alpha' ? 100 : null),
			...over
		});

	it('offers only the accounts and pools that can back the harness', () => {
		const opts = build({
			accounts: [acct('claude'), acct('spark', ['fireworks']), acct('gpt', ['openai'])],
			pools: [
				{ id: 'p1', name: 'work', members: [{ account_id: 'claude' }] },
				{ id: 'p2', name: 'spark', members: [{ account_id: 'spark' }] }
			] as never
		});
		expect(opts.map((o) => o.value)).toEqual([`${POOL_PREFIX}p1`, 'claude', '', NO_ACCOUNT]);
		const codex = build({
			accounts: [acct('claude'), acct('spark', ['fireworks']), acct('gpt', ['openai'])],
			pools: [],
			harness: 'codex'
		});
		expect(codex.map((o) => o.value)).toEqual(['gpt', '', NO_ACCOUNT]);
	});

	it('sections pools, then accounts, then the sentinels', () => {
		expect(build().map((o) => o.group)).toEqual([
			'Pools',
			'Accounts',
			'Accounts',
			'Other',
			'Other'
		]);
	});

	it('keeps the value space unchanged, with Auto as the empty value', () => {
		expect(build().map((o) => o.value)).toEqual([
			`${POOL_PREFIX}p1`,
			'alpha',
			'beta',
			'',
			NO_ACCOUNT
		]);
	});

	it('keeps the usage hint on accounts and drops the per-row pool hint', () => {
		const opts = build();
		expect(opts.find((o) => o.value === 'alpha')?.hint).toBe('100%');
		expect(opts.find((o) => o.value === 'beta')?.hint).toBeUndefined();
		expect(opts[0].hint).toBeUndefined();
	});

	it('filters accounts that do not back the harness', () => {
		expect(build({ harness: 'codex' }).map((o) => o.value)).toEqual([
			`${POOL_PREFIX}p1`,
			'',
			NO_ACCOUNT
		]);
	});
});

describe('the auto permission hint', () => {
	const autoOf = (harness: string | null) => modesFor(harness).find((md) => md.v === 'auto')?.hint;

	it('names what auto launches for each harness', () => {
		expect(autoOf('claude-code')).toBe('Classifier approves safe actions, blocks risky ones');
		expect(autoOf('codex')).toBe('Workspace sandbox, asks when it needs more');
		expect(autoOf('opencode')).toBe('Read-only reviewer agent, like Ask');
		expect(autoHint('goose')).toBe('Asks only before risky tools');
		for (const acp of ['gemini', 'qwen', 'antigravity']) {
			expect(autoHint(acp)).toBe('Accepts edits, asks before commands');
		}
	});

	it('never promises claude a sandbox, and stays neutral without a harness', () => {
		expect(autoOf('claude-code')).not.toMatch(/sandbox/i);
		expect(autoOf(null)).toBe("The harness's own auto-approval");
		expect(modes.find((md) => md.v === 'auto')?.hint).toBe("The harness's own auto-approval");
	});
});
