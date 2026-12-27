import { describe, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import { LineRenderer } from './lineRender.svelte';
import { PENDING_MARK_KEY } from './threadView';
import { allFilter } from './filters';

const MACHINE = '0f8fad5b-d9cb-469f-a165-70867728950e';
const said = (content: string, seq: number) =>
	({ type: 'text', content, meta: false, kind: null, ts: seq, message_id: null, usage: null, seq }) as AgentEvent;

const view = { msgFilter: allFilter(true), prettyJson: true, prettyDiff: true, prettyTables: true, paneWidth: null };

function renderer(head: string, events: AgentEvent[] = []) {
	return new LineRenderer({
		id: () => head,
		machineId: () => MACHINE,
		view: () => view,
		highlight: () => [],
		events: () => events,
		scheduledTurns: () => undefined,
		pending: () => new Set(),
		failed: () => new Map(),
		retrying: () => new Map(),
		askPreamble: () => null,
		planPreamble: () => null
	});
}

describe('a generation of a follow-up line', () => {
	const picture = said('![shot](cctui-img://ab-1) and /tmp/notes.md', 1);
	const html = (r: LineRenderer, sessionId: string) =>
		r.segmentLines({ sessionId, events: [picture] }).map((l) => l.html ?? '').join('');

	it('asks its own session for its pictures and files', () => {
		const r = renderer('head', [picture]);
		expect(html(r, 'older')).toContain('/api/v1/sessions/older/images/ab-1');
		expect(html(r, 'oldest')).toContain('/api/v1/sessions/oldest/images/ab-1');
		expect(html(r, 'older')).toContain('session_id=older');
		expect(r.lines.map((l) => l.html ?? '').join('')).toContain('/api/v1/sessions/head/images/ab-1');
	});

	it('asks the session an inserted conversation names', () => {
		const inserted = said(
			'\u25b7 User: <cctui-previous-conversation session="one" id="older">\n![shot](cctui-img://ab-1)\n</cctui-previous-conversation>\n\ngo on ![own](cctui-img://cd-2)',
			1
		);
		const html = renderer('head', [inserted]).lines.map((l) => l.html ?? '').join('');
		expect(html).toContain('/api/v1/sessions/older/images/ab-1');
		expect(html).toContain('/api/v1/sessions/head/images/cd-2');
	});

	it('keeps the head for the mark of a follow-up that has no session yet', () => {
		expect(html(renderer('head'), PENDING_MARK_KEY)).toContain('/api/v1/sessions/head/images/ab-1');
	});
});
