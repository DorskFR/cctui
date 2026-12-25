import { afterAll, expect, it } from 'vitest';
import type { SessionDiagnoseResponse } from '@bindings/SessionDiagnoseResponse';
import type { SessionEndReason } from '@bindings/SessionEndReason';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SilenceReason } from '@bindings/SilenceReason';
import {
	diagnoseBlocks,
	diagnoseOwnership,
	diagnoseRows,
	statusDotClass,
	trimDetail,
	worstStatus,
	type DiagnoseRow,
	type DiagnoseStatus
} from './diagnoseRows';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const NOW = 1_700_000_000_000;
type Daemon = Record<string, unknown>;
const session = (over: object = {}) => ({ liveness: 'active', hibernated: false, account_name: 'team', has_token_credentials: true, ...over }) as SessionListItem;
const plain: Daemon = {
	generated_at_ms: NOW, effective_state: { value: { verdict: 'hook' } }, claude_socket: { value: { live: true, path: '/s' } },
	attach: { value: { phase: 'attached', last_probe_alive: true } }, last_hook_event: { value: { kind: 'Stop' }, age_ms: 1_000 }
};
const report = (daemon: Daemon | null, over: object = {}, server: object = {}) =>
	({ daemon, silence: [], server: { account_bound: true, accounts: ['pool'], ...server }, ...over }) as unknown as SessionDiagnoseResponse;
const lines = (rows: DiagnoseRow[], block: string) =>
	rows.filter((r) => r.block === block).map((r) => [r.label, r.status, r.short, r.detail ?? null]);

// An ended session shows how it ended: in the process row, red when it failed, unless the daemon or
// the machine was lost, which says nothing about the process and turns the daemon's row red. Every
// end reason, with and without a detail, a report and a recent heartbeat.
it('shows how a session ended', () => {
	const ends: [SessionEndReason, string, DiagnoseStatus][] = [
		['killed', 'killed', 'ok'], ['crashed', 'crashed', 'error'], ['oom_killed', 'out of memory', 'error'], ['reaped_inactive', 'reaped', 'ok'],
		['resume_failed', 'resume failed', 'error'], ['spawn_failed', 'failed', 'error'], ['other', 'ended', 'ok']
	];
	for (const end_detail of [null, 'why'])
		for (const r of [null, report(null, {}, { machine_last_seen_ms: NOW - 2_000 })]) {
			const online = r ? [['daemon', 'ok', 'daemon heartbeat 2s ago', null]] : [];
			for (const [end_reason, label, status] of ends) {
				const rows = diagnoseRows(session({ end_reason, end_detail }), r, NOW);
				same([end_reason, end_detail], lines(rows, 'process'), [['alive', status, label, end_detail]]);
				same([end_reason, end_detail], lines(rows, 'transport'), online);
			}
			for (const [end_reason, label] of [['daemon_lost', 'daemon lost'], ['machine_offline', 'machine offline']]) {
				const rows = diagnoseRows(session({ end_reason, end_detail, last_heartbeat: 'x' }), r, NOW);
				same([end_reason, end_detail], lines(rows, 'process'), [['alive', 'warn', 'unknown', null]]);
				same([end_reason, end_detail], lines(rows, 'transport'), [['daemon', 'error', label, end_detail]]);
			}
		}
	settle();
});

// A living one says how alive it is; the daemon is unreachable when it did not answer, else as old as
// its last word, on two clocks that may disagree. Every state.
it('shows a living session and its daemon', () => {
	const alive: [string, boolean, DiagnoseStatus, string][] = [
		['active', false, 'ok', 'alive'], ['stale', false, 'warn', 'quiet'], ['dead', false, 'warn', 'no recent heartbeat'],
		['active', true, 'ok', 'hibernated'], ['stale', true, 'ok', 'hibernated'], ['dead', true, 'ok', 'hibernated']
	];
	for (const [liveness, hibernated, status, short] of alive)
		for (const end_reason of [null, 'completed'])
			same([liveness, hibernated], lines(diagnoseRows(session({ liveness, hibernated, end_reason }), null, NOW), 'process'), [['alive', status, short, null]]);
	const seen: [number | null | undefined, string][] = [
		[undefined, 'online'], [null, 'online'], [NOW - 2_000, 'daemon heartbeat 2s ago'], [NOW, 'daemon heartbeat 0ms ago'], [NOW + 5_000, 'daemon heartbeat 0ms ago']
	];
	for (const [machine_last_seen_ms, short] of seen) {
		same(short, lines(diagnoseRows(session(), report(null, {}, { machine_last_seen_ms }), NOW), 'transport'), [['daemon', 'ok', short, null]]);
		same(short, lines(diagnoseRows(session(), report(null, { daemon_error: 'timeout' }, { machine_last_seen_ms }), NOW), 'transport'), [['daemon', 'error', 'unreachable', 'timeout']]);
	}
	same('heartbeat only', lines(diagnoseRows(session({ last_heartbeat: 'x' }), null, NOW), 'transport'), [['daemon', 'ok', 'online', null]]);
	same('nothing known', diagnoseRows(null, null, NOW), []);
	settle();
});

