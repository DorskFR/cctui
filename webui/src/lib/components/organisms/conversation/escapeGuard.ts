/** Nested dialogs and the rename input take Escape for themselves; keep it
 *  from reaching the panel's document-level close handler. A popover needs the
 *  key's default, which closes it, and holds the panel open by itself. */
export function guardEscape(e: KeyboardEvent): void {
	if (e.key !== 'Escape') return;
	const target = e.target as Element | null;
	if (target?.closest('[popover]')) return;
	const own = (e.currentTarget as Element).closest('[role="dialog"]');
	if (target instanceof HTMLInputElement || target?.closest('[role="dialog"]') !== own) {
		e.preventDefault();
	}
}

/** Escape closes the open menu and nothing behind it. The backdrop goes by the
 *  focus, which stays on the menu's button. The browser closes the menu. */
export function keepForMenu(e: KeyboardEvent): void {
	if (e.key === 'Escape' && document.querySelector('[popover]:not([popover="manual"]):popover-open')) e.stopPropagation();
}
