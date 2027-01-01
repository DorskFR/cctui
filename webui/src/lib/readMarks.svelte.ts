import type { Attention } from './attention.svelte';

/**
 * Marks the open sessions read as they change, but only while somebody is at
 * the page. A mark held back is sent when they return.
 */
export function markWhileRead(
	attention: Attention,
	open: () => string[],
	mark: (ids: string[]) => void
): void {
	$effect(() => {
		void attention.returned;
		const ids = open();
		if (ids.length > 0 && attention.present()) mark(ids);
	});
}
