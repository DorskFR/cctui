import type { Attachment } from 'svelte/attachments';
import { SvelteMap } from 'svelte/reactivity';

const shown = new SvelteMap<string, number>();

function count(id: string, by: number) {
	const n = (shown.get(id) ?? 0) + by;
	if (n > 0) shown.set(id, n);
	else shown.delete(id);
}

/** Whether a conversation of this session can be seen. */
export const isOnScreen = (id: string): boolean => shown.has(id);

/** The sessions whose conversation can be seen. */
export const sessionsOnScreen = (): string[] => [...shown.keys()];

/** Marks the element as the conversation of `id`, while it is in view. */
export const showsSession = (id: string): Attachment<HTMLElement> => {
	return (el) => {
		let seen = false;
		const see = (now: boolean) => {
			if (now === seen) return;
			seen = now;
			count(id, now ? 1 : -1);
		};
		const io = new IntersectionObserver((entries) => see(entries.at(-1)?.isIntersecting ?? false));
		io.observe(el);
		return () => {
			io.disconnect();
			see(false);
		};
	};
};
