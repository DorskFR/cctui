// @vitest-environment happy-dom
import { flushSync, mount, unmount, type Component } from 'svelte';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';

const machines = vi.hoisted(() => ({
	data: [
		{
			machine_id: 'm1',
			name: 'box-1',
			liveness: 'online',
			resources: { cpu_pct: 0.1, mem_pct: 0.2, disk_pct: 0.3 }
		}
	]
}));
vi.mock('#lib/queries/index.ts', async (importOriginal) => ({
	...(await importOriginal<object>()),
	useMachineResources: () => ({ ...machines, isPending: false, isError: false })
}));
vi.mock('#lib/features.svelte.ts', () => ({ hasFeature: () => true }));

import { settings } from '#lib/settings.svelte.ts';
import LayoutSection from './LayoutSection.svelte';
import SectionHost from './section.host.test.svelte';
import { m } from '#lib/paraglide/messages.js';
import {
	HELP_ROUTE,
	hrefForHash,
	SETTINGS_PAGES,
	SETTINGS_SECTIONS,
	settingsRedirect,
	type SettingsPage
} from './settings.logic';

const ROOT = join(process.cwd(), 'src/lib/components/organisms/settings');
const read = (f: string) => readFileSync(join(ROOT, f), 'utf8');

/** Section anchors a page renders: its own `<SettingSection id>`s plus those of
 *  the sibling components it mounts. */
function pageSections(page: SettingsPage): string[] {
	const src = read('SettingsPages.svelte');
	const open = src.indexOf(`data-settings-page="${page}"`);
	expect(open, page).toBeGreaterThan(-1);
	const block = src.slice(open, src.indexOf('\n</div>', open) + 1 || undefined);
	const ids = (s: string) =>
		[...s.matchAll(/<SettingSection\b[^>]*\bid="([^"]+)"/g)].map((m) => m[1]);
	const local = [...block.matchAll(/<([A-Z]\w+)\b/g)]
		.map((m) => m[1])
		.filter((name) => new RegExp(`import ${name} from '\\./${name}\\.svelte'`).test(src));
	return [...ids(block), ...local.flatMap((name) => ids(read(`${name}.svelte`)))];
}

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

describe('Interface is split into Appearance, Layout and About', () => {
	it('has no Interface page any more', () => {
		expect(SETTINGS_PAGES as readonly string[]).not.toContain('interface');
		expect(read('SettingsPages.svelte')).not.toContain('data-settings-page="interface"');
	});

	it.each(['appearance', 'layout', 'about'] as const)('renders exactly the %s sections it announces', (page) => {
		expect(pageSections(page)).toEqual([...SETTINGS_SECTIONS[page]]);
	});

	it('moves version, diagnostics and local data to About', () => {
		const about = read('AboutSection.svelte');
		expect(about).toContain('<DiagnosticsGroup');
		expect(about).toContain('<StorageSection');
	});
});

describe('Guides live on the Help page', () => {
	it('keeps only the way to Help and the reset in Settings', () => {
		expect(read('AboutSection.svelte')).toContain('<GuidesGroup');
		const group = read('GuidesGroup.svelte');
		expect(group).toContain('href={GUIDES_ROUTE}');
		expect(group).toContain('resetGuides()');
		expect(group).not.toMatch(/GuideRow|buildCurriculum/);
		expect(read('SettingsPages.svelte')).not.toMatch(/Guides(Section)?\b|GuideRow|HelpGuides/);
		expect(SETTINGS_SECTIONS.about).toEqual(['about']);
	});

	it('sends the old guides addresses to /help', () => {
		expect(HELP_ROUTE).toBe('/help');
		expect(settingsRedirect('guides')).toBe(HELP_ROUTE);
		for (const hash of ['#guides', '#tour', '#onboarding']) expect(hrefForHash(hash)).toBe(HELP_ROUTE);
	});
});

describe('Sessions is split into Sessions and Context & privacy', () => {
	it.each(['sessions', 'privacy'] as const)('renders exactly the %s sections it announces', (page) => {
		expect(pageSections(page)).toEqual([...SETTINGS_SECTIONS[page]]);
	});
});

describe('Layout rows', () => {
	function mountLayout() {
		comp = mount(SectionHost, {
			target: document.body,
			props: { section: LayoutSection as Component<Record<string, never>> }
		});
		flushSync();
	}

	it('lists each side panel as its own row with a switch, not a table', () => {
		mountLayout();
		expect(document.querySelector('table')).toBeNull();
		for (const key of ['launch', 'stats', 'conversation']) {
			const panel = document.querySelector(`[data-panel="${key}"]`);
			expect(panel, key).not.toBeNull();
			expect(panel?.closest('[data-setting-row]'), key).not.toBeNull();
			expect(panel?.querySelector('[role="switch"]'), key).not.toBeNull();
		}
	});

	it('puts resource monitoring behind one summary row', () => {
		settings.setMonitoredMachine('m1', false);
		mountLayout();
		const summary = [...document.querySelectorAll<HTMLElement>('[data-setting-row]')].find((r) =>
			r.querySelector('[data-editor-open]')
		);
		expect(summary?.textContent).toContain(m.settings_monitoring_title());
		expect(summary?.textContent).toContain(m.settings_sheet_monitoring_summary({ on: 0, total: 1 }));
	});

	it('switches a machine gauge on from its own row', () => {
		settings.setMonitoredMachine('m1', false);
		mountLayout();
		const row = [...document.querySelectorAll<HTMLElement>('[data-editor-stash] [data-setting-row]')].find((r) =>
			r.textContent?.includes('box-1')
		);
		expect(row).toBeDefined();
		const sw = row?.querySelector<HTMLElement>('[role="switch"]');
		expect(sw).not.toBeNull();
		sw?.click();
		flushSync();
		expect(settings.monitoredMachines).toContain('m1');
		settings.setMonitoredMachine('m1', false);
	});
});
