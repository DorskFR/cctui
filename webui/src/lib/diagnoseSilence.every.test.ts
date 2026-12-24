import { afterAll, expect, it } from 'vitest';
import type { SilenceReason } from '@bindings/SilenceReason';
import { fmtAge, fmtAgo, silenceMessages, silenceReasonMessage } from './diagnoseSilence';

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

// An age is cut to its largest unit, never below zero. Both sides of every unit's edge, as the
// terminal writes them.
it('writes an age', () => {
	const ages: [number, string][] = [
		[-86_400_000, '0ms'], [-1, '0ms'], [0, '0ms'], [1, '1ms'], [999, '999ms'], [1_000, '1s'], [1_999, '1s'], [59_999, '59s'],
		[60_000, '1m'], [119_999, '1m'], [3_599_999, '59m'], [3_600_000, '1h'], [7_199_999, '1h'], [172_800_000, '48h']
	];
	for (const [ms, age] of ages) {
		same(ms, fmtAge(ms), age);
		same(ms, fmtAgo(ms), `${age} ago`);
	}
	for (const f of [fmtAge, fmtAgo]) same('none', f(null), 'undated');
	settle();
});

/** Every reason with its sentence, word for word the terminal's (`silence_text`). */
const REASONS: [SilenceReason, string][] = [
	[{ kind: 'codex_stalled_rpc', count: 2, age_ms: 120_000 }, '2 JSON-RPC request(s) outstanding and no frame for 2m.'],
	[{ kind: 'codex_shared_dropped', count: 1, age_ms: 2_000 }, 'The shared app-server connection dropped 1 in-flight request(s), last 2s ago.'],
	[{ kind: 'codex_shared_no_frames' }, 'No JSON-RPC frames on the shared app-server connection: inventory, history and lifecycle traffic is not flowing.'],
	[{ kind: 'codex_no_turn' }, 'No turn is in flight, so codex has nothing to answer.'],
	[{ kind: 'codex_auth', state: 'no gateway env' }, 'Auth posture is not the gateway-bound one: no gateway env.'],
	[{ kind: 'codex_registry_mismatch', detail: 'not live' }, 'Registry and live state disagree: not live.'],
	[{ kind: 'codex_not_live' }, 'No live app-server child owns this session.'],
	[{ kind: 'opencode_sse_down' }, 'The opencode event stream is not connected: nothing a turn produces can reach cctui.'],
	[{ kind: 'opencode_sse_stalled', age_ms: 120_000 }, 'A turn is in flight but no event has arrived for 2m.'],
	[{ kind: 'opencode_sse_no_frames' }, 'HTTP calls are flowing but no event ever arrived on the stream: the `GET /event` path is the blind spot.'],
	[{ kind: 'opencode_http_errors', count: 1, age_ms: 2_000, message: 'POST: 500' }, 'The server rejected 1 call(s), last 2s ago: POST: 500'],
	[{ kind: 'opencode_awaiting_permission', count: 2 }, '2 permission prompt(s) awaiting an answer.'],
	[{ kind: 'opencode_idle' }, 'No turn is in flight, so opencode has nothing to answer.'],
	[{ kind: 'opencode_not_live' }, 'No live `opencode serve` owns this session.']
];

// Each reason has one sentence, and a harness shows its own ones in the order sent. Every pair.
it('words the reasons of each harness', () => {
	for (const [a, x] of REASONS) {
		same(a, silenceReasonMessage(a), x);
		for (const [b, y] of REASONS)
			for (const harness of ['codex', 'opencode'] as const) {
				const own = [[a, x], [b, y]] as const;
				same([a, b, harness], silenceMessages([a, b], harness), own.filter(([r]) => r.kind.split('_')[0] === harness).map(([, text]) => text));
			}
	}
	settle();
});
