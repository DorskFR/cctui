import type { SessionListItem } from '@bindings/SessionListItem';

/** The prompts of a child session its parent may answer, read by the server's
 *  `child_answers.rs`. The parent needs a grant of its own besides. */
export interface AgentAnswers {
	permission: boolean;
	trust: boolean;
}

export const NO_AGENT_ANSWERS: AgentAnswers = { permission: false, trust: false };

export function clampAgentAnswers(v: unknown): AgentAnswers {
	const raw = (typeof v === 'object' && v !== null ? v : {}) as Partial<AgentAnswers>;
	return { permission: raw.permission === true, trust: raw.trust === true };
}

export function answersChildren(s: Pick<SessionListItem, 'metadata'>): boolean {
	return (s.metadata as Record<string, unknown> | null)?.answers_children === true;
}
