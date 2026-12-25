import { describe, expect, it } from 'vitest';
import type { AccountProvider } from '#lib/queries/index.ts';
import { ProviderEdit } from './editor.svelte';

const row = (provider: string, over: Partial<AccountProvider> = {}): AccountProvider =>
	({
		id: 'p1',
		account_id: 'a1',
		provider,
		family: provider,
		managed: false,
		model_aliases: { fast: 'model-a' },
		soft_limits: { five_hour: { cap_pct: 80, bypass_minutes: null, pace_cap: null } },
		rate_limits: { rpm: 5, tpm: null },
		usage_notices: { enabled: true, step_pct: 20 },
		settings_json: {},
		provider_settings: {},
		models: [{ model: 'model-a', label: 'A' }],
		...over
	}) as unknown as AccountProvider;

describe('ProviderEdit.body', () => {
	it('sends the settings of a Codex account', () => {
		const edit = new ProviderEdit(row('openai', { settings_json: { hide_agent_reasoning: true } }));
		edit.settings = { ...edit.settings, 'history.persistence': 'none' };
		expect(edit.body()).toEqual({
			settings_json: { hide_agent_reasoning: true, 'history.persistence': 'none' }
		});
	});

	it('sends nothing that was not changed', () => {
		for (const kind of ['anthropic', 'openai', 'fireworks', 'google']) {
			const edit = new ProviderEdit(row(kind));
			edit.seedWindows(['five_hour', 'seven_day']);
			expect(edit.body(), kind).toEqual({});
		}
	});

	it('sends an emptied map, which is how it is cleared', () => {
		const edit = new ProviderEdit(row('anthropic', { settings_json: { editorMode: 'vim' } }));
		edit.aliasRows = [];
		edit.settings = {};
		expect(edit.body()).toEqual({ model_aliases: {}, settings_json: {} });
	});

	it('sends the auto-redeem policy beside the other gateway settings', () => {
		const edit = new ProviderEdit(row('openai', { provider_settings: { other: 1 } }));
		edit.autoReset.enabled = true;
		expect(edit.body()).toEqual({
			provider_settings: { other: 1, auto_limit_reset: { ...edit.autoReset } }
		});
	});
});

describe('ProviderEdit.unclaimedDiff', () => {
	it('counts a merged and a removed key that has no row', () => {
		const edit = new ProviderEdit(row('anthropic', { settings_json: { old: 1, env: { A: '1' } } }));
		expect(edit.unclaimedDiff([])).toBe(0);
		edit.settings = { editorMode: 'vim', env: { A: '2' } };
		expect(edit.unclaimedDiff([])).toBe(3);
	});
});
