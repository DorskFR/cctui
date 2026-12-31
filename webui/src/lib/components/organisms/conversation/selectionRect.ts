/** Touch devices put a menu of their own at the selection. */
export const touchFirst = (): boolean =>
	typeof window !== 'undefined' && window.matchMedia?.('(pointer: coarse)').matches === true;

/** The part of `rect` inside `frame`, or null when it is out of sight. */
export function inSight(rect: DOMRect, frame: DOMRect): DOMRect | null {
	const left = Math.max(rect.left, frame.left);
	const top = Math.max(rect.top, frame.top);
	const right = Math.min(rect.right, frame.right);
	const bottom = Math.min(rect.bottom, frame.bottom);
	return right > left && bottom > top ? new DOMRect(left, top, right - left, bottom - top) : null;
}

/** How far the menu that Android puts over a selection in the field stands out
 *  above the composer. */
const NATIVE_MENU_PX = 36;
/** How far the handles of a selection hang below it, and a bar's height. */
const HANDLES_PX = 88;

/** The upper edge of the composer in the same pane, for a bar docked on it. For
 *  text selected in the field the bar goes above the native menu; for text
 *  selected in a message just above the bar, to the side its last handle isn't. */
export function dockRect(from: Element, selected: { field: true } | { end: DOMRect }): DOMRect | null {
	const pane = from.closest('.conv-pane') ?? document;
	const r = pane.querySelector('[data-journey="composer"]')?.getBoundingClientRect();
	if (!r || r.height <= 0) return null;
	if ('field' in selected) return new DOMRect(r.left + 8, r.top - NATIVE_MENU_PX, 1, 1);
	const { end } = selected;
	const away = end.bottom > r.top - HANDLES_PX && end.right < r.left + r.width / 2;
	return new DOMRect(away ? r.right - 8 : r.left + 8, r.top, 1, 1);
}

const COPIED = [
	'direction', 'boxSizing', 'borderTopWidth', 'borderRightWidth', 'borderBottomWidth', 'borderLeftWidth',
	'borderStyle', 'paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft', 'fontStyle', 'fontVariant',
	'fontWeight', 'fontStretch', 'fontSize', 'fontFamily', 'lineHeight', 'textAlign', 'textIndent',
	'textTransform', 'letterSpacing', 'wordSpacing', 'tabSize'
] as const;

/** Where the selected text of a textarea is drawn. The browser doesn't say, so
 *  the same text is laid out unseen in the same box. */
export function textareaSelectionRect(el: HTMLTextAreaElement): DOMRect | null {
	const { selectionStart: start, selectionEnd: end, value } = el;
	if (start === end) return null;
	const box = el.getBoundingClientRect();
	const css = getComputedStyle(el);
	const copy = document.createElement('div');
	for (const p of COPIED) copy.style[p] = css[p];
	Object.assign(copy.style, {
		position: 'fixed',
		visibility: 'hidden',
		left: `${box.left}px`,
		top: `${box.top - el.scrollTop}px`,
		width: `${el.clientWidth + Number.parseFloat(css.borderLeftWidth) + Number.parseFloat(css.borderRightWidth)}px`,
		whiteSpace: 'pre-wrap',
		overflowWrap: 'break-word'
	});
	const span = document.createElement('span');
	span.textContent = value.slice(start, end);
	copy.append(value.slice(0, start), span, value.slice(end) || ' ');
	document.body.append(copy);
	const rect = span.getBoundingClientRect();
	copy.remove();
	return inSight(rect, box);
}