// What the daemon saw of a Claude session: its state, socket, attach and last event, each orange when
// missing, with the reason. Every pair of answers per fact.
it('shows the facts of a Claude session', () => {
	const gone = { value: null, missing_reason: 'not seen' };
	const states: [object, unknown[]][] = [
		[{ value: { verdict: 'hook', state: 'working', detail: 'd' } }, ['ok', 'working', 'd']],
		[{ value: { verdict: 'hook' } }, ['ok', 'hook', null]], [gone, ['warn', 'missing', 'not seen']], [{ value: null }, ['warn', 'missing', null]]
	];
	const sockets: [object, unknown[]][] = [
		[{ value: { live: true, path: '/s' } }, ['ok', 'live', '/s']], [{ value: { live: false, path: '/s' } }, ['warn', 'down', '/s']],
		[gone, ['warn', 'down', 'not seen']]
	];
	const attaches: [object, unknown[]][] = [
		[{ value: { phase: 'attached', last_probe_alive: true } }, ['ok', 'attached', null]], [{ value: { phase: 'attached' } }, ['ok', 'attached', null]],
		[{ value: { phase: 'attached', last_probe_alive: false } }, ['warn', 'attached', null]], [gone, ['warn', 'missing', 'not seen']]
	];
	const hooks: [object, unknown[]][] = [
		[{ value: { kind: 'Stop' }, age_ms: 1_000 }, ['ok', 'Stop · 1s ago', null]], [{ value: { kind: 'Stop' } }, ['ok', 'Stop · undated', null]],
		[gone, ['ok', 'undated', null]]
	];
	for (const [effective_state, state] of states)
		for (const [claude_socket, socket] of sockets)
			for (const [attach, attached] of attaches)
				for (const [last_hook_event, hook] of hooks) {
					const daemon = { generated_at_ms: NOW, effective_state, claude_socket, attach, last_hook_event };
					const rows = diagnoseRows(null, report(daemon), NOW);
					same(daemon, lines(rows, 'process'), [['effective state', ...state]]);
					same(daemon, lines(rows, 'transport').slice(1), [['claude socket', ...socket], ['attach', ...attached], ['last event', ...hook]]);
				}
	settle();
});

// A Codex or OpenCode session shows its server instead: red when down, an old Codex orange, with the
// error output; and why it is silent, orange only while it should speak, red when OpenCode's event
// stream is cut. Every combination.
it('shows the server of the other harnesses', () => {
	const tails: [object[] | undefined, string[], string[]][] = [
		[undefined, [], []], [[], [], []], [[{ ts_ms: NOW - 1_000, line: 'x' }, { ts_ms: NOW, line: 'y' }], ['1s ago  x', '0ms ago  y'], ['x', 'y']]
	];
	const text = (list: unknown[]) => list.filter(Boolean).join('\n') || null;
	for (const live of [true, false])
		for (const pid of [undefined, 7])
			for (const [stderr_tail, dated, bare] of tails)
				for (const busy of [true, false])
					for (const silent of [0, 1, 2]) {
						const server: [DiagnoseStatus, string] = live ? ['ok', pid ? 'pid 7' : 'down'] : ['error', 'down'];
						const why = (kinds: string[]) => kinds.slice(0, silent).map((kind) => ({ kind }) as SilenceReason);
						for (const version_supported of [true, false, null]) {
							const codex = { live, app_server_pid: pid, stderr_tail, version_supported, active_turn_id: busy ? 't' : null };
							const silence = why(['codex_no_turn', 'codex_not_live']);
							const said = ['No turn is in flight, so codex has nothing to answer.', 'No live app-server child owns this session.'].slice(0, silent);
							const r = report({ ...plain, codex }, { silence });
							const rows = diagnoseRows(null, r, NOW);
							const status = live && version_supported === false ? 'warn' : server[0];
							same(codex, lines(rows, 'process'), [['app-server', status, server[1], text(dated)]]);
							same(codex, lines(rows, 'transport').slice(1), [
								['Why is it silent?', silent && busy ? 'warn' : 'ok', said[0] ?? 'live', silent > 1 ? text(said) : null]
							]);
							const lost = diagnoseRows(session({ end_reason: 'daemon_lost', end_detail: 'why' }), r, NOW);
							same(codex, lines(lost, 'transport')[0], ['daemon', 'error', 'daemon lost', text(['why', ...bare])]);
						}
						for (const sse_connected of [true, false])
							for (const [server_version, api_generation, name] of [
								[null, null, ''], ['2.5', null, 'opencode 2.5'], [null, 'v2', 'opencode v2 API'], ['2.5', 'v2', 'opencode 2.5 · v2 API']
							]) {
								const opencode = {
									live, server_pid: pid, stderr_tail, turn_status: busy ? 'working' : 'idle', sse_connected, server_version, api_generation, server_url: 'http://o'
								};
								const said = ['No turn is in flight, so opencode has nothing to answer.', 'No live `opencode serve` owns this session.'].slice(0, silent);
								const rows = diagnoseRows(null, report({ ...plain, opencode }, { silence: why(['opencode_idle', 'opencode_not_live']) }), NOW);
								same(opencode, lines(rows, 'process'), [['opencode serve', ...server, text([name, 'http://o', ...dated])]]);
								const status = live && !sse_connected ? 'error' : silent && busy ? 'warn' : 'ok';
								same(opencode, lines(rows, 'transport').slice(1), [['Why is it silent?', status, said[0] ?? 'live', silent > 1 ? text(said) : null]]);
							}
					}
	settle();
});

