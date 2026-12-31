import type { AgentEvent } from '@bindings/AgentEvent';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Drafts, LiveTexts, type Draft } from './liveText';

const text = (content: string, more: object = {}): AgentEvent =>
	({ type: 'text', content, ts: 1, ...more }) as unknown as AgentEvent;
const shown = (d: Drafts) => d.items.filter((i) => !i.done).map((i) => i.text);

describe('Drafts', () => {
	let d: Drafts;
	beforeEach(() => {
		d = new Drafts();
	});

	it('gathers the pieces of a block, and gives way to its finished message', () => {
		d.add('gw:a:1', 'Hel', 1);
		d.add('gw:a:1', 'lo\n\nyou', 2);
		expect(d.items).toEqual([{ id: 'gw:a:1', text: 'Hello\n\nyou', ts: 1 }]);
		expect(d.settle(text('Hello\nyou there'))).toBe(true);
		expect(d.items).toEqual([{ id: 'gw:a:1', text: 'Hello\nyou there', ts: 1, done: true }]);
		expect(d.was.get('1:Hello\nyou there')).toBe('gw:a:1');
		expect(d.add('gw:a:1', ' there', 3), 'a late piece').toBe(false);
		d.sweep();
		expect(d.items).toEqual([]);
		expect(d.add('gw:a:1', ' there', 3), 'a later one').toBe(false);
	});

	it('keeps the next block when the first is finished', () => {
		d.add('gw:a:1', 'One', 1);
		d.add('gw:a:2', 'Two', 1);
		d.settle(text('One'));
		expect(shown(d)).toEqual(['Two']);
	});

	it('replaces the oldest when the finished text was masked otherwise', () => {
		d.add('gw:a:1', 'key [redacted]', 1);
		d.add('gw:a:2', 'Two', 1);
		d.settle(text('key [redacted:3f]'));
		expect(shown(d)).toEqual(['Two']);
	});

	it.each([
		['a thought', text('Hello', { kind: 'thinking' })],
		['a user message', text('▷ User: Hello')],
		['a meta line', text('Hello', { meta: true })],
		['a tool call', { type: 'tool_call', tool: 'Bash', input: {}, ts: 1 } as unknown as AgentEvent]
	])('%s finishes nothing', (_, ev) => {
		d.add('gw:a:1', 'Hello', 1);
		expect(d.settle(ev)).toBe(false);
		expect(shown(d)).toEqual(['Hello']);
	});

	it.each([
		['turn_end', { type: 'turn_end', ts: 1 } as unknown as AgentEvent],
		['turn_duration', text('turn_duration: 3s', { kind: 'turn_annotation' })]
	])('%s leaves nothing behind', (_, ev) => {
		d.add('gw:a:1', 'Broken off', 1);
		expect(d.settle(ev)).toBe(true);
		d.sweep();
		expect(d.items).toEqual([]);
	});

	it('an answer whose turn ends first still gives way to its message', () => {
		d.add('gw:a:1', 'Hello', 1);
		d.settle({ type: 'turn_end', ts: 1 } as unknown as AgentEvent);
		expect(shown(d)).toEqual(['Hello']);
		d.settle(text('Hello'));
		expect(d.items.map((i) => i.done)).toEqual([true]);
		expect(d.was.get('1:Hello')).toBe('gw:a:1');
	});

	it('a request asked again does not say its answer twice', () => {
		d.add('gw:a:1', 'Hello wor', 1);
		d.add('gw:b:1', 'Hello', 2);
		expect(shown(d)).toEqual(['Hello']);
	});
});

describe('LiveTexts', () => {
	let watch: ReturnType<typeof vi.fn<(id: string, on: boolean) => void>>;
	let live: LiveTexts;
	let seen: Draft[][];
	const texts = () => seen.at(-1)?.map((x) => x.text);
	const view = () => live.on('s', (d) => seen.push(d));
	beforeEach(() => {
		vi.useFakeTimers();
		watch = vi.fn();
		live = new LiveTexts(watch);
		seen = [];
	});
	afterEach(() => vi.useRealTimers());

	it('watches from the first view to the last one', () => {
		const [a, b] = [view(), view()];
		a();
		vi.runAllTimers();
		expect(watch.mock.calls).toEqual([['s', true]]);
		b();
		vi.runAllTimers();
		expect(watch.mock.calls).toEqual([['s', true], ['s', false]]);
	});

	it('a view that comes right back loses nothing of the answer', () => {
		const off = view();
		live.delta('s', 'gw:a:1', 'Hel');
		off();
		view();
		expect(texts()).toEqual(['Hel']);
		live.delta('s', 'gw:a:1', 'lo');
		vi.advanceTimersByTime(5_000);
		expect(texts()).toEqual(['Hello']);
		expect(watch.mock.calls).toEqual([['s', true]]);
	});

	it('gathers pieces into one paint and settles at once', () => {
		view();
		const before = seen.length;
		for (const p of ['a', 'b', 'c']) live.delta('s', 'gw:a:1', p);
		vi.advanceTimersByTime(60);
		expect(seen.length - before).toBe(1);
		live.delta('s', 'gw:a:1', 'd');
		live.settle('s', text('abcde'));
		expect(texts()).toEqual(['abcde']);
		vi.advanceTimersByTime(1_000);
		expect(texts(), 'stands until the view has the message').toEqual(['abcde']);
		vi.advanceTimersByTime(1_500);
		expect(texts()).toEqual([]);
	});

	it('an answer broken off without a word goes away', () => {
		view();
		live.delta('s', 'gw:a:1', 'Hel');
		vi.advanceTimersByTime(29_000);
		expect(texts()).toEqual(['Hel']);
		vi.advanceTimersByTime(2_000);
		expect(texts()).toEqual([]);
	});

	it('takes no text of a session nobody views, and asks again on a new connection', () => {
		live.delta('other', 'gw:a:1', 'x');
		view();
		live.rewatch();
		expect(watch.mock.calls).toEqual([['s', true], ['s', true]]);
	});

	it('says a text once that a new connection is told again from its start', () => {
		view();
		live.delta('s', 'gw:a:1', 'The answer is for');
		vi.advanceTimersByTime(60);
		live.rewatch();
		live.delta('s', 'gw:a:1', 'The answer is forty-');
		live.delta('s', 'gw:a:1', 'two.');
		vi.advanceTimersByTime(60);
		expect(texts()).toEqual(['The answer is forty-two.']);
	});

	it('goes on where it was when the new connection is told only what is new', () => {
		view();
		live.delta('s', 'm:1', 'The answer is for');
		live.rewatch();
		live.delta('s', 'm:1', 'ty-two.');
		vi.advanceTimersByTime(60);
		expect(texts()).toEqual(['The answer is forty-two.']);
	});

	it('shows an answer again that goes on after a long silence or absence', () => {
		view();
		live.delta('s', 'gw:a:1', 'Long');
		vi.advanceTimersByTime(30_000);
		expect(texts()).toEqual([]);
		live.delta('s', 'gw:a:1', ' answer');
		vi.advanceTimersByTime(60);
		expect(texts()).toEqual(['Long answer']);
		vi.advanceTimersByTime(30_000);
		live.rewatch();
		live.delta('s', 'gw:a:1', 'Long answer, and more');
		vi.advanceTimersByTime(60);
		expect(texts()).toEqual(['Long answer, and more']);
	});
});
