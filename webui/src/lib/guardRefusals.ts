import type { GuardAgain } from '@bindings/GuardAgain';
import type { GuardCalls } from '@bindings/GuardCalls';
import type { GuardStepState } from '@bindings/GuardStepState';
import { m } from '#lib/paraglide/messages.js';

/** The guard's own words for a command it can't name. */
const UNNAMED = 'a shell command';
const SHELL = 'Bash';
/** Commands that run whatever they are given: with one of them in its list a
 *  step allows nearly everything. */
const RUNS_ANYTHING = new Set(
	(
		'bash sh zsh dash fish python python3 node deno bun perl ruby php eval exec source env xargs sudo su ssh ' +
		'nohup timeout find make npx'
	).split(' ')
);

/** Also by its path, and with a version behind it. */
function runsAnything(word: string): boolean {
	const name = word.split('/').at(-1) ?? '';
	return RUNS_ANYTHING.has(name) || RUNS_ANYTHING.has(name.replace(/[\d.]+$/, ''));
}

export type RefusedRow = {
	key: string;
	name: string;
	/** The commands behind a row that stands for several. */
	title: string;
	/** A command or tool name, to be set as code. */
	code: boolean;
	why: string;
	/** The word that would let it run; without one the row can't be chosen. */
	needs: string | null;
	/** Its word opens far more than this call: only its own box takes it. */
	wide: boolean;
	forbidden: boolean;
	calls: number;
};

export type RefusedStep = {
	step: number;
	title: string;
	allowed: string;
	judged: number;
	refused: number;
	rows: RefusedRow[];
};

/** How many calls were refused, or would be. */
export const refusedCount = (calls: GuardCalls | undefined): number =>
	calls?.steps.reduce((sum, step) => sum + step.refused, 0) ?? 0;

/** The steps that refused something, each with a row per word its list lacks,
 *  the most frequent first and the whole shell last. */
export function refusedSteps(calls: GuardCalls): RefusedStep[] {
	const steps = calls.steps.filter((step) => step.refused > 0);
	return steps
		.map((step) => ({
			step: step.step,
			title: step.title.trim(),
			allowed: step.allowed.trim(),
			judged: step.judged,
			refused: step.refused,
			rows: rowsOf(calls, step.step)
		}))
		.sort((a, b) => (a.step < 0 ? 1 : b.step < 0 ? -1 : a.step - b.step));
}

function rowsOf(calls: GuardCalls, step: number): RefusedRow[] {
	const rows = new Map<string, RefusedRow>();
	for (const { call, needs = '', forbidden, calls: times } of calls.refused.filter((r) => r.step === step)) {
		const shell = needs === SHELL;
		const wide = shell || (needs !== '' && runsAnything(needs));
		const key = `${step}:${needs ? `+${needs}` : `${forbidden ? '-' : ''}${call}`}`;
		const row = rows.get(key);
		if (row) {
			row.calls += times;
			if (call !== UNNAMED) row.title += `, ${call}`;
			continue;
		}
		rows.set(key, {
			key,
			name: shell ? m.guard_refused_shell() : call ? callName(call) : m.guard_refused_rest(),
			title: call === UNNAMED ? '' : call,
			code: !shell && call !== '' && call !== UNNAMED,
			why: forbidden
				? m.guard_refused_forbidden()
				: shell
					? m.guard_refused_needs_bash()
					: wide
						? m.guard_refused_wide()
						: needs
							? m.guard_refused_missing()
							: '',
			needs: needs || null,
			wide,
			forbidden,
			calls: times
		});
	}
	return [...rows.values()].sort((a, b) => Number(a.needs === SHELL) - Number(b.needs === SHELL) || b.calls - a.calls);
}

/** The finished `[allowed]` line of each step with a chosen row, under its heading. */
export function allowedLines(steps: RefusedStep[], chosen: ReadonlySet<string>): string[] {
	return steps.flatMap((step) => {
		const words = step.rows.flatMap((row) => (row.needs && chosen.has(row.key) ? [row.needs] : []));
		if (words.length === 0) return [];
		const list = [step.allowed, ...words].filter(Boolean).join(', ');
		return [`# Step ${step.step}${step.title ? `: ${step.title}` : ''}\n[allowed]: ${list}`];
	});
}

const callName = (call: string) => (call === UNNAMED ? m.guard_refused_shell_command() : call);

export const stuckText = ({ call, step, times }: GuardAgain): string =>
	m.guard_stuck({ call: callName(call), step, times });

/** The same for its row, which has less room. */
export const stuckShort = ({ call, times }: GuardAgain): string =>
	m.guard_stuck_row({ call: callName(call), times });

/** The call the session's current step refuses again and again. */
export function stuckOn(state: GuardStepState | null): GuardAgain | null {
	const again = state?.calls?.again;
	return again && again.step === state.step ? again : null;
}