// The account is orange when no live token binds it or the gateway never saw it; without an account
// there is nothing to say. The report's word counts before the session's. Every combination.
it('shows the account', () => {
	for (const account_name of [null, 'team'])
		for (const has_token_credentials of [true, false])
			for (const account_traffic_observed of [true, false, null])
				for (const bound of [null, true, false])
					for (const accounts of [[], ['pool']])
						for (const gateway of [undefined, { value: null }, { value: { server_configured: true } }, { value: { server_configured: false } }]) {
							const s = session({ account_name, has_token_credentials, account_traffic_observed });
							const r = bound === null ? null : report({ ...plain, gateway }, {}, { account_bound: bound, accounts });
							const name = account_name ?? (r && accounts[0]) ?? null;
							const trouble = name && [
								(bound ?? has_token_credentials) ? null : 'No live gateway token binds this session.',
								account_name && account_traffic_observed === false ? "The gateway never saw this session's traffic." : null
							].find(Boolean);
							same([s, r], lines(diagnoseRows(s, r, NOW), 'account'), [
								['account', trouble ? 'warn' : 'ok', name ?? 'ambient credentials', trouble || null],
								...(r && gateway?.value?.server_configured === false ? [['gateway', 'warn', 'not configured', null]] : [])
							]);
						}
	settle();
});

// A block is as bad as its worst row and names it, the first of equals; an empty one is fine. All
// lists of up to four rows of two blocks.
it('sums up the blocks', () => {
	const order: DiagnoseStatus[] = ['ok', 'warn', 'error'];
	const pool = order.flatMap((status) => (['process', 'account'] as const).map((block) => ({ block, status })));
	const walk = (list: typeof pool) => {
		const rows: DiagnoseRow[] = list.map((r, i) => ({ ...r, label: `l${i}`, short: `s${i}` }));
		same(list, worstStatus(list.map((r) => r.status)), order.findLast((s) => list.some((r) => r.status === s)) ?? 'ok');
		same(list, diagnoseBlocks(rows), [['process', 'Process'], ['transport', 'Transport'], ['account', 'Account / limits']].map(([block, title]) => {
			const own = rows.filter((r) => r.block === block);
			const status = order.findLast((s) => own.some((r) => r.status === s)) ?? 'ok';
			const named = own.find((r) => r.status === status);
			return { block, title, status, short: !named ? '—' : status === 'ok' ? named.short : `${named.label}: ${named.short}`, rows: own };
		}));
		if (list.length < 4) for (const r of pool) walk([...list, r]);
	};
	walk([]);
	same('dots', order.map(statusDotClass), ['dot-active', 'dot-stale', 'dot-hibernated']);
	for (const [text, want] of [[undefined, ''], [' \n', ''], ['a', 'a'], [' a \n\n b', 'a\nb'], ['a\nb\nc\n', 'a\nc']] as const) same(text, trimDetail(text), want);
	for (const owner of [undefined, null, 'o'])
		for (const spawned_by of [undefined, null, 's'])
			same([owner, spawned_by], diagnoseOwnership(report(null, {}, { owner, spawned_by })), owner ? { owner, spawnedBy: spawned_by ?? '—' } : null);
	same('no report', diagnoseOwnership(null), null);
	settle();
});
