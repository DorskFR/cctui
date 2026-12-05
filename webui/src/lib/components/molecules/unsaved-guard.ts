export interface LeaveAttempt {
	type: 'enter' | 'form' | 'leave' | 'link' | 'goto' | 'popstate';
	to: URL | null;
	willUnload: boolean;
	delta?: number;
}

/** `native`: the browser's own unload prompt; `ask`: hold the navigation behind the in-app dialog. */
export type GuardVerdict = 'pass' | 'native' | 'ask';

export function guardVerdict(
	dirty: boolean,
	nav: LeaveAttempt,
	stays?: (to: URL) => boolean
): GuardVerdict {
	if (!dirty) return 'pass';
	if (nav.type === 'leave') return 'native';
	if (!nav.to) return 'pass';
	if (stays?.(nav.to)) return 'pass';
	return 'ask';
}

export type Resume = { kind: 'history'; delta: number } | { kind: 'goto' | 'assign'; url: URL };

/** How to carry on a navigation the user confirmed leaving for. */
export function resumeOf(nav: LeaveAttempt, origin: string): Resume | null {
	if (nav.type === 'popstate' && nav.delta) return { kind: 'history', delta: nav.delta };
	if (!nav.to) return null;
	return { kind: nav.to.origin === origin && !nav.willUnload ? 'goto' : 'assign', url: nav.to };
}
