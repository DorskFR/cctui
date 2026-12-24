import { describe, expect, it } from 'vitest';
import type { SessionDiagnoseResponse } from '@bindings/SessionDiagnoseResponse';
import type { SessionDiagnose } from '@bindings/SessionDiagnose';
import type { DiagnoseFact } from '@bindings/DiagnoseFact';
import {
	diagnoseBlocks,
	type diagnoseRows,
	type DiagnoseBlock
} from './diagnoseRows';
import blocksSource from './components/molecules/DiagnoseBlocks.svelte?raw';
import dotSource from './components/molecules/SessionDot.svelte?raw';
import factsSource from './components/molecules/SessionDotFacts.svelte?raw';

const NOW = 1_700_000_000_000;

function fact<T>(value: T | null, over: Partial<DiagnoseFact<T>> = {}): DiagnoseFact<T> {
	return {
		value,
		age_ms: 1_000,
		source: 'hook',
		missing_reason: value === null ? 'not observed' : null,
		...over
	};
}

function daemon(over: Partial<SessionDiagnose> = {}): SessionDiagnose {
	return {
		local_id: 's1',
		short: 'abcd1234',
		generated_at_ms: NOW,
		adapter: 'claude_code',
		effective_state: fact({ verdict: 'hook', state: 'working' }),
		last_hook_event: fact({ kind: 'PostToolUse' }),
		attach: fact({ phase: 'attached', last_probe_alive: true }),
		pty_output: fact({ last_output_age_ms: 500 }),
		claude_socket: fact({ path: '/tmp/s.sock', live: true, candidates: [] }),
		transcript: fact({ path: '/t.jsonl', tail_offset: 0 }),
		prompts: fact({ pending_ask: false, parked_perm_hook: false }),
		permission_mode: fact('default'),
		dispatch: fact({ seen_busy: true, done: false, marker_path: '/m' }),
		gateway: fact({ server_configured: true }),
		...over
	} as SessionDiagnose;
}

function report(over: Partial<SessionDiagnoseResponse> = {}): SessionDiagnoseResponse {
	return {
		session_id: 's1',
		daemon: daemon(),
		daemon_error: null,
		silence: [],
		server: {
			status: 'active',
			adapter_id: 'claude_code',
			account_bound: true,
			accounts: ['team'],
			machine_last_seen_ms: NOW - 2_000
		},
		...over
	};
}

const block = (rows: ReturnType<typeof diagnoseRows>, b: DiagnoseBlock) =>
	diagnoseBlocks(rows).find((x) => x.block === b)!;

describe('diagnoseOwnership', () => {
	const withServer = (over: Partial<SessionDiagnoseResponse['server']>) =>
		report({ server: { ...report().server, ...over } });

	it('is rendered in the tooltip next to the blocks', () => {
		expect(factsSource).toContain('diagnoseOwnership(');
		expect(blocksSource).toContain('m.diagnose_row_owner()');
		expect(blocksSource).toContain('m.diagnose_row_spawned_by()');
	});
});

describe('the dot tooltip is the only diagnose surface', () => {
	it('builds its blocks from diagnoseRows and the lazily fetched report', () => {
		expect(factsSource).toContain('diagnoseRows(');
		expect(factsSource).toContain('useSessionDiagnose(');
		expect(dotSource).toContain('armed = true');
	});

	it('keeps the query out of the dot itself: no observer until the tooltip is armed', () => {
		expect(dotSource).not.toContain('useSessionDiagnose');
		expect(dotSource).toContain('{#if armed}');
	});

	it('has no link to a diagnose panel', () => {
		expect(dotSource).not.toContain('diagnose=1');
		expect(dotSource).not.toContain('DiagnosePanel');
	});

	it('trims non-green details and offers the full text on the clipboard', () => {
		expect(blocksSource).toContain('trimDetail(r.detail)');
		expect(blocksSource).toContain('<CopyButton');
		expect(blocksSource).toContain("b.status !== 'ok'");
	});

	it('adds no :global override', () => {
		for (const src of [blocksSource, dotSource, factsSource]) expect(src).not.toContain(':global(');
	});
});
