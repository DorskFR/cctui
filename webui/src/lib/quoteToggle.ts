/** Toggles a `> ` quote on every line the selection touches. A selection comes
 *  back covering those whole lines, a bare caret keeps its place in its line. */
export function toggleQuote(
	text: string,
	start: number,
	end: number
): { text: string; selStart: number; selEnd: number } {
	const a = Math.max(0, Math.min(start, end, text.length));
	const b = Math.min(text.length, Math.max(start, end));
	// A selection ending just after a newline has nothing of the next line in it.
	const last = b > a && text[b - 1] === '\n' ? b - 1 : b;
	const from = a === 0 ? 0 : text.lastIndexOf('\n', a - 1) + 1;
	const nl = text.indexOf('\n', last);
	const to = nl === -1 ? text.length : nl;

	const lines = text.slice(from, to).split('\n');
	const filled = lines.filter((l) => l.trim() !== '');
	const quoted = filled.length > 0 && filled.every((l) => l.startsWith('>'));
	const block = lines
		.map((l) => (quoted ? l.replace(/^> ?/, '') : l === '' ? '>' : `> ${l}`))
		.join('\n');
	const next = text.slice(0, from) + block + text.slice(to);

	if (a === b) {
		const caret = Math.max(from, a + block.length - (to - from));
		return { text: next, selStart: caret, selEnd: caret };
	}
	return { text: next, selStart: from, selEnd: from + block.length };
}
