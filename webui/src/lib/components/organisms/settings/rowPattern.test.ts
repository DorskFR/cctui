import { describe, expect, it } from 'vitest';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';

const ROOT = join(process.cwd(), 'src/lib/components/organisms/settings');

function sources(dir = ROOT, out: string[] = []): string[] {
	for (const e of readdirSync(dir)) {
		const p = join(dir, e);
		if (statSync(p).isDirectory()) sources(p, out);
		else if (e.endsWith('.svelte') && !e.endsWith('.test.svelte') && !e.includes('.stub.')) out.push(p);
	}
	return out.sort();
}

function offenders(test: (src: string) => boolean): string[] {
	return sources()
		.filter((f) => test(readFileSync(f, 'utf8')))
		.map((f) => relative(ROOT, f));
}

const tsumikitImports = (src: string): string[] =>
	[...src.matchAll(/import\s*\{([^}]*)\}\s*from\s*'@dorsk\/tsumikit'/g)].flatMap((m) =>
		m[1].split(',').map((s) => s.trim().split(/\s+as\s+/)[0])
	);

/** A `<Select>` whose choices are a fixed list of at most four `<option>`s. */
function hasSmallSelect(src: string): boolean {
	for (const m of src.matchAll(/<Select\b[\s\S]*?<\/Select>/g)) {
		if (/\{#each/.test(m[0])) continue;
		const n = (m[0].match(/<option\b/g) ?? []).length;
		if (n > 0 && n <= 4) return true;
	}
	return false;
}

/** Every `<tag` in `src` sits between an `<EditorRow` and its `</EditorRow>`. */
function insideEditorRow(src: string, tag: string): boolean {
	const at = [...src.matchAll(new RegExp(`<${tag}\\b`, 'g'))].map((m) => m.index ?? 0);
	if (at.length === 0) return false;
	return at.every((i) => {
		const before = src.slice(0, i);
		return (before.match(/<EditorRow\b/g) ?? []).length > (before.match(/<\/EditorRow>/g) ?? []).length;
	});
}

const EDITORS: [string, string[]][] = [
	[
		'SettingsPages.svelte',
		[
			'MachineAdaptersGroup',
			'HarnessUpdateGroup',
			'SpawnLimitsGroup',
			'UploadsSection',
			'EventRetentionGroup',
			'UpstreamHostsGroup',
			'SpeechGroup',
			'ServerStorageSection',
			'RedteamSection'
		]
	],
	['LayoutSection.svelte', ['MonitoringGroup']],
	['UsersAccessSection.svelte', ['AccessPanel', 'DispatchersPanel']],
	['LaunchSection.svelte', ['ProfilesGroup']],
	['NotificationsSection.svelte', ['RouteMatrix', 'EndpointsGroup']],
	['MacrosGroup.svelte', ['Textarea']],
	['AutomationSection.svelte', ['Textarea']],
	['ContextSection.svelte', ['Textarea']],
	['InstanceSection.svelte', ['MachinePicker']]
];

describe('settings rows follow one pattern (webui/DESIGN.md › Settings rows)', () => {
	it('finds the settings components it guards', () => {
		expect(sources().length).toBeGreaterThan(30);
	});

	it('uses Switch for booleans: no Checkbox, Toggle or bare checkbox input', () => {
		expect(
			offenders(
				(src) =>
					tsumikitImports(src).some((n) => n === 'Checkbox' || n === 'Toggle') ||
					/type="checkbox"/.test(src)
			)
		).toEqual([]);
	});

	it('renders no inline table: a complex editor is a summary row', () => {
		expect(offenders((src) => /<table\b/.test(src))).toEqual([]);
	});

	it('picks among four or fewer fixed choices with a SegmentedControl, not a Select', () => {
		expect(offenders(hasSmallSelect)).toEqual([]);
	});

	it('keeps the ⓘ in SettingRow, where the search reads it', () => {
		expect(sources().map((f) => relative(ROOT, f))).not.toContain('RowInfo.svelte');
		const row = readFileSync(join(process.cwd(), 'src/lib/components/molecules/SettingRow.svelte'), 'utf8');
		expect(row).toMatch(/\binfo\?: string/);
		expect(row).toContain('<Tooltip');
	});

	it.each(EDITORS)('opens %s from a summary row', (file, editors) => {
		const src = readFileSync(join(ROOT, file), 'utf8');
		for (const tag of editors) expect(insideEditorRow(src, tag), `${file} <${tag}>`).toBe(true);
	});

	it('shows a data table only inside a sheet', () => {
		const tables = offenders((src) => tsumikitImports(src).includes('DataTable')).map((f) =>
			f.replace(/^.*\//, '').replace(/\.svelte$/, '')
		);
		for (const name of tables) {
			const hosts = sources().filter((f) => new RegExp(`<${name}\\b`).test(readFileSync(f, 'utf8')));
			expect(hosts.length, name).toBeGreaterThan(0);
			for (const host of hosts) expect(insideEditorRow(readFileSync(host, 'utf8'), name), name).toBe(true);
		}
	});
});
