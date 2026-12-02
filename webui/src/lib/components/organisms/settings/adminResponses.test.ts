// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount, type Component } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

const endpoints = vi.hoisted(() => ({
	spawnDefaults: vi.fn(),
	speechSettings: vi.fn(),
	speechCatalog: vi.fn(),
	upstreamHosts: vi.fn(),
	harnessAutoupdate: vi.fn()
}));
const http = vi.hoisted(() => ({ get: vi.fn() }));
vi.mock('#lib/queries/index.ts', () => ({ endpoints }));
vi.mock('#lib/api.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/api.ts')>()),
	api: http
}));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));
vi.mock('#lib/harnesses.svelte.ts', () => ({ harnessTable: () => [] }));

import { m } from '#lib/paraglide/messages.js';
import {
	asEventRetentionInfo,
	asHarnessAutoupdateInfo,
	asRedteamOverview,
	asSpawnDefaultsInfo,
	asSpeechSettingsInfo,
	asUploadCapsInfo,
	asUpstreamHostsInfo
} from './adminResponses';
import HarnessUpdateGroup from './HarnessUpdateGroup.svelte';
import RedteamSection from './RedteamSection.svelte';
import SectionHost from './section.host.test.svelte';
import SpawnLimitsGroup from './SpawnLimitsGroup.svelte';
import SpeechGroup from './SpeechGroup.svelte';
import UpstreamHostsGroup from './UpstreamHostsGroup.svelte';

const LIMITS = { max_children: null, max_depth: null, max_tree_budget_usd: null };
const SOURCES = { max_children: 'default', max_depth: 'default', max_tree_budget_usd: 'default' };
const SPEECH = {
	enabled: false,
	base_url: '',
	stt_model: '',
	stt_language: null,
	stt_part_ms: null,
	tts_model: '',
	tts_voice: '',
	tts_format: 'opus',
	summary_model: ''
};

const REAL = {
	spawn: { effective: LIMITS, sources: SOURCES, settings: LIMITS, env: LIMITS, defaults: LIMITS },
	speech: { config: SPEECH, has_key: false, source: 'default', revision: '' },
	redteam: { current_version: '0.33.0', versions: [] },
	upstream: { hosts: [], source: 'default', env: [], managed: [] },
	harness: { instance: null, machines: [] },
	uploads: {
		effective: { max_files: 10, max_file_bytes: 1, max_total_bytes: 2 },
		defaults: { max_files: 10, max_file_bytes: 1, max_total_bytes: 2 },
		source: 'default',
		body_limit_bytes: 3,
		body_limit_env: 'X'
	},
	retention: { days: 90, default_days: 90, source: 'default' }
};
const JUNK: unknown[] = [[], {}, null, '<html>'];

describe('admin response shape checks', () => {
	it('pass a real body through', () => {
		expect(asSpawnDefaultsInfo(REAL.spawn)).toBe(REAL.spawn);
		expect(asSpeechSettingsInfo(REAL.speech)).toBe(REAL.speech);
		expect(asRedteamOverview(REAL.redteam)).toBe(REAL.redteam);
		expect(asUpstreamHostsInfo(REAL.upstream)).toBe(REAL.upstream);
		expect(asHarnessAutoupdateInfo(REAL.harness)).toBe(REAL.harness);
		expect(asUploadCapsInfo(REAL.uploads)).toBe(REAL.uploads);
		expect(asEventRetentionInfo(REAL.retention)).toBe(REAL.retention);
	});

	it.each(JUNK)('reject %j', (body) => {
		expect(asSpawnDefaultsInfo(body)).toBeNull();
		expect(asSpeechSettingsInfo(body)).toBeNull();
		expect(asRedteamOverview(body)).toBeNull();
		expect(asUpstreamHostsInfo(body)).toBeNull();
		expect(asHarnessAutoupdateInfo(body)).toBeNull();
		expect(asUploadCapsInfo(body)).toBeNull();
		expect(asEventRetentionInfo(body)).toBeNull();
	});

	it('reject a body missing a field its panel reads', () => {
		expect(asSpawnDefaultsInfo({ ...REAL.spawn, sources: null })).toBeNull();
		expect(asSpeechSettingsInfo({ ...REAL.speech, config: {} })).toBeNull();
		expect(asUpstreamHostsInfo({ ...REAL.upstream, managed: undefined })).toBeNull();
		expect(asHarnessAutoupdateInfo({ instance: [], machines: [] })).toBeNull();
	});
});

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.replaceChildren();
	vi.clearAllMocks();
});

const settle = async () => {
	for (let i = 0; i < 6; i++) await tick();
	flushSync();
};

const PANELS: [string, Component<Record<string, never>>, () => void][] = [
	['spawn limits', SpawnLimitsGroup as Component<Record<string, never>>, () => endpoints.spawnDefaults.mockResolvedValue([])],
	['speech', SpeechGroup as Component<Record<string, never>>, () => endpoints.speechSettings.mockResolvedValue([])],
	['upstream hosts', UpstreamHostsGroup as Component<Record<string, never>>, () => endpoints.upstreamHosts.mockResolvedValue([])],
	['harness auto-update', HarnessUpdateGroup as Component<Record<string, never>>, () => endpoints.harnessAutoupdate.mockResolvedValue([])],
	['red team', RedteamSection as Component<Record<string, never>>, () => http.get.mockResolvedValue([])]
];

describe('admin panels given a body that is not theirs', () => {
	it.each(PANELS)('%s shows an empty state instead of throwing', async (_name, Panel, serveEmptyList) => {
		serveEmptyList();
		comp = mount(SectionHost, { target: document.body, props: { section: Panel } });
		await settle();
		expect(document.body.textContent).toContain(m.settings_sheet_admin_empty());
	});
});
