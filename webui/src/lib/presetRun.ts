import type { SessionListItem } from '@bindings/SessionListItem';
import { m } from '#lib/paraglide/messages.js';

export type RunTrigger = 'cron' | 'inbox' | 'chain' | 'run_now';
export interface PresetRun {
	/** Empty for a run from before names were recorded. */
	name: string;
	trigger: RunTrigger;
}

const TRIGGER: Record<RunTrigger, () => string> = {
	cron: m.sessions_run_cron,
	inbox: m.sessions_run_inbox,
	chain: m.sessions_run_chain,
	run_now: m.sessions_run_now
};

/** The launch preset a session, or the one it nests under, was started for. */
export function presetRunOf(s: Pick<SessionListItem, 'metadata'>): PresetRun | null {
	const meta = s.metadata;
	if (!meta || typeof meta !== 'object' || Array.isArray(meta)) return null;
	const run = meta.preset_run;
	if (!run || typeof run !== 'object' || Array.isArray(run)) return null;
	const trigger = String(run.trigger ?? '');
	return {
		name: typeof run.name === 'string' ? run.name : '',
		trigger: trigger in TRIGGER ? (trigger as RunTrigger) : 'inbox'
	};
}

export const presetRunTitle = (run: PresetRun): string =>
	run.name
		? m.sessions_run_title({ name: run.name, trigger: TRIGGER[run.trigger]() })
		: m.sessions_run_title_unknown();
