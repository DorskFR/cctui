import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ServerEvent } from '@bindings/ServerEvent';
import { LivePrompts, REPLAY_TIMEOUT_MS } from './prompts';

const SID = 's1';
const perm = (request_id: string): ServerEvent => ({
	type: 'permission_request',
	session_id: SID,
	request_id,
	tool_name: 'Bash',
	description: 'run',
	input_preview: 'ls',
	options: []
});
const replayed: ServerEvent = { type: 'prompts_replayed', session_id: SID };

function setup() {
	const host = { emitListPatch: vi.fn(), markListDirty: vi.fn() };
	const prompts = new LivePrompts(host);
	const emitted: string[][] = [];
	prompts.onPerms(SID, (l) => emitted.push(l.map((p) => p.request_id)));
	emitted.length = 0;
	return { prompts, host, emitted };
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe('LivePrompts replay', () => {
	it('emits nothing when the replay matches what is held', () => {
		const { prompts, host, emitted } = setup();
		prompts.handleFrame(perm('a'));
		emitted.length = 0;
		host.markListDirty.mockClear();
		prompts.beginReplay(SID);
		prompts.handleFrame(perm('a'));
		prompts.handleFrame(replayed);
		expect(emitted).toEqual([]);
		expect(host.markListDirty).not.toHaveBeenCalled();
	});

	it('a resolution during the replay applies at once and keeps it out of the swap', () => {
		const { prompts, emitted } = setup();
		prompts.handleFrame(perm('a'));
		prompts.handleFrame(perm('b'));
		emitted.length = 0;
		prompts.beginReplay(SID);
		prompts.handleFrame(perm('a'));
		prompts.handleFrame(perm('b'));
		prompts.handleFrame({ type: 'permission_resolved', session_id: SID, request_id: 'a' } as ServerEvent);
		expect(emitted).toEqual([['b']]);
		prompts.handleFrame(replayed);
		expect(emitted).toEqual([['b']]);
		expect(prompts.pendingCount(SID)).toBe(1);
	});

	it('leaves other sessions live while one replays', () => {
		const { prompts } = setup();
		prompts.beginReplay(SID);
		prompts.handleFrame({ ...perm('x'), session_id: 's2' } as ServerEvent);
		expect(prompts.pendingCount('s2')).toBe(1);
		expect(prompts.pendingCount(SID)).toBe(0);
	});

	it('a cancelled replay never swaps', () => {
		const { prompts } = setup();
		prompts.handleFrame(perm('a'));
		prompts.beginReplay(SID);
		prompts.cancelReplay(SID);
		vi.advanceTimersByTime(REPLAY_TIMEOUT_MS);
		prompts.handleFrame(replayed);
		expect(prompts.pendingCount(SID)).toBe(1);
	});
});
describe('LivePrompts connect sync', () => {
	const synced: ServerEvent = { type: 'prompts_synced' };
	const permFor = (sid: string, id: string) => ({ ...perm(id), session_id: sid }) as ServerEvent;

	it('swaps every held session for the snapshot', () => {
		const { prompts } = setup();
		prompts.handleFrame(permFor('s2', 'stale'));
		prompts.handleFrame({ type: 'plan_request', session_id: 's3', plan: 'P' });
		prompts.beginSync();
		prompts.handleFrame(permFor('s4', 'fresh'));
		expect(prompts.pendingCount('s2')).toBe(1);
		expect(prompts.pendingCount('s4')).toBe(0);
		prompts.handleFrame(synced);
		expect(prompts.pendingCount('s2')).toBe(0);
		expect(prompts.pendingCount('s4')).toBe(1);
		let plan: unknown = 'unset';
		prompts.onPlan('s3', (p) => (plan = p));
		expect(plan).toBeNull();
	});

	it('leaves a session in its own replay to that replay', () => {
		const { prompts } = setup();
		prompts.handleFrame(perm('a'));
		prompts.beginSync();
		prompts.beginReplay(SID);
		prompts.handleFrame(synced);
		expect(prompts.pendingCount(SID)).toBe(1);
	});

	it('passes frames that are not prompts straight through', () => {
		const { prompts } = setup();
		prompts.beginSync();
		const actions: ServerEvent = { type: 'user_actions', session_id: 's2', actions: [] };
		expect(prompts.handleFrame(actions)).toBe(true);
		expect(prompts.handleFrame({ type: 'heartbeat' })).toBe(false);
	});

	it('only adds what it staged when prompts_synced never comes', () => {
		const { prompts } = setup();
		prompts.handleFrame(permFor('s2', 'old'));
		prompts.beginSync();
		prompts.handleFrame(permFor('s2', 'new'));
		vi.advanceTimersByTime(REPLAY_TIMEOUT_MS);
		expect(prompts.pendingCount('s2')).toBe(2);
		prompts.handleFrame(synced);
		expect(prompts.pendingCount('s2')).toBe(2);
	});
});

