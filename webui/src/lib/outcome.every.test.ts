import { afterAll, expect, it } from 'vitest';
import type { OutcomeSource } from '@bindings/OutcomeSource';
import type { OutcomeStatus } from '@bindings/OutcomeStatus';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { SessionOutcome } from '@bindings/SessionOutcome';
import {
	bodyInLastReply,
	freshResults,
	outcomeAtTail,
	outcomeBucket,
	outcomeHeadline,
	outcomeTone
} from './outcome';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect({ count: found.length, first: found.slice(0, 10) }).toEqual({ count: 0, first: [] });
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

/** Every way to put up to `most` of `parts` in a row. */
function rows<T>(parts: readonly T[], most: number): T[][] {
	let last: T[][] = [[]];
	const all: T[][] = [[]];
	for (let n = 0; n < most; n++) {
		last = last.flatMap((row) => parts.map((part) => [...row, part]));
		all.push(...last);
	}
	return all;
}

// The Rust test `api/outcome/every_case.rs` holds the same two lists: each status, with its mark,
// tone and bucket here, and each source with whether the outcome was declared.
const STATUSES: [OutcomeStatus, string, string, string][] = [
	['result', '✓', 'neutral', 'done'],
	['needs_input', '✋', 'warn', 'blocked'],
	['failed', '✗', 'danger', 'blocked'],
	['ended_without_outcome', '⚠', 'neutral', 'done']
];
const SOURCES: [OutcomeSource, boolean][] = [
	['tool', true],
	['result_file', true],
	['text', true],
	['inferred', false]
];

const outcome = (id: string, status: OutcomeStatus, source: OutcomeSource = 'tool', headline = 'x') =>
	({ id, session_id: 's', status, headline, source, created_at: '2026-11-16T10:00:00Z' }) as SessionOutcome;
const session = (bucket: string | null, latest?: SessionOutcome | null) =>
	({ id: 's', bucket, latest_outcome: latest }) as SessionListItem;

// A declared outcome shows its headline word for word behind its mark, a guessed one none; only an
// idle session is filed by its outcome. Every status with every source, headline and bucket.
it('shows and files an outcome', () => {
	for (const [status, mark, tone, bucket] of STATUSES) {
		same(status, outcomeTone(status), tone);
		for (const [source, declared] of SOURCES) {
			for (const headline of ['one', 'who, é?', '日本 🎉', '**bold** src/*', '$&']) {
				const o = outcome('o', status, source, headline);
				same([status, source], outcomeHeadline(o), declared ? `${mark} ${headline}` : null);
			}
			const o = outcome('o', status, source);
			same([status, source], outcomeBucket(session('done', o)), bucket);
			for (const live of ['working', 'blocked']) same([status, live], outcomeBucket(session(live, o)), live);
			same([status, 'none'], outcomeBucket(session(null, o)), 'working');
		}
	}
	for (const none of [null, undefined]) {
		same('none', outcomeHeadline(none), null);
		same('none', outcomeBucket(session('done', none)), 'done');
	}
	settle();
});

// Each result is told once, in order, whichever polls bring it; nothing else is told. Every row of
// up to five outcomes out of five, cut into two polls at every place.
it('tells each result once', () => {
	const kinds = [
		outcome('a', 'result'),
		outcome('b', 'result', 'inferred'),
		outcome('c', 'failed'),
		outcome('d', 'needs_input'),
		null
	];
	for (const row of rows(kinds, 5)) {
		const ids = row.map((o) => (o?.status === 'result' ? o.id : ''));
		const want = ids.filter((id, i) => id && ids.indexOf(id) === i);
		for (let cut = 0; cut <= row.length; cut += 2) {
			const seen = new Set<string>();
			const polls = [row.slice(0, cut), row.slice(cut)];
			const told = polls.flatMap((poll) => freshResults(seen, poll.map((o) => session('done', o))));
			same([row.map((o) => o?.id), cut], told.map((s) => s.latest_outcome?.id), want);
		}
	}
	settle();
});

// The body counts as shown only when its words stand in the reply, whole and in a row; layout and
// letter case don't matter. Every body of one or two words and reply of up to three out of five, in
// three layouts.
it('finds a body in a reply by whole words', () => {
	const words = ['PR', '1', '12', 'ok', 'tokené'];
	for (const body of rows(words, 2).filter((row) => row.length)) {
		for (const reply of rows(words, 3).filter((row) => row.length)) {
			const want = reply.some((_, i) => body.every((word, n) => reply[i + n] === word));
			for (const between of [' ', '\n- ', '** **']) {
				const text = `**${reply.join(between).toUpperCase()}**.`;
				same([body, text], bodyInLastReply(`> ${body.join('\n\n')}`, [{ role: 'assistant', text }]), want);
			}
		}
	}
	settle();
});

// A number is one word with its dots and commas; a sentence ends at its own full stop, also where the
// script puts no space behind it.
it('knows where a word ends', () => {
	for (const [body, text, want] of [
		['1.2', 'Released 1.2.3.', false], ['Costs 5', 'It costs 5.50 now', false], ['2.0', 'v12.0', false], ['0', '1,0', false],
		['Released 1.2', 'Released 1.2. All pass.', true], ['Costs 5', 'It costs 5, not more', true], ['1.2.', 'Released 1.2.', true],
		['テスト完了。', 'テスト完了。次へ進みます。', true], ['完了', '未完了です', false]
	] as const)
		same([body, text], bodyInLastReply(body, [{ role: 'assistant', text }]), want);
	settle();
});

// Only the newest reply with words in it is looked at. Every row of up to four lines out of six.
it('looks at the newest reply only', () => {
	const body = 'All pass.\n- 日本';
	const lines = [
		{ role: 'assistant', text: `Done. ${body}` },
		{ role: 'assistant', text: 'something else' },
		{ role: 'assistant', text: ' \n' },
		{ role: 'assistant' },
		{ role: 'user', text: body },
		{ role: 'tool', text: body }
	];
	for (const row of rows([0, 1, 2, 3, 4, 5], 4)) {
		const at = row.map((i) => lines[i]);
		same(row, bodyInLastReply(body, at), row.filter((i) => i < 2).at(-1) === 0);
	}
	for (const none of [null, undefined, '', ' \n']) same(none, bodyInLastReply(none, lines), false);
	settle();
});

// The outcome closes the transcript unless the newest prompt came after it. Every row of up to four
// lines out of five.
it('closes a transcript until the next prompt', () => {
	const o = { created_at: '2026-11-16T10:00:00Z' };
	const at = Date.parse(o.created_at);
	const lines = [
		{ role: 'user', ts: at - 1 },
		{ role: 'user', ts: at },
		{ role: 'user', ts: at + 1 },
		{ role: 'assistant', ts: at + 1 },
		{ role: 'tool', ts: at - 1 }
	];
	for (const row of rows([0, 1, 2, 3, 4], 4)) {
		const shown = row.map((i) => lines[i]);
		same(row, outcomeAtTail(o, shown), row.filter((i) => i < 3).at(-1) !== 2);
		for (const none of [null, undefined, { created_at: '' }, { created_at: 'never' }]) same(none, outcomeAtTail(none, shown), false);
	}
	settle();
});
