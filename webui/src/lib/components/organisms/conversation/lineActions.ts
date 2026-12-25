// Per-message line actions (copy-as-Markdown, save-as-PNG) for the conversation
// drawer.
import { errMessage } from '#lib/api.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { copyText } from '#lib/clipboard.ts';
import { lineMarkdown } from './format';
import type { Line } from './types';
import { m } from '#lib/paraglide/messages.js';

export async function copyLineMarkdown(ln: Line) {
	await copyText(lineMarkdown(ln), m.conversation_copied_markdown());
}

export function bubbleSelection(bubble: Element | null): string | null {
	if (!bubble) return null;
	const sel = window.getSelection?.();
	if (!sel || sel.isCollapsed || sel.rangeCount === 0) return null;
	const text = sel.toString().trim();
	if (!text) return null;
	if (!sel.anchorNode || !sel.focusNode) return null;
	if (!bubble.contains(sel.anchorNode) || !bubble.contains(sel.focusNode)) return null;
	return text;
}

const UNCLAMP: [string, string][] = [
	['max-height', 'none'],
	['overflow', 'visible'],
	['mask-image', 'none'],
	['-webkit-mask-image', 'none']
];

// Lift a collapsed bubble's clamp with inline styles for the capture, and take
// its expand control out of the layout: the rasteriser copies the live node's
// computed styles, so the copy shows exactly what the screen shows.
// Returns the undo, which puts the bubble back the way the reader left it.
function unclampForCapture(node: HTMLElement): () => void {
	const undo: (() => void)[] = [];
	for (const b of node.querySelectorAll<HTMLElement>('.bubble.clamped, .bubble.cut')) {
		for (const [prop, value] of UNCLAMP) {
			const prev = b.style.getPropertyValue(prop);
			const prio = b.style.getPropertyPriority(prop);
			b.style.setProperty(prop, value, 'important');
			undo.push(() => {
				if (prev) b.style.setProperty(prop, prev, prio);
				else b.style.removeProperty(prop);
			});
		}
	}
	for (const t of node.querySelectorAll<HTMLElement>('[data-bubble-toggle]')) {
		const prev = t.style.display;
		t.style.display = 'none';
		undo.push(() => {
			t.style.display = prev;
		});
	}
	return () => {
		for (const u of undo) u();
	};
}

export const isExpandControl = (n: Node): boolean =>
	n instanceof HTMLElement && n.hasAttribute('data-bubble-toggle');

// Save a single message as a PNG, rendered with the current theme, always
// whole: a collapsed bubble is captured expanded, without its expand control.
// We snapshot the live `.line` node (so theme colors come for free), filtering
// out the hover action buttons, and bake the page background in so transparent
// bubbles read correctly. html-to-image is loaded on demand to keep it out of
// the main bundle.
export async function saveLineImage(from: Element, ln: Line) {
	const node = from.closest<HTMLElement>('.line');
	if (!node) return;
	try {
		const bg = getComputedStyle(document.body).getPropertyValue('--bg').trim() || '#1e1e1e';
		const { toPng } = await import('html-to-image');
		// Capture the ACTUAL on-screen node in place — do NOT clone it off into a
		// detached/hidden element first. html-to-image rasterises by serialising the
		// node into an SVG <foreignObject>, reading each element's *computed* style;
		// on a clone moved out of the live cascade the `color-mix()`/CSS-variable
		// theme tokens (and any `opacity:0` on the capture root) resolve to nothing,
		// yielding a blank PNG. The visible node is already laid out with fonts
		// loaded and every var/color-mix resolved, so capturing it directly paints
		// the full content. We only hide the hover action buttons and lift the
		// bubble clamp for the duration of the capture, then restore them.
		const scroller = node.closest<HTMLElement>('.conv');
		const scrollTop = scroller?.scrollTop;
		const actions = node.querySelector<HTMLElement>('.line-actions');
		const prevActionsDisplay = actions?.style.display ?? '';
		if (actions) actions.style.display = 'none';
		const reclamp = unclampForCapture(node);
		let dataUrl: string;
		try {
			// Make sure fonts are ready so glyphs paint rather than render as blank
			// boxes, and let the layout settle (the hidden action buttons reflow).
			if (document.fonts?.ready) await document.fonts.ready;
			await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
			const rect = node.getBoundingClientRect();
			// The capture adds a uniform PADDING with box-sizing:border-box, which
			// shrinks the content box by 2×pad — so the content (laid out at its full
			// width) was clipped on the right by ~pad. Add the padding to the
			// requested dimensions so the content keeps its full width and the padding
			// sits OUTSIDE it.
			const pad = 16;
			// scrollHeight/Width captures the full content even if the node is inside a
			// scroll container, so nothing is clipped vertically.
			const contentW = Math.ceil(Math.max(rect.width, node.scrollWidth));
			const contentH = Math.ceil(Math.max(rect.height, node.scrollHeight));
			dataUrl = await toPng(node, {
				pixelRatio: 2,
				cacheBust: true,
				backgroundColor: bg,
				width: contentW + pad * 2,
				height: contentH + pad * 2,
				filter: (n) => !isExpandControl(n),
				style: { margin: '0', padding: `${pad}px`, boxSizing: 'border-box', background: bg }
			});
		} finally {
			reclamp();
			if (actions) actions.style.display = prevActionsDisplay;
			if (scroller && scrollTop !== undefined) scroller.scrollTop = scrollTop;
		}
		const a = document.createElement('a');
		a.download = `cctui-message-${ln.ts}.png`;
		a.href = dataUrl;
		a.click();
		toasts.ok(m.conversation_saved_image());
	} catch (err) {
		toasts.error(m.conversation_image_export_failed({ message: errMessage(err) }));
	}
}
