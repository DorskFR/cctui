import type { SessionListItem } from '@bindings/SessionListItem';

/** Calls auto mode refused in a row, up to the last one. */
export function autoBlocksOf(s: Pick<SessionListItem, 'metadata'>): number {
	const meta = s.metadata;
	if (!meta || typeof meta !== 'object' || Array.isArray(meta)) return 0;
	return typeof meta.auto_blocks === 'number' ? meta.auto_blocks : 0;
}
