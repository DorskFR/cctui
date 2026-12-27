import { afterAll, expect, it } from 'vitest';
import type { BriefSession } from '@bindings/BriefSession';
import type { FollowupResponse } from '@bindings/FollowupResponse';
import type { SessionListItem } from '@bindings/SessionListItem';
import {
	canDetach,
	coldRuleFor,
	followupName,
	followupPrefill,
	followupPrompt,
	followupStart,
	INLINE_BRIEF_MAX_BYTES,
	launchFollowup,
	nestsUnderParent,
	previousSessionId,
	resolveFollowupWhenCold,
	routeEnter,
	showColdOffer,
	startedById,
	takeFollowupFiles
} from './followup';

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

// A child sits under its parent unless its relation only links it: a follow-up goes back to what it
// continues, a detached one names who started it. Only a child with a session of its own, not put
// away, can be detached. Every relation, parent, state and mark.
it('knows how sessions belong together', () => {
	for (const relation of [undefined, 'subagent', 'fork', 'followup', 'detached'])
		for (const parent_id of [null, 'p'])
			for (const status of ['active', 'archived'])
				for (const mark of [{}, { subagent: true }, { subagent: false }, { agent_role: null }] as Record<string, unknown>[])
					for (const bare of [true, false]) {
						if (bare && (relation || Object.keys(mark).length)) continue;
						const s = { parent_id, status, metadata: bare ? null : { relation, ...mark } } as unknown as SessionListItem;
						const child = parent_id !== null && (relation === undefined || relation === 'subagent');
						same(s, nestsUnderParent(s), child);
						same(s, canDetach(s), child && status === 'active' && mark.subagent !== true && !('agent_role' in mark));
						same(s, previousSessionId(s), relation === 'followup' ? parent_id : null);
						same(s, startedById(s), relation === 'detached' ? parent_id : null);
					}
	settle();
});

// What Enter does on a cold cache by the setting, which an old setting stands in for only while there
// is none; a warm session is always written to. Every value, old and new.
it('routes Enter', () => {
	const settings: [unknown, unknown, string, string, boolean][] = [
		['auto', 'off', 'auto', 'launch', true], ['modal', 'off', 'modal', 'followup', true], ['offer', 'default', 'offer', 'send', true],
		['off', 'default', 'off', 'send', false], ['odd', 'off', 'auto', 'launch', true], [null, 'off', 'auto', 'launch', true],
		[undefined, 'offer', 'auto', 'launch', true], [undefined, 'default', 'modal', 'followup', true], [undefined, 'off', 'off', 'send', false],
		[undefined, undefined, 'auto', 'launch', true], [undefined, 'odd', 'auto', 'launch', true]
	];
	for (const [current, legacy, setting, route, offers] of settings) {
		const got = resolveFollowupWhenCold(current, legacy);
		same([current, legacy], got, setting);
		same([current, legacy], [routeEnter(got, true), routeEnter(got, false)], [route, 'send']);
		for (const cold of [true, false])
			for (const dismissed of [true, false]) same([setting, cold, dismissed], showColdOffer(got, cold, dismissed), offers && cold && !dismissed);
	}
	same('attachments', [followupStart(true), followupStart(false)], ['blocked', 'launch']);
	settle();
});

// Claude's hour and OpenAI's half hour may replace the session; the five minutes of the others never do,
// there the banner offers it. Every setting against eight lifetimes.
it('leaves a session with a short cache alone', () => {
	for (const setting of ['auto', 'modal', 'offer', 'off'] as const)
		for (const minutes of [0, 1, 5, 29, 30, 31, 60, 1440]) {
			const rule = coldRuleFor(setting, minutes * 60_000);
			same([setting, minutes], rule, minutes >= 30 || setting === 'off' ? setting : 'offer');
			if (minutes < 30) same([setting, minutes], routeEnter(rule, true), 'send');
		}
	settle();
});

