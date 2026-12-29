import type { Attachment } from 'svelte/attachments';

const composers = new Map<Element, { clear: number; bottom: number }>();

/** Composers whose lower edges are this close share the bottom row. */
const ROW_PX = 8;
/** A pinned bar is no further than the navigation from the bottom edge. */
const PINNED_PX = 120;

function publish(): void {
	const all = [...composers.values()].filter((c) => c.clear > 0);
	const lowest = Math.max(...all.map((c) => c.bottom));
	const row = all.filter((c) => c.bottom >= lowest - ROW_PX);
	set('--composer-clear', all);
	set('--composer-row-clear', row);
}

function set(name: string, among: { clear: number }[]) {
	const root = document.documentElement.style;
	if (among.length) root.setProperty(name, `${Math.max(...among.map((c) => c.clear))}px`);
	else root.removeProperty(name);
}

/** How far a composer reaches up from the viewport bottom; one in the upper
 *  half of the screen does not hold the toasts up. */
export function clearanceOf(rect: Pick<DOMRect, 'top' | 'bottom' | 'height'>, viewportH: number): number {
	if (rect.height <= 0 || rect.bottom < viewportH / 2) return 0;
	return Math.max(0, Math.round(viewportH - rect.top));
}

/** Publishes on the document element how high the mounted composers reach, so
 *  what floats at the bottom can sit above them: `--composer-clear` over all of
 *  them, `--composer-row-clear` over the bottom row alone. */
export const composerClearance: Attachment<HTMLElement> = (el) => publishes(el, () => true);

/** The same for a bar that sticks to the bottom edge, while it does. */
export const pinnedBarClearance: Attachment<HTMLElement> = (el) =>
	publishes(el, (rect) => innerHeight - rect.bottom < PINNED_PX);

function publishes(el: HTMLElement, counts: (rect: DOMRect) => boolean) {
	const measure = () => {
		const rect = el.getBoundingClientRect();
		composers.set(el, { clear: counts(rect) ? clearanceOf(rect, innerHeight) : 0, bottom: rect.bottom });
		publish();
	};
	measure();
	const ro = new ResizeObserver(measure);
	ro.observe(el);
	const events = ['resize', 'transitionend', 'animationend'] as const;
	for (const ev of events) addEventListener(ev, measure);
	addEventListener('scroll', measure, { capture: true, passive: true });
	return () => {
		ro.disconnect();
		for (const ev of events) removeEventListener(ev, measure);
		removeEventListener('scroll', measure, { capture: true });
		composers.delete(el);
		publish();
	};
}

const feet = new Map<Element, { clear: number }>();

/** Publishes as `--transcript-foot` how far the lower edge of a conversation is
 *  from the bottom of the viewport: what floats there covers neither the message
 *  field nor what is open above it. */
export const transcriptFoot: Attachment<HTMLElement> = (el) => {
	const measure = () => {
		const rect = el.getBoundingClientRect();
		feet.set(el, { clear: rect.height > 0 ? Math.max(0, Math.round(innerHeight - rect.bottom)) : 0 });
		set('--transcript-foot', [...feet.values()]);
	};
	measure();
	const ro = new ResizeObserver(measure);
	ro.observe(el);
	const events = ['resize', 'transitionend', 'animationend'] as const;
	for (const ev of events) addEventListener(ev, measure);
	return () => {
		ro.disconnect();
		for (const ev of events) removeEventListener(ev, measure);
		feet.delete(el);
		set('--transcript-foot', [...feet.values()]);
	};
};
