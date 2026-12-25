// @vitest-environment happy-dom
import { afterAll, expect, it } from 'vitest';
import { mergeDefaults, type MacroSpec } from '#lib/settings.svelte.ts';
import { effortsFor, MACRO_PROMPT_MAX, macroProblems, macroPromptTooLong, newMacro, spawnBodyFor } from './macros.logic';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 10) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const read = (macros: unknown) => mergeDefaults({ macros } as unknown as Parameters<typeof mergeDefaults>[0]).macros;
/** A stored value and the text it stands for; the same table as the terminal's test (cctui-tui macros). */
const TEXTS: [unknown, string][] = [[undefined, ''], [null, ''], [7, ''], ['', ''], [' \n ', ''], ['é 日本', 'é 日本'], ['  a\n b ', 'a\n b'], ['😀', '😀']];

// A stored macro is read when it has an id, a title and a prompt; the title loses the spaces around it,
// the prompt nothing, the order stays, and the menu is on only when it says true. Every combination of
// eight values for title and prompt and four ids, and every list of three out of five entries.
it('reads the stored macros like the terminal does', () => {
	for (const id of [undefined, '', 7, 'm']) for (const [title, t] of TEXTS) for (const [prompt, p] of TEXTS) {
		const got = read({ enabled: true, items: [{ id, title, prompt }] }).items.map((mac) => [mac.title, mac.prompt]);
		same([id, title, prompt], got, id === 'm' && t && p ? [[t, prompt]] : []);
	}
	const entries: [unknown, string][] = [[{ id: '1', title: 'A', prompt: 'a' }, 'A'], [{ id: '2', title: 'B', prompt: 'b' }, 'B'], [{ id: '3', title: 'C' }, ''], ['x', ''], [null, '']];
	for (const a of entries) for (const b of entries) for (const c of entries) {
		const list = [a, b, c];
		same(list, read({ items: list.map(([raw]) => raw) }).items.map((mac) => mac.title), list.map(([, title]) => title).filter(Boolean));
	}
	for (const enabled of [undefined, null, 'true', 1, false, true]) same(enabled, read({ enabled }), { enabled: enabled === true, items: [] });
	for (const none of [undefined, null, 'x', 7, [], {}, { items: {} }, { items: 'x' }]) same(none, read(none), { enabled: false, items: [] });
	settle();
});

const KNOBS: [unknown, string | null][] = [[undefined, null], [null, null], ['', null], [' ', null], ['x', 'x'], [' é y ', 'é y']];
const full = (over: Partial<MacroSpec> = {}): MacroSpec => ({ ...newMacro('m'), title: 'Title', prompt: 'Do it', machine_id: 'host', working_dir: '/w', ...over });

// What a macro stores reaches the session it starts, field by field, and a macro that is written and read
// again is the same. Every pair of six values for two neighbouring fields.
it('starts what it stores', () => {
	const fields = ['machine_id', 'working_dir', 'model', 'effort', 'pool_id', 'permission_mode'] as const;
	fields.forEach((one, i) => {
		const two = fields[(i + 1) % fields.length];
		for (const [a, x] of KNOBS) for (const [b, y] of KNOBS) {
			const mac = read({ items: [{ ...full({ title: ' é ', prompt: ' p\n' }), [one]: a, [two]: b }] }).items[0];
			const want: Record<string, unknown> = { ...full(), [one]: x, [two]: y };
			same([one, a, two, b], fields.map((f) => mac[f]), fields.map((f) => want[f]));
			same([one, a, two, b], read({ items: [mac] }).items, [mac]);
			const body = spawnBodyFor(mac);
			same([one, a, two, b], [body.machine_id, body.working_dir, body.model, body.effort, body.pool, body.permission_mode], fields.map((f) => want[f] ?? (f === 'machine_id' || f === 'working_dir' ? '' : null)));
			same([one, a, two, b], [body.name, body.prompt, body.adapter_id, body.auto_account, body.no_account, body.auto_archive, body.save_draft], ['é', 'p', 'claude-code', !want.pool_id, false, true, false]);
		}
	});
	for (const [title, name] of [[' é ', 'é'], ['  ', null]]) same(['title', title], spawnBodyFor(full({ title: title ?? '' })).name, name);
	for (const adapter of ['codex', 'claude-code', 'gemini']) same(adapter, spawnBodyFor(full({ adapter })).adapter_id, adapter);
	for (const confirm of [undefined, null, 0, 'no', true, false]) same(confirm, read({ items: [{ ...full(), confirm }] }).items[0].confirm, confirm !== false);
	settle();
});

// What is missing is named, in the order of the form, and a prompt the server would cut without a word
// (20,000 characters) is too long. Every combination.
it('names what is missing or too long', () => {
	const max = MACRO_PROMPT_MAX;
	const prompts: [string, boolean, boolean][] = [['', false, false], [' \n', false, false], ['x', true, false], ['é'.repeat(max), true, false], [`  ${'😀'.repeat(max)} `, true, false], ['x'.repeat(max + 1), true, true], ['日'.repeat(max * 2), true, true]];
	const texts: [string, boolean][] = [['', false], [' \n', false], ['x', true], [' é ', true]];
	for (const [title, a] of texts) for (const [prompt, b, long] of prompts) for (const machine_id of [null, '', 'host']) for (const [dir, d] of [[null, false] as const, ...texts]) {
		const want = [a ? '' : 'title', b ? '' : 'prompt', machine_id ? '' : 'machine', d ? '' : 'cwd'].filter(Boolean);
		same([title, prompt.length, machine_id, dir], [macroProblems(full({ title, prompt, machine_id, working_dir: dir })), macroPromptTooLong(prompt)], [want, long]);
	}
	same('new', macroProblems(newMacro('m')), ['title', 'prompt', 'machine', 'cwd']);
	same('new', newMacro('m').confirm, true);
	settle();
});

// A macro offers every effort its harness takes in the start form and none of another's, and a stored one
// that is no longer listed stays in view. All harnesses.
it('offers the efforts of the harness', () => {
	const claude = ['low', 'medium', 'high', 'xhigh', 'max'];
	for (const [adapter, want] of [['claude-code', claude], ['codex', [...claude, 'ultra']], ['opencode', []], ['gemini', []], ['goose', []]] as const) {
		for (const stored of [null, '', ...want]) same([adapter, stored], effortsFor(adapter, stored), want);
		same([adapter, 'minimal'], effortsFor(adapter, 'minimal'), ['minimal', ...want]);
	}
	settle();
});
