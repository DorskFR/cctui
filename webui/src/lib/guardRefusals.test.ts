import { describe, expect, it } from 'vitest';
import type { GuardCalls } from '@bindings/GuardCalls';
import type { GuardRefusal } from '@bindings/GuardRefusal';
import { allowedLines, refusedCount, refusedSteps, stuckOn, stuckText } from './guardRefusals';

const refusal = (step: number, call: string, needs: string, calls: number, forbidden = false): GuardRefusal => ({
	step,
	call,
	needs,
	calls,
	forbidden
});
const calls: GuardCalls = {
	binds: false,
	steps: [
		{ step: -1, title: '', allowed: '', judged: 3, refused: 1 },
		{ step: 1, title: 'Look', allowed: 'git log, sort', judged: 31, refused: 14 },
		{ step: 2, title: '', allowed: '', judged: 24, refused: 7 },
		{ step: 3, title: 'Ship', allowed: 'git push', judged: 9, refused: 0 }
	],
	refused: [
		refusal(-1, 'ls', '', 1),
		refusal(1, 'for', 'Bash', 4),
		refusal(1, 'cat', 'cat', 8),
		refusal(1, 'a shell command', 'Bash', 5),
		refusal(1, '', '', 2),
		refusal(2, 'curl', '', 2, true),
		refusal(2, 'mcp__tracker__search', 'mcp__tracker__search', 1),
		refusal(2, 'sed', 'sed', 4)
	]
};

describe('refused calls', () => {
	it('groups them by step, the most frequent first, one row per missing word', () => {
		const steps = refusedSteps(calls);
		expect(steps.map((s) => s.step)).toEqual([1, 2, -1]);
		expect(steps[0].rows.map((r) => [r.name, r.needs, r.calls])).toEqual([
			['cat', 'cat', 8],
			['other calls', null, 2],
			['long shell lines', 'Bash', 9]
		]);
		expect(steps[1].rows.map((r) => [r.name, r.needs, r.why])).toEqual([
			['sed', 'sed', 'not in the list'],
			['curl', null, 'forbidden by this step'],
			['mcp__tracker__search', 'mcp__tracker__search', 'not in the list']
		]);
		expect(refusedCount(calls)).toBe(22);
		expect(refusedCount(undefined)).toBe(0);
	});

	it('marks the words that open the whole shell', () => {
		const words =
			'bash sh zsh dash fish python python3 node deno bun perl ruby php eval exec source env xargs sudo su ssh nohup timeout find make npx';
		const wide = [...words.split(' '), '/usr/bin/python3.12'];
		const plain = ['cat', 'git push', './run.sh', 'finder', 'Edit', 'npm run', 'mcp__a__find'];
		const of = (call: string, forbidden = false) =>
			refusedSteps({
				binds: true,
				steps: [{ step: 1, title: '', allowed: '', judged: 1, refused: 1 }],
				refused: [refusal(1, call, forbidden ? '' : call, 1, forbidden)]
			})[0].rows[0];
		expect(wide.filter((w) => !of(w).wide || of(w).why !== 'can run anything')).toEqual([]);
		expect(plain.filter((w) => of(w).wide)).toEqual([]);
		expect(of('Bash')).toMatchObject({ wide: true, why: 'allows every command' });
		expect(of('python3', true)).toMatchObject({ wide: false, why: 'forbidden by this step' });
	});

	it('makes one finished line per step with a chosen row', () => {
		const steps = refusedSteps(calls);
		const all = new Set(steps.flatMap((s) => s.rows.map((r) => r.key)));
		expect(allowedLines(steps, all)).toEqual([
			'# Step 1: Look\n[allowed]: git log, sort, cat, Bash',
			'# Step 2\n[allowed]: sed, mcp__tracker__search'
		]);
		expect(allowedLines(steps, new Set(['1:+cat']))).toEqual(['# Step 1: Look\n[allowed]: git log, sort, cat']);
		expect(allowedLines(steps, new Set())).toEqual([]);
	});

	it('says what a session is stuck on, as long as it is in that step', () => {
		const again = { step: 1, call: 'git push', times: 3 };
		const state = (step: number) => ({
			step, title: '', allowed: '', disallowed: '', transitions: [], exit: false, calls: { ...calls, again }
		});
		expect(stuckOn(state(1))).toEqual(again);
		expect(stuckOn(state(2))).toBeNull();
		expect(stuckOn(null)).toBeNull();
		expect(stuckText(again)).toBe('stopped by the guard: git push, step 1, 3 times');
	});
});