// A name the user gave counts on: a last number of 1 to 999 after a blank goes up, any other name gets
// a 2, as on the server; no other name is carried over. Six names with eleven ends.
it('names the next one', () => {
	const ends: [string, string][] = [
		['', ' 2'], [' 1', ' 2'], [' 9', ' 10'], [' 99', ' 100'], [' 999', ' 1000'], [' 1000', ' 1000 2'], [' 0', ' 0 2'], [' 05', ' 05 2'],
		[' 0.32', ' 0.32 2'], ['7', '7 2'], ['  3', '  3 2']
	];
	for (const head of ['a', 'deploy fix', 'v1', '日本', '(a)', 'a 2 b'])
		for (const [end, want] of ends) {
			const name = head + end;
			const next = head + want;
			same(name, followupName({ name: ` ${name} `, metadata: { name_source: 'user' } } as unknown as SessionListItem), next);
			same(name, followupName({ name: null, metadata: { name_source: 'user', custom_title: name } } as unknown as SessionListItem), next);
			for (const metadata of [null, {}, { name_source: 'agent' }]) same([name, metadata], followupName({ name, metadata } as unknown as SessionListItem), '');
		}
	for (const name of [null, '', ' ']) same(name, followupName({ name, metadata: { name_source: 'user' } } as unknown as SessionListItem), '');
	same('only a number', followupName({ name: '7', metadata: { name_source: 'user' } } as unknown as SessionListItem), '7 2');
	settle();
});

const READ = 'The whole conversation is in the attached file previous-conversation.md. Read all of it before you continue: it can be longer than one Read call returns, so keep reading until the end of the file.';
const block = (attrs: string, body: string) => `<cctui-previous-conversation ${attrs}>\n${body}\n</cctui-previous-conversation>`;

// One earlier session is told in the prompt when it is at most 48 KB, else by a pointer to the file
// and its newest turns; of several each has a block, oldest first, and all are in the file. The ask
// comes last, a standard one when blank. Every form of brief at both sides of the limit.
it('tells the new session what came before', () => {
	const session = { id: 's"1', name: 'a <"b"> & c', working_dir: '/w' };
	const attrs = 'session="a &lt;&quot;b&quot;&gt; &amp; c" id="s&quot;1"';
	const fits = 'é'.repeat(INLINE_BRIEF_MAX_BYTES / 2);
	for (const [instruction, ask] of [[undefined, 'Continue from this.'], [' ', 'Continue from this.'], [' go ', 'go']])
		for (const text of ['b', fits, `${fits}x`])
			for (const tail of [undefined, 'new turns']) {
				const lone = { id: 'x', name: 'x', markdown: text, tail } as BriefSession;
				const briefs = [text, { markdown: text }, { markdown: text, sessions: null }, { markdown: text, sessions: [] }, { markdown: 'old', sessions: [lone] }];
				for (const [i, brief] of briefs.entries()) {
					const pointer = i === 4 && tail ? `${READ}\n\n${tail}` : READ;
					const long = text.length > fits.length;
					same([instruction, text.length, tail, i], followupPrompt(session, brief, instruction), {
						prompt: `${block(attrs, long ? pointer : text)}\n\n${ask}`,
						file: long ? `${block(attrs, text)}\n` : null
					});
				}
			}
	const names: [string | null, string][] = [[null, ''], ['n"', ' session="n&quot;"'], ['é'.repeat(201), ` session="${'é'.repeat(200)}"`]];
	const wrap = (blocks: string[]) => `<cctui-previous-sessions>\n${blocks.join('\n')}\n</cctui-previous-sessions>`;
	for (const count of [2, 3])
		for (const [name, shown] of names)
			for (const tail of [undefined, 't']) {
				const sessions = Array.from({ length: count }, (_, i) => ({ id: `s${i}`, name, markdown: `m${i}`, tail }) as BriefSession);
				const each = (body: (i: number) => string) => wrap(sessions.map((_, i) => block(`n="${i + 1}"${shown} id="s${i}"`, body(i))));
				const point = (i: number) => (i === count - 1 ? READ : 'In the attached file previous-conversation.md.') + (tail ? '\n\nt' : '');
				same([count, name, tail], followupPrompt(session, { markdown: 'old', sessions }, 'go'), { prompt: `${each(point)}\n\ngo`, file: `${each((i) => `m${i}`)}\n` });
			}
	same('no name', followupPrompt({ ...session, name: null }, 'b', 'go').prompt.split('\n')[0], '<cctui-previous-conversation session="/w" id="s&quot;1">');
	settle();
});

