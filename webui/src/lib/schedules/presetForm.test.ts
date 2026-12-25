import { describe, expect, it } from 'vitest';
import type { LaunchPreset } from '@bindings/LaunchPreset';
import { withExternalSources } from '#lib/webhooks/externalSources.ts';
import { emptyForm, formFromPreset, requestFromForm, requestFromPreset } from './presetForm';

const template = {
	effort: 'high',
	service_tier: null,
	label_ids: ['l1'],
	context: { items: ['notes'], auto: false },
	profile_id: 'prof-1',
	auto_archive: true,
	attachment_names: ['brief.md']
};

const preset = (over: Partial<LaunchPreset> = {}): LaunchPreset => ({
	id: 'p1',
	user_id: 'u1',
	name: 'Morning report',
	prompt: 'Summarise the night',
	machine_id: 'm1',
	working_dir: '/home/alice/widgets',
	adapter_id: 'claude-code',
	model: 'opus',
	permission_mode: 'auto',
	account_id: 'a1',
	pool_id: null,
	no_account: false,
	dispatcher_id: null,
	profile: null,
	external_sources: true,
	fresh_secs: 900,
	on_stale: 'new',
	max_batch: 4,
	cron: '0 7 * * 1-5',
	timezone: 'Asia/Tokyo',
	enabled: true,
	overlap: 'skip',
	next_fire_at: '2026-11-20T22:00:00Z',
	last_fire_at: null,
	then_preset_id: 'p2',
	notify_url: null,
	env_keys: ['FEED_TOKEN'],
	template,
	created_at: '2026-11-01T00:00:00Z',
	updated_at: '2026-11-01T00:00:00Z',
	...over
});

describe('what a later run starts from', () => {
	it('is kept as stored, changes when picked and is left to the server when untouched', () => {
		const p = preset();
		const form = formFromPreset(p, 'UTC');
		expect(form.on_stale).toBe('new');
		expect(requestFromForm(form, { schedule: true, base: p }).on_stale).toBe('new');
		const picked = { ...form, on_stale: 'followup' as const };
		expect(requestFromForm(picked, { schedule: true, base: p }).on_stale).toBe('followup');
		expect(requestFromForm(emptyForm({ timezone: 'UTC' }), { schedule: true }).on_stale).toBeNull();
	});
});

describe('the external-sources round trip', () => {
	it('sends the GET object back with only external_sources flipped, template and env names kept', () => {
		const p = preset({ external_sources: false });
		const body = withExternalSources(p) as Record<string, unknown>;
		expect(body.external_sources).toBe(true);
		expect(body.template).toEqual(template);
		expect(body.env_keys).toEqual(['FEED_TOKEN']);
		expect(body).not.toHaveProperty('env');
		const { external_sources: _a, ...rest } = body;
		const { external_sources: _b, env_keys: _c, env: _d, ...fromForm } = requestFromPreset(p);
		expect(rest).toMatchObject(fromForm);
	});
});
