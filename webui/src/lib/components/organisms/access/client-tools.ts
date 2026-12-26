import { m } from '#lib/paraglide/messages.js';

const WORD = /^[A-Za-z0-9_-]+$/;

/** `mcp__SERVER__TOOL`, or `*` for all of one server; the server refuses the same. */
function parts(name: string): [server: string, tool: string] | null {
	const rest = name.startsWith('mcp__') ? name.slice(5) : '';
	const at = rest.indexOf('__');
	const [server, tool] = [rest.slice(0, at), rest.slice(at + 2)];
	if (at < 1 || !WORD.test(server) || !(tool === '*' || WORD.test(tool))) return null;
	return server.toLowerCase() === 'cctui' ? null : [server, tool];
}

export const toolList = (text: string): string[] => [...new Set(text.split(/[\s,]+/).filter(Boolean))];

export const badTool = (names: string[]): string | undefined => names.find((name) => parts(name) === null);

/** What a rule allows, in words. */
export function toolWords(name: string): string {
	const [server, tool] = parts(name) ?? ['', name];
	if (!server) return name;
	return tool === '*' ? m.client_tools_all({ server }) : m.client_tools_one({ tool, server });
}
