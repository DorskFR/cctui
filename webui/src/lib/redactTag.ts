/** Must match the daemon's placeholder byte for byte. */
export const USER_REDACTED = '[REDACTED:user]';

const SPAN = /<redacted>([\s\S]*?)<\/redacted>/gi;
const OPEN = /<redacted>/i;
const CLOSE = /<\/redacted>/i;
const TAG = /<\/?redacted>/i;
const OPEN_LEN = '<redacted>'.length;
const CLOSE_LEN = '</redacted>'.length;

export interface RedactedSpan {
	start: number;
	end: number;
	value: string;
}

export function redactedSpans(text: string): RedactedSpan[] {
	const out: RedactedSpan[] = [];
	for (const m of text.matchAll(SPAN)) {
		if (!m[1]) continue;
		out.push({ start: m.index, end: m.index + m[0].length, value: m[1] });
	}
	return out;
}

export interface RedactedSegment {
	text: string;
	mask?: boolean;
}

/** Splits `text` for the Textarea mirror overlay: the inside of every closed
 *  span is masked unless its value is in `revealed`. The texts concatenate back
 *  to `text`. */
export function redactedSegments(text: string, revealed?: ReadonlySet<string>): RedactedSegment[] {
	const out: RedactedSegment[] = [];
	let at = 0;
	for (const span of redactedSpans(text)) {
		out.push({ text: text.slice(at, span.start + OPEN_LEN) });
		out.push({ text: span.value, mask: !revealed?.has(span.value) });
		at = span.end - CLOSE_LEN;
	}
	if (at < text.length) out.push({ text: text.slice(at) });
	return out;
}

export function redactUserSpans(text: string): string {
	if (!text) return text;
	return text.replace(SPAN, (whole, inner: string) => (inner ? USER_REDACTED : whole));
}

export function hasUnclosedTag(text: string): boolean {
	return OPEN.test(text.replace(SPAN, ' '));
}

/** Marks the selection as one span. A span it touches is taken in whole, and
 *  tags inside it go: a closing one would end the span early. */
export function wrapRedacted(
	text: string,
	start: number,
	end: number
): { text: string; selStart: number; selEnd: number } {
	let a = Math.max(0, Math.min(start, end, text.length));
	let b = Math.min(text.length, Math.max(start, end));
	for (const span of redactedSpans(text)) {
		if (span.start >= b || span.end <= a) continue;
		a = Math.min(a, span.start);
		b = Math.max(b, span.end);
	}
	let inner = text.slice(a, b);
	while (TAG.test(inner)) inner = inner.replace(TAG, '');
	const open = '<redacted>';
	const next = `${text.slice(0, a)}${open}${inner}</redacted>${text.slice(b)}`;
	return { text: next, selStart: a + open.length, selEnd: a + open.length + inner.length };
}

/** JSON documents are masked string by string, so a span cannot straddle two
 *  fields and corrupt the document. Everything else stays as written. */
export function redactStoredText(text: string): string {
	if (!text || !CLOSE.test(text)) return text;
	let parsed: unknown;
	try {
		parsed = JSON.parse(text);
	} catch {
		return redactUserSpans(text);
	}
	if (parsed === null || typeof parsed !== 'object') return redactUserSpans(text);
	return text.replace(/"(?:[^"\\]|\\.)*"/g, (raw) => {
		const value: string = JSON.parse(raw);
		const masked = redactUserSpans(value);
		return masked === value ? raw : JSON.stringify(masked);
	});
}
