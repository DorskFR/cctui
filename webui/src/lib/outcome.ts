import type { Bucket } from '@bindings/Bucket';
import type { OutcomeStatus } from '@bindings/OutcomeStatus';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SessionOutcome } from '@bindings/SessionOutcome';

/** An idle session is Completed unless its newest outcome asks for the user:
 *  a declared need for input, or a failure. */
export function outcomeBucket(s: SessionListItem): Bucket {
	const bucket = s.bucket ?? 'working';
	if (bucket !== 'done') return bucket;
	switch (s.latest_outcome?.status) {
		case 'needs_input':
		case 'failed':
			return 'blocked';
		default:
			return 'done';
	}
}

const GLYPH: Record<OutcomeStatus, string> = {
	result: '✓',
	needs_input: '✋',
	failed: '✗',
	ended_without_outcome: '⚠'
};

/** `null` for an inferred outcome: its stock headline says less than the last message. */
export function outcomeHeadline(o: SessionOutcome | null | undefined): string | null {
	if (!o || o.source === 'inferred') return null;
	return `${GLYPH[o.status]} ${o.headline}`;
}

export function outcomeTone(status: OutcomeStatus): 'neutral' | 'warn' | 'danger' {
	switch (status) {
		case 'needs_input':
			return 'warn';
		case 'failed':
			return 'danger';
		default:
			return 'neutral';
	}
}

/** Sessions whose `result` outcome is not in `seen` yet; records them as seen. */
export function freshResults(seen: Set<string>, sessions: SessionListItem[]): SessionListItem[] {
	const fresh: SessionListItem[] = [];
	for (const s of sessions) {
		const o = s.latest_outcome;
		if (o?.status !== 'result' || seen.has(o.id)) continue;
		seen.add(o.id);
		fresh.push(s);
	}
	return fresh;
}

const squash = (s: string) => s.replace(/[\s*_`#>-]+/g, ' ').trim().toLowerCase();

/** Whether `b` right behind `a` goes on with its last word or number: "5" and ".50". */
const goesOn = (a: string, b: string) => /[\p{L}\p{N}][.,]?$/u.test(a) && /^[.,]?[\p{L}\p{N}]/u.test(b);

/** Whether `text` has `part` as whole words: "PR 1" is not in "PR 12", nor "1.2" in "1.2.3". */
function hasWords(text: string, part: string): boolean {
	if (!part) return true;
	for (let at = text.indexOf(part); at !== -1; at = text.indexOf(part, at + 1)) {
		const end = at + part.length;
		if (!goesOn(text.slice(Math.max(0, at - 3), at), part) && !goesOn(part, text.slice(end, end + 3))) return true;
	}
	return false;
}

/** The newest assistant reply already carries the outcome body. */
export function bodyInLastReply(
	body: string | null | undefined,
	lines: readonly { role: string; text?: string }[]
): boolean {
	if (!body?.trim()) return false;
	for (let i = lines.length - 1; i >= 0; i--) {
		const l = lines[i];
		if (l.role !== 'assistant' || !l.text?.trim()) continue;
		return hasWords(squash(l.text), squash(body));
	}
	return false;
}

/** No user prompt came after the outcome, so it still closes the transcript. */
export function outcomeAtTail(
	outcome: Pick<SessionOutcome, 'created_at'> | null | undefined,
	lines: readonly { role: string; ts: number }[]
): boolean {
	if (!outcome) return false;
	const at = Date.parse(outcome.created_at);
	if (Number.isNaN(at)) return false;
	for (let i = lines.length - 1; i >= 0; i--) {
		if (lines[i].role === 'user') return lines[i].ts <= at;
	}
	return true;
}
