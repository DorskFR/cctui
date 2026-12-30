// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';
import { m } from '#lib/paraglide/messages.js';
import Host from './editorRow.host.test.svelte';
import { applySettingsFilter, isFiltered } from './settings.logic';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(state = { on: false }) {
	comp = mount(Host, { target: document.body, props: { state } });
	flushSync();
	return state;
}

function must<T>(v: T | null | undefined): T {
	if (v == null) throw new Error('missing element');
	return v;
}
const rows = () => [...document.querySelectorAll<HTMLElement>('[data-setting-row]')];
const rowWith = (text: string) => must(rows().find((r) => r.textContent?.includes(text)));
const summaryRow = () => must(rows().find((r) => r.querySelector('[data-editor-open]')));
const editButton = () => must(document.querySelector<HTMLButtonElement>('[data-editor-open]'));

describe('SettingRow help', () => {
	it('puts the ⓘ next to the label and keeps its text searchable', () => {
		render();
		const plain = rowWith('Plain row');
		const info = plain.querySelector<HTMLButtonElement>(`button[aria-label="${m.settings_row_more_info()}"]`);
		expect(info).not.toBeNull();
		expect(plain.querySelector('[data-row-help]')?.textContent).toContain('Short help');
		expect(plain.textContent).toContain('The longer story');
	});

	it('never cuts the help, and has an ⓘ only where that says more', () => {
		render();
		const row = readFileSync('src/lib/components/molecules/SettingRow.svelte', 'utf8');
		expect(row).not.toMatch(/line-clamp|text-overflow|overflow:\s*hidden/);
		const tips = rowWith('Plain row').querySelectorAll('[role="tooltip"]');
		for (const tip of tips) expect(tip.textContent).not.toContain('Short help');
		expect(summaryRow().querySelector('[data-row-help]')?.textContent?.trim()).toBe('2 macros');
	});
});

describe('EditorRow: a complex editor is one summary row', () => {
	it('shows the label, the current state and an Edit button, the editor stashed out of sight', () => {
		render();
		const row = summaryRow();
		expect(row.textContent).toContain('Macros');
		expect(row.textContent).toContain('2 macros');
		expect(editButton().textContent?.trim()).toBe(m.settings_sheet_edit());
		expect(editButton().getAttribute('aria-label')).toBe(m.settings_sheet_edit_named({ name: 'Macros' }));
		const stash = row.querySelector<HTMLElement>('[data-editor-stash]');
		expect(stash?.hidden).toBe(true);
		expect(stash?.textContent).toContain('Deploy staging');
		expect(document.querySelector('dialog')).toBeNull();
	});

	it('keeps its button beside the label on a phone, unlike a plain row', () => {
		render();
		expect(summaryRow().classList.contains('inline')).toBe(true);
		expect(rowWith('Plain row').classList.contains('inline')).toBe(false);
	});

	it('lets the settings search find a row the editor holds, through the summary row', () => {
		render();
		const visible = applySettingsFilter(document.body, 'deploy staging');
		expect(visible).toBeGreaterThan(0);
		expect(isFiltered(summaryRow())).toBe(false);
		const plain = rowWith('Plain row');
		expect(isFiltered(plain)).toBe(true);
	});

	it('opens the editor in a sheet and keeps what it changes', () => {
		const state = render();
		editButton().click();
		flushSync();
		const sheet = document.querySelector<HTMLElement>('dialog [data-editor-sheet]');
		expect(sheet).not.toBeNull();
		expect(document.querySelector('[data-editor-stash]')).toBeNull();
		sheet?.querySelector<HTMLElement>('[role="switch"]')?.click();
		flushSync();
		expect(state.on).toBe(true);

		const done = [...document.querySelectorAll<HTMLButtonElement>('dialog button')].find(
			(b) => b.textContent?.trim() === m.settings_sheet_done()
		);
		done?.click();
		flushSync();
		expect(document.querySelector('[data-editor-sheet]')).toBeNull();
		expect(summaryRow().querySelector('[data-editor-stash]')).not.toBeNull();
	});
});
