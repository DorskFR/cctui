import { describe, expect, it } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SessionOutcome } from '@bindings/SessionOutcome';
import { groupOf } from '../routes/sessions/sessions.logic';
import {
	OUTCOME_VIEW_KEY,
	bodyInLastReply,
	freshResults,
	outcomeAtTail,
	outcomeBucket,
	outcomeHeadline,
	outcomeView,
	setOutcomeView
} from './outcome';

function outcome(over: Partial<SessionOutcome> = {}): SessionOutcome {
	return {
		id: 'o-1',
		session_id: 's-1',
		status: 'result',
		headline: 'Opened PR 12',
		source: 'tool',
		created_at: '2026-11-16T10:00:00Z',
		...over
	};
}

function session(over: Partial<SessionListItem>): SessionListItem {
	return { id: 's-1', bucket: 'done', status: 'active', ...over } as SessionListItem;
}

describe('the bucket of an idle session follows its newest outcome', () => {
	it('lands an idle session with a result in Completed', () => {
		const s = session({ latest_outcome: outcome() });
		expect(outcomeBucket(s)).toBe('done');
		expect(groupOf(s)).toBe('done');
	});

	it('lands an idle session that ended without an outcome in Completed', () => {
		expect(outcomeBucket(session({}))).toBe('done');
		const inferred = outcome({ status: 'ended_without_outcome', source: 'inferred' });
		expect(groupOf(session({ latest_outcome: inferred }))).toBe('done');
	});

	it('files a failed outcome under Needs input', () => {
		expect(groupOf(session({ latest_outcome: outcome({ status: 'failed' }) }))).toBe(
			'blocked'
		);
	});

	it('files a declared needs-input outcome under Needs input', () => {
		expect(groupOf(session({ latest_outcome: outcome({ status: 'needs_input' }) }))).toBe(
			'blocked'
		);
	});

	it('leaves a live bucket alone whatever the last outcome said', () => {
		const s = session({ bucket: 'working', latest_outcome: outcome() });
		expect(outcomeBucket(s)).toBe('working');
		expect(outcomeBucket(session({ bucket: 'blocked' }))).toBe('blocked');
	});
});

describe('outcome headline and completion alerts', () => {
	it('shows a declared headline and hides the inferred stock one', () => {
		expect(outcomeHeadline(outcome())).toBe('✓ Opened PR 12');
		expect(outcomeHeadline(outcome({ status: 'failed', headline: 'no repo' }))).toBe(
			'✗ no repo'
		);
		expect(outcomeHeadline(outcome({ status: 'ended_without_outcome', source: 'inferred' })))
			.toBeNull();
		expect(outcomeHeadline(null)).toBeNull();
	});

	it('announces each result outcome once and ignores the rest', () => {
		const seen = new Set<string>();
		const done = session({ id: 'a', latest_outcome: outcome({ id: 'o-a' }) });
		const quiet = session({ id: 'b', latest_outcome: outcome({ id: 'o-b', status: 'failed' }) });
		expect(freshResults(seen, [done, quiet]).map((s) => s.id)).toEqual(['a']);
		expect(freshResults(seen, [done, quiet])).toEqual([]);
		const again = session({ id: 'a', latest_outcome: outcome({ id: 'o-a2' }) });
		expect(freshResults(seen, [again]).map((s) => s.id)).toEqual(['a']);
	});
});

function memoryStorage(): Storage {
	const map = new Map<string, string>();
	return {
		get length() {
			return map.size;
		},
		clear: () => map.clear(),
		getItem: (k) => map.get(k) ?? null,
		key: (i) => [...map.keys()][i] ?? null,
		removeItem: (k) => void map.delete(k),
		setItem: (k, v) => void map.set(k, v)
	};
}

