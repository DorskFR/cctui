import type { GuardStepState } from '@bindings/GuardStepState';
import { m } from '#lib/paraglide/messages.js';

export function stepLabel({ step, title }: { step: number; title: string }): string {
	const name = title.trim();
	return name && name !== 'unknown' ? m.guard_step_badge_titled({ step, title: name }) : m.guard_step_badge({ step });
}

/** What the guard does about the session's tools, in a word and in a sentence. */
export function toolsText({ step, tools }: GuardStepState): { text: string; hint: string } | null {
	if (step < 0 || !tools) return null;
	return {
		binds: { text: m.guard_tools_binds(), hint: m.guard_tools_binds_title() },
		watches: { text: m.guard_tools_watches(), hint: m.guard_tools_watches_title() },
		unchecked: { text: m.guard_tools_unchecked(), hint: m.guard_tools_unchecked_title() },
		unknown: { text: m.guard_tools_unknown(), hint: m.guard_tools_unknown_title() }
	}[tools];
}
