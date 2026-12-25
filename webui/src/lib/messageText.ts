import { CCTUI_TAGS, LEGACY_TAGS } from '#lib/components/organisms/conversation/format.ts';

// A list row holds an excerpt, which can end before the closing tag.
const MESSAGE_WRAPPER_RE = new RegExp(
	`^\\s*<(${[CCTUI_TAGS.roomJoined, CCTUI_TAGS.room, CCTUI_TAGS.peerMessage, LEGACY_TAGS.peerMessage].join('|')})(?:\\s[^>]*)?>([\\s\\S]*?)(?:</\\1>|$)`
);

/** What a message says, without the wrapper of one that came from another session. */
export function messageText(text: string | null | undefined): string | null {
	return (text && MESSAGE_WRAPPER_RE.exec(text)?.[2].trim()) || text || null;
}
