import { formatTimestamp } from '@dorsk/tsumikit';
import { expect, it } from 'vitest';
import type { SessionEndReason } from '@bindings/SessionEndReason';
import { sessionEnd, sessionEndTitle } from './sessionEnd';

/** Reason, label, tone, faded, and whether the badge says why the start failed. */
const REASONS: [SessionEndReason, string, string, boolean, boolean][] = [
	['killed', 'killed', 'neutral', false, false], ['crashed', 'crashed', 'danger', false, false],
	['oom_killed', 'out of memory', 'danger', false, false], ['daemon_lost', 'daemon lost', 'warn', false, false],
	['machine_offline', 'machine offline', 'warn', false, false], ['reaped_inactive', 'reaped', 'neutral', true, false],
	['resume_failed', 'resume failed', 'danger', false, true], ['spawn_failed', 'failed', 'danger', false, true],
	['other', 'ended', 'neutral', false, false], ['from_a_newer_server' as SessionEndReason, 'ended', 'neutral', false, false]
];
/** Detail as sent, as kept, and its first line as the badge shows it: 48 characters at most. */
const DETAILS: [string | null | undefined, string | null, string][] = [
	[undefined, null, ''], [null, null, ''], ['', null, ''], [' \n ', null, ''], [' why \n more ', 'why \n more', ': why'],
	['x'.repeat(48), 'x'.repeat(48), `: ${'x'.repeat(48)}`], ['x'.repeat(49), 'x'.repeat(49), `: ${'x'.repeat(47)}…`]
];

// A session that ended other than by completing gets a badge with its label and tone; only a failed
// start adds the first line of the detail. The tooltip holds the time and the whole detail. Every
// reason with every detail, with and without a time.
it('describes how a session ended', () => {
	let cases = 0;
	const wrong: string[] = [];
	for (const [reason, label, tone, muted, failed] of REASONS)
		for (const [end_detail, detail, line] of DETAILS)
			for (const ended_at of [undefined, null, '2026-12-02T10:00:00Z']) {
				const end = sessionEnd({ end_reason: reason, end_detail, ended_at });
				const want = { reason, label, tone, muted, detail, endedAt: ended_at ?? null, badge: failed ? label + line : label };
				const title = `Ended ${ended_at ? formatTimestamp(ended_at, 'datetime') : '—'}${detail === null ? '' : `\n${detail}`}`;
				cases += 2;
				if (JSON.stringify(end) !== JSON.stringify(want)) wrong.push(JSON.stringify([end, want]));
				else if (end && sessionEndTitle(end) !== title) wrong.push(title);
			}
	for (const end_reason of [undefined, null, 'completed'] as const) {
		cases++;
		if (sessionEnd({ end_reason, end_detail: 'x', ended_at: null }) !== null) wrong.push(`${end_reason}`);
	}
	expect(wrong.slice(0, 5)).toEqual([]);
	console.info(`akashi: {"cases": ${cases}, "complete": true}`);
});
