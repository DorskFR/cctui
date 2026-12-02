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
		).toEqual(['ContextSection.svelte', 'HarnessUpdateGroup.svelte', 'PrivacySection.svelte']);
	});

	it('renders no inline table: a complex editor is a summary row', () => {
		expect(offenders((src) => /<table\b/.test(src))).toEqual([]);
	});

	it('picks among four or fewer fixed choices with a SegmentedControl, not a Select', () => {
		expect(offenders(hasSmallSelect)).toEqual([
			'ContextSection.svelte',
			'HarnessUpdateGroup.svelte',
			'InstanceSection.svelte',
			'MacrosGroup.svelte',
			'VoiceSection.svelte'
		]);
	});

	it('keeps the converted Interface pages fully on the pattern', () => {
		const pages = [
			'AppearanceSection.svelte',
			'LayoutSection.svelte',
			'MonitoringGroup.svelte',
			'ConversationDisplaySection.svelte',
			'AboutSection.svelte',
			'DiagnosticsGroup.svelte',
			'StorageSection.svelte'
		];
		for (const f of pages) {
			const src = readFileSync(join(ROOT, f), 'utf8');
			expect(tsumikitImports(src), f).not.toContain('Checkbox');
			expect(tsumikitImports(src), f).not.toContain('Toggle');
			expect(hasSmallSelect(src), f).toBe(false);
			expect(src, f).not.toMatch(/<table\b/);
		}
	});
});