// The form opens as the earlier session ran, with only what is known; staged files are handed over
// once, and a later form without files drops them.
it('fills the form of the next one', () => {
	const files = [new File(['x'], 'a.txt')];
	for (const adapter_id of [null, 'claude-code', 'codex'])
		for (const full of [true, false])
			for (const archiveSource of [undefined, true])
				for (const staged of [undefined, [], files]) {
					const known = full ? { model: 'm', effort: 'high', account_name: 'acc', permission_mode: 'auto', labels: [{ id: 'l1' }, { id: 'l2' }] } : { labels: [] };
					const s = { id: 's', machine_id: 'mc', working_dir: '/w', adapter_id, name: 'n', metadata: { name_source: 'user' }, ...known } as unknown as SessionListItem;
					const kind = adapter_id === 'codex' ? 'codex' : 'claude';
					followupPrefill(s, 'b', { files });
					const got = followupPrefill(s, 'b', { instruction: 'go', archiveSource, files: staged });
					same([adapter_id, full, archiveSource], Object.entries(got).sort(), Object.entries({
						machine_id: 'mc', working_dir: '/w', adapter_id: adapter_id ?? 'claude-code', name: 'n 2', prompt: followupPrompt(s, 'b', 'go').prompt,
						relation: 'followup', parent_session_id: 's', ...(archiveSource ? { archive_source: '1' } : {}),
						...(full ? { [`model_${kind}`]: 'm', [`effort_${kind}`]: 'high', account: 'acc', permission_mode: 'auto', label_ids: 'l1,l2' } : {})
					}).sort());
					same('files', [takeFollowupFiles('s').length, takeFollowupFiles('s').length], [staged?.length ?? 0, 0]);
				}
	const ran = { id: 's', machine_id: 'm', working_dir: '/w', labels: [] };
	for (const [adapter_id, model, context_window, want] of [
		['claude-code', 'claude-opus-5-5', 1_000_000, 'claude-opus-5-5[1m]'], [null, 'claude-opus-5-5', 1_000_000, 'claude-opus-5-5[1m]'],
		['claude-code', 'opus[1m]', 1_000_000, 'opus[1m]'], ['claude-code', 'claude-opus-5-5', 200_000, 'claude-opus-5-5'],
		['claude-code', 'claude-opus-5-5', null, 'claude-opus-5-5'], ['claude-code', null, 1_000_000, undefined]
	] as const)
		same([adapter_id, model, context_window], followupPrefill({ ...ran, adapter_id, model, context_window } as unknown as SessionListItem, 'b').model_claude, want);
	same('codex', followupPrefill({ ...ran, adapter_id: 'codex', model: 'gpt', context_window: 1_000_000 } as unknown as SessionListItem, 'b').model_codex, 'gpt');
	for (const [reported, mode] of [['bypassPermissions', 'yolo'], ['acceptEdits', 'auto'], ['default', 'ask'], ['plan', 'ask'], ['whip', 'whip'], [null, undefined]] as const)
		same(reported, followupPrefill({ ...ran, permission_mode: reported } as unknown as SessionListItem, 'b').permission_mode, mode);
	same('chosen stricter', followupPrefill({ ...ran, permission_mode: 'yolo', mode_to_give: 'ask' } as unknown as SessionListItem, 'b').permission_mode, 'ask');
	const long = 'x'.repeat(INLINE_BRIEF_MAX_BYTES + 1);
	const s = { id: 's', machine_id: 'm', working_dir: '/w', labels: [] } as unknown as SessionListItem;
	same('file', followupPrefill(s, long).followup_file, followupPrompt(s, long).file);
	settle();
});

// One request with one key; the answer is accepted or queued, a conflict means one is under way, and
// any other failure gives the words back. Every answer.
it('asks the server for it', async () => {
	const answer = (state: string) => ({ state, error: 'why' }) as FollowupResponse;
	const conflict = Object.assign(new Error('x'), { status: 409 });
	const broken = Object.assign(new Error('x'), { status: 500 });
	const cases: [() => Promise<FollowupResponse>, object][] = [
		...['pending', 'spawning', 'registered'].map((s): [() => Promise<FollowupResponse>, object] => [async () => answer(s), { status: 'accepted', followup: answer(s) }]),
		[async () => answer('queued'), { status: 'queued', followup: answer('queued') }],
		[async () => answer('failed'), { status: 'failed', error: 'why', instruction: 'go' }],
		[() => Promise.reject(conflict), { status: 'in_progress', error: conflict }],
		[() => Promise.reject(broken), { status: 'failed', error: broken, instruction: 'go' }],
		[() => Promise.reject(null), { status: 'failed', error: null, instruction: 'go' }]
	];
	for (const [post, want] of cases) {
		const sent: unknown[] = [];
		const got = await launchFollowup('s', 'go', 'cold', (id, body) => {
			sent.push([id, body]);
			return post();
		}, 'key');
		same(want, got, want);
		same('request', sent, [['s', { instruction: 'go', reason: 'cold', archive_source: true, idempotency_key: 'key' }]]);
	}
	settle();
});
