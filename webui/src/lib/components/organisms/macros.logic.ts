import type { SpawnRequest } from '@bindings/SpawnRequest';
import { harnessModelsFallback } from '#lib/domainTables.ts';
import type { MacroSpec } from '#lib/settings.svelte.ts';

/** Efforts a harness accepts (the spawn form's lists, minus the "default" blank);
 *  codex's older models also take `minimal`. */
export const effortsFor = (adapter: string): readonly string[] => [
	...(adapter === 'codex' ? ['minimal'] : []),
	...harnessModelsFallback(adapter).efforts.filter(Boolean)
];

/** What the server keeps of each text, in characters; it cuts the rest without a word. */
const MAX_TITLE = 120;
const MAX_PROMPT = 20_000;
const MAX_CWD = 400;

const fits = (raw: string | null, max: number): boolean => {
	const text = raw?.trim() ?? '';
	return text !== '' && (text.length <= max || [...text].length <= max);
};

export const newMacro = (id: string): MacroSpec => ({
	id,
	title: '',
	prompt: '',
	adapter: 'claude-code',
	machine_id: null,
	working_dir: null,
	model: null,
	effort: null,
	pool_id: null,
	permission_mode: null,
	confirm: true
});

/** Which knobs a macro is missing, or has too long to be stored whole. */
export function macroProblems(mac: MacroSpec): ('title' | 'prompt' | 'machine' | 'cwd')[] {
	const out: ('title' | 'prompt' | 'machine' | 'cwd')[] = [];
	if (!fits(mac.title, MAX_TITLE)) out.push('title');
	if (!fits(mac.prompt, MAX_PROMPT)) out.push('prompt');
	if (!mac.machine_id) out.push('machine');
	if (!fits(mac.working_dir, MAX_CWD)) out.push('cwd');
	return out;
}

/** A macro's spawn payload: its knobs as the spawn form would send them, plus
 *  `auto_archive` so the server files the session away once it is done. */
export function spawnBodyFor(mac: MacroSpec): SpawnRequest {
	const pool = mac.pool_id?.trim() || null;
	return {
		machine_id: mac.machine_id ?? '',
		working_dir: (mac.working_dir ?? '').trim(),
		adapter_id: mac.adapter || 'claude-code',
		name: mac.title.trim() || null,
		prompt: mac.prompt.trim() || null,
		prompt_name: null,
		permission_mode: (mac.permission_mode as SpawnRequest['permission_mode']) || null,
		effort: mac.effort || null,
		service_tier: null,
		model: mac.model || null,
		env: {},
		account: null,
		provider: null,
		no_account: false,
		auto_account: !pool,
		pool,
		save_draft: false,
		auto_archive: true
	};
}