describe('outcome strip view state', () => {
	it('starts shown', () => {
		expect(outcomeView('s-1', 'o-1', memoryStorage())).toBe('shown');
	});

	it('remembers a dismissal per session', () => {
		const store = memoryStorage();
		setOutcomeView('s-1', 'o-1', 'dismissed', store);
		expect(outcomeView('s-1', 'o-1', store)).toBe('dismissed');
		expect(outcomeView('s-3', 'o-3', store)).toBe('shown');
	});

	it('reads a record from the expandable strip as shown', () => {
		const store = memoryStorage();
		store.setItem(OUTCOME_VIEW_KEY, JSON.stringify({ 's-1': { outcome: 'o-1', view: 'expanded' } }));
		expect(outcomeView('s-1', 'o-1', store)).toBe('shown');
	});

	it('shows a newer outcome of a dismissed session again', () => {
		const store = memoryStorage();
		setOutcomeView('s-1', 'o-1', 'dismissed', store);
		expect(outcomeView('s-1', 'o-2', store)).toBe('shown');
	});

	it('keeps only the newest sessions', () => {
		const store = memoryStorage();
		for (let i = 0; i < 205; i++) setOutcomeView(`s-${i}`, 'o', 'dismissed', store);
		setOutcomeView('s-0', 'o', 'shown', store);
		const kept = Object.keys(JSON.parse(store.getItem(OUTCOME_VIEW_KEY) ?? '{}'));
		expect(kept).toHaveLength(200);
		expect(kept).not.toContain('s-1');
		expect(kept.at(-1)).toBe('s-0');
	});

	it('survives a corrupt record', () => {
		const store = memoryStorage();
		store.setItem(OUTCOME_VIEW_KEY, '{not json');
		expect(outcomeView('s-1', 'o-1', store)).toBe('shown');
		setOutcomeView('s-1', 'o-1', 'dismissed', store);
		expect(outcomeView('s-1', 'o-1', store)).toBe('dismissed');
	});
});

describe('outcomeAtTail', () => {
	const at = Date.parse('2026-11-16T10:00:00Z');
	const o = { created_at: '2026-11-16T10:00:00Z' };

	it('closes a transcript whose last prompt came before it', () => {
		const lines = [
			{ role: 'user', ts: at - 60_000 },
			{ role: 'assistant', ts: at - 1_000 },
			{ role: 'tool', ts: at + 5_000 }
		];
		expect(outcomeAtTail(o, lines)).toBe(true);
		expect(outcomeAtTail(o, [])).toBe(true);
	});

	it('steps aside once a newer prompt starts another turn', () => {
		const lines = [
			{ role: 'assistant', ts: at - 1_000 },
			{ role: 'user', ts: at + 30_000 }
		];
		expect(outcomeAtTail(o, lines)).toBe(false);
	});

	it('is false without an outcome or a readable date', () => {
		expect(outcomeAtTail(null, [])).toBe(false);
		expect(outcomeAtTail({ created_at: 'never' }, [])).toBe(false);
	});
});

describe('bodyInLastReply', () => {
	const body = 'All checks pass.\n\n- PR opened\n- CI green';

	it('matches the newest reply carrying the body, ignoring markdown and spacing', () => {
		const lines = [
			{ role: 'user', text: 'go' },
			{ role: 'assistant', text: 'Done. **All checks pass.**\n\n* PR opened\n* CI green\n\nresult: ok' },
			{ role: 'tool', text: 'ls' }
		];
		expect(bodyInLastReply(body, lines)).toBe(true);
	});

	it('only looks at the newest reply', () => {
		const lines = [
			{ role: 'assistant', text: body },
			{ role: 'assistant', text: 'Something else entirely.' }
		];
		expect(bodyInLastReply(body, lines)).toBe(false);
	});

	it('is false without a body or a reply', () => {
		expect(bodyInLastReply(null, [{ role: 'assistant', text: 'x' }])).toBe(false);
		expect(bodyInLastReply(body, [{ role: 'user', text: body }])).toBe(false);
	});
});
