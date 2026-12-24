import { afterAll, expect, it } from 'vitest';
import type { HookRule } from '@bindings/HookRule';
import {
	HOOK_EVENTS,
	POLICY_FIELDS,
	TOOL_CLASSES,
	blankHook,
	checksHook,
	fromDraft,
	fromHookDrafts,
	hasChecksHook,
	hooksOf,
	policyActive,
	sameDraft,
	sameHooks,
	takesTool,
	toDraft,
	toHookDrafts,
	type HookDraft
} from './tool-policy.logic';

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

const NONE = toDraft(undefined);
const texts = (max: number): string[] => (max === 0 ? [''] : ['', ...['a', 'b', ' ', '\n'].flatMap((c) => texts(max - 1).map((t) => c + t))]);

// One entry a line, trimmed, blank lines dropped; a stored list comes back as it was, and only what
// would be saved counts as a change. Every text of up to five of four characters.
it('reads a list field', () => {
	for (const text of texts(5)) {
		const want: string[] = text.match(/[^\s](?:[^\n]*[^\s])?/g) ?? [];
		const read = fromDraft({ ...NONE, patterns: text });
		same(text, read, { terms: [], patterns: want, protected_owners: [], exempt_roots: [], hooks: [] });
		same(text, toDraft(read), { ...NONE, patterns: want.join('\n') });
	}
	settle();
});

// The scan is on when a term, a pattern or an owner is set; exempt roots alone block nothing. A
// change in any field is a change. All sets of filled fields, against each other.
it('knows its fields apart', () => {
	const drafts = Array.from({ length: 16 }, (_, set) => ({
		...NONE,
		...Object.fromEntries(POLICY_FIELDS.map((f, i) => [f, set & (1 << i) ? ` ${f}\n` : ' ']))
	}));
	drafts.forEach((a, x) => {
		const saved = fromDraft(a);
		same(a, POLICY_FIELDS.map((f) => saved[f]), POLICY_FIELDS.map((f, i) => (x & (1 << i) ? [f] : [])));
		same(a, policyActive(saved), x % 8 > 0);
		for (const [y, b] of drafts.entries()) same([a, b], sameDraft(toDraft(saved), b), x === y);
	});
	settle();
});

/** What the timeout field may hold and the seconds it means. */
const TIMEOUTS: [string, number | null][] = [
	['', null], [' ', null], ['x', null], ['5s', null], ['0', null], ['-3', null], ['1.5', null], ['1', 1], [' 600 ', 600]
];

// A rule is its trimmed command, with a tool only on the two tool events and a timeout only when it
// is a positive whole number; a row without a command is not saved. Every event, tool, timeout and
// four commands; saved rules open and save again unchanged.
it('saves the hook rows', () => {
	for (const event of HOOK_EVENTS) {
		const tooled = event.endsWith('ToolUse');
		same(event, takesTool(event), tooled);
		for (const tool of TOOL_CLASSES)
			for (const [timeout, timeout_secs] of TIMEOUTS)
				for (const command of ['', ' \n', 'run', ' run it ']) {
					const row: HookDraft = { event, tool, command, timeout };
					const want: HookRule[] = command.trim()
						? [{ event, tool: tooled ? tool : 'any', command: command.trim(), timeout_secs }]
						: [];
					const saved = fromDraft(NONE, [blankHook(), row]);
					same(row, saved.hooks, want);
					same(row, hooksOf(saved), want);
					same(row, fromHookDrafts(toHookDrafts(want)), want);
					same(row, toHookDrafts(want).map((r) => r.timeout), want.map(() => (timeout_secs === null ? '' : timeout.trim())));
					same(row, sameHooks([row], toHookDrafts(want)), true);
					same(row, sameHooks([row], []), want.length === 0);
				}
	}
	same('no policy', hooksOf(undefined), []);
	settle();
});

// The ready-made checks are one ordinary Stop rule, found again by event and command.
it('knows its own checks rule', () => {
	const command = "cctui-daemon hook-shim run-checks --tries 3 --run 'scripts/check.sh'";
	same('rule', fromHookDrafts([checksHook()]), [{ event: 'Stop', tool: 'any', command, timeout_secs: 600 }]);
	for (const event of HOOK_EVENTS)
		for (const own of [true, false]) {
			const row = { ...blankHook(), event, command: own ? command.replace('3', '1') : 'other' };
			same([event, own], hasChecksHook([blankHook(), row]), own && event === 'Stop');
		}
	same('none', hasChecksHook([]), false);
	settle();
});
