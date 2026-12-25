import { afterAll, expect, it } from 'vitest';
import {
	SUGGESTIONS,
	SUGGESTION_IDS,
	activeCount,
	addRule,
	clampDenyRules,
	isDenyRule,
	ownRules,
	removeRule,
	setRule,
	setSuggestion,
	suggestionOn,
	type DenyRule
} from './denyRules';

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

/** What a rule is, read the way the server reads it. */
function readable(rule: string): boolean {
	const word = (s: string) => [...s].every((c) => /[A-Za-z0-9]/.test(c));
	if (rule.slice(0, 5) === 'mcp__') return rule.length > 5 && [...rule.slice(5)].every((c) => word(c) || '_-.*'.includes(c));
	const [tool, ...rest] = rule.split('(');
	if (!word(tool) || tool < 'A' || tool >= '[') return false;
	if (rest.length === 0) return true;
	const what = rest.join('(').slice(0, -1);
	const colon = what.split(':*');
	return rule.endsWith(')') && what.trim() !== '' && !/[()\n]/.test(what) && (colon.length === 1 || (colon.length === 2 && colon[1] === ''));
}

// A rule is a tool name, alone or with something in brackets where `:*` may only come last, or an
// `mcp__` name; at most 500 characters. Every text of up to five of twelve pieces.
it('takes the rules the server takes', () => {
	const pieces = ['Ba', 'b', '1', '(', ')', ' ', ':*', '*', 'mcp__', '-', '\n', 'é'];
	const walk = (rule: string, more: number) => {
		cases++;
		if (isDenyRule(rule) !== readable(rule)) same(rule, isDenyRule(rule), readable(rule));
		if (more > 0) for (const p of pieces) walk(rule + p, more - 1);
	};
	walk('', 5);
	for (const n of [500, 501]) {
		same(n, isDenyRule('B'.repeat(n)), n === 500);
		same(n, isDenyRule(`mcp__${'a'.repeat(n - 5)}`), n === 500);
	}
	for (const rule of Object.values(SUGGESTIONS).flat()) same(rule, isDenyRule(rule), true);
	settle();
});

// Of what is stored only entries with a rule count, trimmed, on only when it says so.
it('reads the stored rules', () => {
	const entries: [unknown, DenyRule[]][] = [
		[null, []], [undefined, []], ['Bash', []], [{}, []], [{ rule: 7 }, []], [{ rule: ' ' }, []], [{ on: true }, []],
		[{ rule: ' A ', on: true }, [{ rule: 'A', on: true }]], [{ rule: 'A' }, [{ rule: 'A', on: false }]], [{ rule: 'B', on: 'yes' }, [{ rule: 'B', on: false }]]
	];
	for (const [a, x] of entries) {
		same(a, clampDenyRules(a), []);
		for (const [b, y] of entries) same([a, b], clampDenyRules([a, b]), [...x, ...y]);
	}
	settle();
});

// A suggestion is one switch over its rules, on only while all of them are; switching it, adding,
// switching or removing a rule leaves every other rule as and where it was, and never lists one
// twice. The count is the suggestions on plus the own rules on. Every list of up to three of eight
// entries without doubles.
it('edits the list', () => {
	const push = SUGGESTIONS.force_push.map((rule) => ({ rule, on: true }));
	const rule = (name: string, on: boolean) => [{ rule: name, on }];
	const blocks: DenyRule[][] = [
		rule('A', true), rule('A', false), rule('B', true), rule('B', false),
		rule(SUGGESTIONS.aws[0], true), rule(SUGGESTIONS.ssh[0], false), push, push.slice(1)
	];
	const walk = (picked: DenyRule[][]) => {
		const rules = picked.flat();
		const names = rules.map((r) => r.rule);
		if (new Set(names).size < names.length) return;
		const lit = { aws: picked.includes(blocks[4]), ssh: false, force_push: picked.includes(push) };
		const own = rules.filter((r) => r.rule === 'A' || r.rule === 'B');
		same(rules, ownRules(rules), own);
		same(rules, activeCount(rules), Object.values(lit).filter(Boolean).length + own.filter((r) => r.on).length);
		for (const id of SUGGESTION_IDS) {
			same([rules, id], suggestionOn(rules, id), lit[id]);
			const rest = rules.filter((r) => !SUGGESTIONS[id].some((s) => s === r.rule));
			same([rules, id], setSuggestion(rules, id, false), rest);
			same([rules, id], setSuggestion(rules, id, true), [...rest, ...SUGGESTIONS[id].map((s) => ({ rule: s, on: true }))]);
		}
		for (const name of ['A', 'B', 'C']) {
			const set = (on: boolean) => rules.map((r) => ({ rule: r.rule, on: r.rule === name ? on : r.on }));
			for (const on of [true, false]) same([rules, name, on], setRule(rules, name, on), set(on));
			same([rules, name], addRule(rules, name), names.includes(name) ? set(true) : [...rules, { rule: name, on: true }]);
			same([rules, name], removeRule(rules, name), rules.filter((_, i) => names[i] !== name));
		}
		if (picked.length < 3) for (const b of blocks) walk([...picked, b]);
	};
	walk([]);
	settle();
});
