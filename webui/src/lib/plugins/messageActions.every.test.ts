import { afterAll, expect, it, vi } from 'vitest';
import { AutoOpenOnce, autoOpenKey, collectMessageActions, type ActionSource } from './messageActions';
import type { PluginActionButton } from './types';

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

// Each plugin with a pane adds the well-formed actions it returns, in order, with its own icon where
// the action has none and only text parameters; one that throws or returns no list adds nothing and
// stops no other. Every pair of plugins over ten answers, with and without a pane.
it('collects the actions of the plugins', () => {
	const act = { label: 'L', open: 'sessionPane' };
	const button = (over: object = {}) => ({ pluginId: '', label: 'L', icon: 'grid', params: {}, autoOpen: false, ...over });
	const answers: [unknown, object[]][] = [
		[[act], [button()]], [[{ ...act, icon: 'eye', autoOpen: true }, act], [button({ icon: 'eye', autoOpen: true }), button()]],
		[[{ ...act, params: { a: '1', b: 2, c: null }, autoOpen: 'yes', icon: 7 }], [button({ params: { a: '1' } })]], [[{ ...act, params: 'x' }], [button()]],
		[[null, 'x', { label: 'L' }, { ...act, open: 'page' }, { ...act, label: 7 }], []], [[], []], [null, []], [{ 0: act, length: 1 }, []],
		['throws', []], ['no function', []]
	];
	const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
	const source = (id: string, icon: string | null, answer: unknown, pane: boolean) => ({
		info: { id, icon },
		module: {
			sessionPane: pane ? () => {} : undefined,
			messageActions: answer === 'no function' ? undefined : () => {
				if (answer === 'throws') throw new Error('boom');
				return answer;
			}
		}
	}) as unknown as ActionSource;
	for (const [x, first] of answers)
		for (const [y, second] of answers)
			for (const pane of [true, false]) {
				const sources = [source('a', null, x, pane), source('b', 'upload', y, true)];
				const want = [
					...(pane ? first : []).map((b) => ({ ...b, pluginId: 'a' })),
					...second.map((b) => ({ ...b, pluginId: 'b', icon: 'icon' in b && b.icon === 'eye' ? 'eye' : 'upload' }))
				];
				for (const [role, text] of [['assistant', 't'], ['assistant', ''], ['user', 't']])
					same([x, y, pane, role, text], collectMessageActions(sources, { role, text } as Parameters<typeof collectMessageActions>[1]), role === 'assistant' && text ? want : []);
			}
	warn.mockRestore();
	settle();
});

// An action opens by itself once for each session, plugin and set of parameters, whatever their
// order. Every history of three messages of up to two actions, in two sessions.
it('opens by itself once', () => {
	const action = (pluginId: string, params: Record<string, string>, autoOpen = true) => ({ pluginId, params, autoOpen }) as PluginActionButton;
	const kinds: [PluginActionButton, string | null][] = [
		[action('p', { a: '1', b: '2' }), 'x'], [action('p', { b: '2', a: '1' }), 'x'], [action('p', { a: '1' }), 'y'], [action('q', { a: '1' }), 'z'], [action('r', {}, false), null]
	];
	const messages = [[], ...kinds.map((k) => [k]), ...kinds.flatMap((a) => kinds.map((b) => [a, b]))];
	for (const one of messages)
		for (const two of messages)
			for (const [s, t] of [['s', 's'], ['s', 't']]) {
				const once = new AutoOpenOnce();
				const seen = new Set<string>();
				for (const [session, list] of [[s, one], [t, two], [s, one]] as const) {
					const next = list.find(([, id]) => id && !seen.has(session + id));
					if (next) seen.add(session + next[1]);
					cases++;
					if (once.take(session, list.map(([a]) => a)) !== (next?.[0] ?? null)) same([session, list], 'another action', next ?? null);
				}
			}
	same('keys', new Set([autoOpenKey('s', 'p', { a: '1' }), autoOpenKey('s', 'p1', { a: '' }), autoOpenKey('sp', '', { a: '1' }), autoOpenKey('s', 'p', { a1: '' })]).size, 4);
	settle();
});
