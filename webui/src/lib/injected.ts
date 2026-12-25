// No imports: the live frames and the drawer both read these, and the drawer's
// helpers import the frames.

// The wrappers cctui injects into agent prompts. Keep in sync with
// `cctui-proto/src/injected.rs`. Stored history is immutable, so readers accept
// the legacy names forever.
export const CCTUI_TAGS = {
	sessionContext: 'cctui-session-context',
	previousConversation: 'cctui-previous-conversation',
	previousSessions: 'cctui-previous-sessions',
	children: 'cctui-children',
	heldMessages: 'cctui-held-messages',
	peerMessage: 'cctui-peer-message',
	room: 'cctui-room',
	roomJoined: 'cctui-room-joined'
} as const;
export const LEGACY_TAGS = {
	sessionContext: 'session-context',
	previousConversation: 'previous-conversation',
	peerMessage: 'cross-session-message'
} as const;

export type InjectedKind = 'session-context' | 'previous-conversation';

export interface InjectedBlock {
	kind: InjectedKind;
	/** The tag as written, legacy or namespaced. */
	tag: string;
	/** Entity-decoded attributes. */
	attrs: Record<string, string>;
	body: string;
}

const INJECTED_KINDS = new Map<string, InjectedKind>([
	[CCTUI_TAGS.sessionContext, 'session-context'],
	[CCTUI_TAGS.children, 'session-context'],
	[CCTUI_TAGS.heldMessages, 'session-context'],
	[LEGACY_TAGS.sessionContext, 'session-context'],
	[CCTUI_TAGS.previousConversation, 'previous-conversation'],
	[CCTUI_TAGS.previousSessions, 'previous-conversation'],
	[LEGACY_TAGS.previousConversation, 'previous-conversation']
]);
const INJECTED_ATTR_RE = /(?:^|\s)([a-z-]+)="([^"]*)"/g;

function decodeEntities(raw: string): string {
	return raw
		.replace(/&quot;/g, '"')
		.replace(/&lt;/g, '<')
		.replace(/&gt;/g, '>')
		.replace(/&#39;/g, "'")
		.replace(/&amp;/g, '&');
}

function skipSeparators(s: string): string {
	for (;;) {
		const t = s.trimStart();
		if (!t.startsWith('===')) return t;
		const after = t.slice(3);
		const nl = after.indexOf('\n');
		const end = nl === -1 ? after.length : nl;
		if (after.slice(0, end).trim()) return t;
		s = after.slice(end);
	}
}

function opensTag(s: string, at: number, tag: string): boolean {
	if (!s.startsWith(`<${tag}`, at)) return false;
	const c = s.charAt(at + tag.length + 1);
	return c === '>' || /\s/.test(c);
}

// Counts nested blocks of the same tag: a legacy follow-up of a follow-up.
function balancedClose(s: string, tag: string, close: string): number {
	let depth = 0;
	for (let i = s.indexOf('<'); i !== -1; i = s.indexOf('<', i + 1)) {
		if (s.startsWith(close, i)) {
			if (depth === 0) return i;
			depth--;
		} else if (opensTag(s, i, tag)) depth++;
	}
	return -1;
}

// A `>` inside a quoted value does not end the tag. With a quote still open at the
// end of its line the first one does.
function tagEnd(s: string): number {
	let quoted = false;
	for (let i = 0; i < s.length; i++) {
		const c = s[i];
		if (c === '"') quoted = !quoted;
		else if (c === '>' && !quoted) return i;
		else if (c === '\n' && quoted) break;
	}
	return s.indexOf('>');
}

function parseInjectedBlock(s: string): { block: InjectedBlock; rest: string } | null {
	if (!s.startsWith('<')) return null;
	const tag = /^[a-z-]*/.exec(s.slice(1))?.[0] ?? '';
	const kind = INJECTED_KINDS.get(tag);
	if (!kind) return null;
	const afterName = s.slice(1 + tag.length);
	const gt = tagEnd(afterName);
	if (gt === -1) return null;
	const rawAttrs = afterName.slice(0, gt);
	if (rawAttrs && !/^\s/.test(rawAttrs)) return null;
	const inner = afterName.slice(gt + 1);
	const close = `</${tag}>`;
	let end = balancedClose(inner, tag, close);
	if (end === -1) end = inner.lastIndexOf(close);
	if (end === -1) return null;
	const attrs: Record<string, string> = {};
	// Of a name given twice the first counts, as in Rust.
	for (const a of [...rawAttrs.matchAll(INJECTED_ATTR_RE)].reverse()) attrs[a[1]] = decodeEntities(a[2]);
	return {
		block: { kind, tag, attrs, body: inner.slice(0, end).trim() },
		rest: inner.slice(end + close.length)
	};
}

/** Split the wrappers leading a turn from the prose after them. Only
 *  consecutive blocks at the head count, separated by whitespace or the legacy
 *  `===` line; a tag quoted mid-message is prose. Mirrors `split_injected` in
 *  `cctui-proto/src/injected.rs`. */
export function splitInjected(content: string): { blocks: InjectedBlock[]; prose: string } {
	const blocks: InjectedBlock[] = [];
	let rest = content;
	for (;;) {
		const next = parseInjectedBlock(skipSeparators(rest));
		if (!next) break;
		blocks.push(next.block);
		rest = next.rest;
	}
	return blocks.length ? { blocks, prose: skipSeparators(rest) } : { blocks, prose: content };
}
