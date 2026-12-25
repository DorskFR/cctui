import { afterAll, expect, it } from 'vitest';
import { HARNESSES } from './domainTables';
import {
	NO_CAPABILITIES,
	brandMark,
	familyAccent,
	forksFromTranscript,
	harnessById,
	harnessCapabilities,
	harnessForAdapter,
	harnessLabel,
	harnessPermissionModes,
	harnessesForProviders,
	pickableHarnesses,
	type BrandMark
} from './harnesses';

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

const IDS = ['claude-code', 'codex', 'opencode', 'gemini', 'qwen', 'goose', 'antigravity'];
const MARKS = ['anthropic', 'openai', 'fireworks', 'google', 'qwen', 'goose', 'antigravity'];

// A harness is found by its id or by its id and a dash-suffixed variant, and then has that row's
// abilities and mark; label and permission modes take the exact id. Anything else can do nothing,
// keeps its own name and all modes, and wears no vendor's mark. Every row in five spellings.
it('finds the row of a harness', () => {
	same('table', HARNESSES.map((h) => h.id), IDS);
	IDS.forEach((id, i) => {
		const row = HARNESSES[i];
		for (const [name, exact, found] of [[id, true, true], [`${id}-x`, false, true], [` ${id} `, false, true], [`${id}x`, false, false], [id.slice(0, -1), false, false]] as const) {
			same(name, harnessById(name)?.id, exact ? id : undefined);
			same(name, harnessLabel(name), exact ? row.label : name);
			same(name, harnessPermissionModes(name), exact ? row.permission_modes : ['ask', 'auto', 'yolo', 'whip']);
			same(name, harnessForAdapter(name)?.id, found ? id : undefined);
			same(name, harnessCapabilities(name), found ? row.capabilities : NO_CAPABILITIES);
			same(name, brandMark({ adapter: name }), found ? MARKS[i] : 'neutral');
			same(name, forksFromTranscript(name), found && id === 'claude-code');
		}
	});
	for (const none of [null, undefined, '', ' ']) {
		same(none, [harnessById(none), harnessForAdapter(none)], [undefined, undefined]);
		same(none, harnessCapabilities(none), NO_CAPABILITIES);
		same(none, brandMark({ adapter: none }), 'neutral');
	}
	same('forks', IDS.filter((id) => harnessCapabilities(id).fork), IDS.slice(0, 3));
	same('nothing', Object.values(NO_CAPABILITIES).some(Boolean), false);
	settle();
});

// The picker lists what the machine names, in table order, else what runs by default. Every set of
// the seven harnesses.
it('lists what can be picked', () => {
	for (let set = 0; set < 128; set++) {
		const on = IDS.filter((_, i) => set & (1 << i));
		same(on, pickableHarnesses(HARNESSES, ['odd', ...on].reverse()).map((h) => h.id), on);
	}
	for (const none of [null, undefined]) same(none, pickableHarnesses(HARNESSES, none).map((h) => h.id), ['claude-code', 'codex', 'opencode']);
	settle();
});

// A credential runs the harnesses of its family; an unknown one counts
// as Anthropic's but wears no mark. Every set of the kinds.
it('knows what a credential runs', () => {
	const kinds: [string, string, string[]][] = [
		['anthropic', 'anthropic', ['claude-code']], ['anthropic-compatible', 'anthropic', ['claude-code']], ['openai', 'openai', ['codex', 'qwen', 'goose']],
		['openai-compatible', 'openai', ['codex', 'qwen', 'goose']], ['fireworks', 'fireworks', ['opencode']], ['google', 'google', ['gemini', 'antigravity']],
		['odd', 'neutral', ['claude-code']]
	];
	for (const [kind, mark] of kinds) {
		same(kind, brandMark({ provider: kind, adapter: 'codex' }), mark);
	}
	for (let set = 0; set < 128; set++) {
		const have = kinds.filter((_, i) => set & (1 << i));
		same(set, harnessesForProviders(have.map(([kind]) => kind)), IDS.filter((id) => have.some(([, , runs]) => runs.includes(id))));
	}
	same('no table', harnessForAdapter('codex', []) ?? null, null);
	const colors: Record<string, BrandMark[]> = { amber: ['anthropic'], blue: ['openai'], violet: ['fireworks', 'qwen'], green: ['goose'], teal: ['google', 'antigravity'], 'fg-muted': ['neutral'] };
	for (const [color, marks] of Object.entries(colors)) for (const mark of marks) same(mark, /^var\(--c-([a-z-]+)/.exec(familyAccent(mark))?.[1], color);
	settle();
});
