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

export function outcomeTone(status: OutcomeStatus): 'ok' | 'warn' | 'danger' {
	switch (status) {
		case 'result':
			return 'ok';
		case 'failed':
			return 'danger';
		default:
			return 'warn';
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

/** Whether the pinned outcome strip shows. A newer outcome shows again. */
export type OutcomeView = 'shown' | 'dismissed';

export const OUTCOME_VIEW_KEY = 'cctui_outcome_view';
const OUTCOME_VIEW_MAX = 200;

type ViewMap = Record<string, { outcome: string; view: OutcomeView }>;

function readViews(storage: Storage): ViewMap {
	try {
		const raw = JSON.parse(storage.getItem(OUTCOME_VIEW_KEY) ?? '{}');
		return raw && typeof raw === 'object' && !Array.isArray(raw) ? (raw as ViewMap) : {};
	} catch {
		return {};
	}
}

export function outcomeView(
	sessionId: string,
	outcomeId: string,
	storage: Storage = localStorage
): OutcomeView {
	const v = readViews(storage)[sessionId];
	return v?.outcome === outcomeId && v.view === 'dismissed' ? 'dismissed' : 'shown';
}

/** Remembers the newest sessions' choices, dropping the oldest past the cap. */
export function setOutcomeView(
	sessionId: string,
	outcomeId: string,
	view: OutcomeView,
	storage: Storage = localStorage
): void {
	const views = readViews(storage);
	delete views[sessionId];
	views[sessionId] = { outcome: outcomeId, view };
	const ids = Object.keys(views);
	for (const id of ids.slice(0, Math.max(0, ids.length - OUTCOME_VIEW_MAX))) delete views[id];
	try {
		storage.setItem(OUTCOME_VIEW_KEY, JSON.stringify(views));
	} catch {
		// storage full or blocked: the choice lasts for this page only
	}
}

const squash = (s: string) => s.replace(/[\s*_`#>-]+/g, ' ').trim().toLowerCase();

/** The newest assistant reply already carries the outcome body. */
export function bodyInLastReply(
	body: string | null | undefined,
	lines: readonly { role: string; text?: string }[]
): boolean {
	if (!body?.trim()) return false;
	for (let i = lines.length - 1; i >= 0; i--) {
		const l = lines[i];
		if (l.role !== 'assistant' || !l.text?.trim()) continue;
		return squash(l.text).includes(squash(body));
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
