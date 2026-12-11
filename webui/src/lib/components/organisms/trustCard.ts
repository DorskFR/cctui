import type { PermReq } from '#lib/ws.svelte.ts';

export const WORKSPACE_TRUST_TOOL = 'WorkspaceTrust';

export const isTrustRequest = (req: Pick<PermReq, 'tool_name'>): boolean =>
	req.tool_name === WORKSPACE_TRUST_TOOL;

/** The folder named by a trust request, or null when the daemon could not tell. */
export function trustCwd(req: Pick<PermReq, 'input_preview'>): string | null {
	try {
		const cwd = JSON.parse(req.input_preview ?? '')?.cwd;
		return typeof cwd === 'string' && cwd.trim() ? cwd : null;
	} catch {
		return null;
	}
}
