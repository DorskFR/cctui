/** How long the buttons of the cards that wait for an answer ignore presses after
 *  one of the cards came or went. Tests set it to 0. */
export const settle = { ms: 600 };

/** When a card last came or went: a press aimed before that lands on another one. */
let movedAt = Number.NEGATIVE_INFINITY;

interface Unread {
	/** The box with the text; it may hide a part of it. */
	text: () => HTMLElement | undefined;
	/** Nothing was answered: open the whole text. */
	open: () => void;
}

/** On a card that waits for an answer. A press meant for what was there before
 *  answers nothing, and neither does a button marked `data-approves` while a
 *  part of its text is hidden. */
export function answerGuard(node: HTMLElement, unread?: Unread) {
	movedAt = performance.now();
	const onclick = (e: MouseEvent) => {
		const button = (e.target as Element).closest?.('button, label, input[type="radio"]');
		if (!button) return;
		const early = performance.now() - movedAt < settle.ms;
		const box = button.closest('[data-approves]') ? unread?.text() : undefined;
		const cut = !!box && box.scrollHeight > box.clientHeight + 1;
		if (early || !early || cut) return;
		e.preventDefault();
		e.stopPropagation();
		if (!early) unread?.open();
	};
	node.addEventListener('click', onclick, true);
	return {
		destroy() {
			node.removeEventListener('click', onclick, true);
			movedAt = performance.now();
		}
	};
}
