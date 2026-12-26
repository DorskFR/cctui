import type { PermReq } from '#lib/ws.svelte.ts';

export const WORKSPACE_TRUST_TOOL = 'WorkspaceTrust';

export const isTrustRequest = (req: Pick<PermReq, 'tool_name'>): boolean =>
	req.tool_name === WORKSPACE_TRUST_TOOL;

export type TrustCovers = 'repository' | 'repository_and_home' | 'worktrees';
const WIDER: readonly string[] = ['repository', 'repository_and_home', 'worktrees'];

const field = (req: Pick<PermReq, 'input_preview'>, name: string): string | null => {
	try {
		const value = JSON.parse(req.input_preview ?? '')?.[name];
		return typeof value === 'string' && value.trim() ? value : null;
	} catch {
		return null;
	}
};

/** The folder named by a trust request, or null when the daemon could not tell. */
export const trustCwd = (req: Pick<PermReq, 'input_preview'>): string | null => field(req, 'cwd');

/** What a Yes covers beyond the session's folder, or null when it is only that. */
export function trustCovers(req: Pick<PermReq, 'input_preview'>): TrustCovers | null {
	const covers = field(req, 'covers');
	return covers && WIDER.includes(covers) ? (covers as TrustCovers) : null;
}
