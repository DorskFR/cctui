import { afterAll, expect, it } from 'vitest';
import { cacheTtlMs, isGpt56OrLater } from './cacheTtl';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

// Claude keeps a prompt for an hour, GPT from 5.6 on for half an hour, all others for five minutes.
// Every version from 0.0 to 12.12 and the names around it, on every harness.
it('knows how long a cache lives', () => {
	const models: [string | null, boolean][] = [[null, false], ['', false], ['gpt', false], ['o3', false], ['opus', false], ['gpt-6', true], ['gpt-5', false], ['gpt-5-codex', false], ['gpt-10', true]];
	for (let major = 0; major <= 12; major++)
		for (let minor = 0; minor <= 12; minor++)
			for (const [before, after] of [['', ''], ['openai/', '-codex'], ['GPT-', '']]) models.push([`${before.replace('GPT-', '')}${before === 'GPT-' ? 'GPT-' : 'gpt-'}${major}.${minor}${after}`, major * 100 + minor > 505]);
	const harnesses: [string | null, number, number][] = [
		['claude-code', 60, 60], ['Claude_Code', 60, 60], ['codex', 5, 30], ['codex-app-server', 5, 30], ['OpenAI', 5, 30], ['opencode', 5, 5], ['gemini', 5, 5], ['', 5, 5], [null, 5, 5]
	];
	for (const [model, late] of models) {
		same(model, isGpt56OrLater(model), late);
		for (const [adapter, old, now] of harnesses) same([adapter, model], cacheTtlMs(adapter, model), (late ? now : old) * 60_000);
	}
	settle();
});
