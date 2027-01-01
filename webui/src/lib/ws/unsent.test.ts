// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const SID = 's1';
const stored = () => JSON.parse(localStorage.getItem(`cctui_unsent_${SID}`) ?? '[]') as { text: string }[];

type Result = Promise<{ ok: boolean; error?: string; timedOut?: boolean }>;
/** A page: its own modules, the browser's storage. */
async function page(open: boolean, result: Result | (() => Result) = new Promise(() => {})) {
	vi.resetModules();
	const { DeliveryTracker } = await import('./delivery');
	const { unsent } = await import('./unsent');
	const frames: { cid?: string; text: string; turnId?: string; promptId?: string; typed?: boolean }[] = [];
	const link = { open };
	const tracker = new DeliveryTracker({
		sendMessage: (_id, text, cid, _picks, turnId, _dictated, _followup, promptId, typed) => {
			if (link.open) frames.push({ cid, text, turnId, promptId, typed });
			return link.open;
		},
		connect: () => {},
		forceReconnect: () => {},
		awaitCommand: () => (typeof result === 'function' ? result() : result) as never
	});
	return { tracker, unsent, frames, link };
}

beforeEach(() => {
	vi.useFakeTimers();
	localStorage.clear();
});
afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

describe('an option picked without a connection', () => {
	it('goes out later with the id of its question, for the daemon to compare', async () => {
		const { tracker, frames, link } = await page(false);
		tracker.trackedSend(SID, 'Yes', 1, [[0]], 'turn-1', undefined, undefined, 'question-1');
		expect(tracker.deliverySnapshot(SID).failed.size).toBe(0);
		link.open = true;
		tracker.redispatchParked();
		expect(frames).toMatchObject([{ text: 'Yes', promptId: 'question-1' }]);
	});

	it('is dropped, and says so, when its question has no id', async () => {
		const { tracker, frames, link } = await page(false);
		expect(tracker.trackedSend(SID, 'Yes', 1, [[0]], 'turn-1')).toBe(false);
		link.open = true;
		tracker.redispatchParked();
		tracker.retryNow(SID, 1);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(frames, 'another question may be open by now').toEqual([]);
		expect(tracker.deliverySnapshot(SID).failed.get(1)).toContain('answer it again');
	});

	it('is not sent a second time when nobody answered the first', async () => {
		const { tracker, frames } = await page(true);
		tracker.trackedSend(SID, 'Yes', 1, [[0]], 'turn-1');
		await vi.advanceTimersByTimeAsync(60_000);
		expect(frames).toHaveLength(1);
		expect(tracker.deliverySnapshot(SID).failed.has(1)).toBe(true);
	});

	it('is red at once when the daemon says the question was answered', async () => {
		const why = 'this question was answered already';
		const { tracker, frames } = await page(true, Promise.resolve({ ok: false, error: why }));
		tracker.trackedSend(SID, 'Yes', 1, [[0]], 'turn-1', undefined, undefined, 'question-1');
		tracker.resolveAck({ client_msg_id: frames[0].cid as string, ok: true, command_id: 'c' } as never);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(frames).toHaveLength(1);
		expect(tracker.deliverySnapshot(SID).failed.get(1)).toBe(why);
	});
});

describe('a message the machine never answered', () => {
	const NEVER = { ok: false, timedOut: true };
	it('is not shown as sent, and is red when it is refused after all', async () => {
		const answers = [Promise.resolve(NEVER), Promise.resolve({ ok: false, error: 'gone' })];
		const { tracker, frames } = await page(true, () => answers.shift() ?? new Promise(() => {}));
		tracker.trackedSend(SID, 'ship it', 5, undefined, 'turn-1');
		tracker.resolveAck({ client_msg_id: frames[0].cid as string, ok: true, command_id: 'c' } as never);
		await vi.advanceTimersByTimeAsync(0);
		expect(tracker.deliverySnapshot(SID).retrying.has(5)).toBe(true);
	});

	it('is handed over until the transcript shows it', async () => {
		const answers = [Promise.resolve(NEVER)];
		const { tracker, frames } = await page(true, () => answers.shift() ?? new Promise(() => {}));
		tracker.trackedSend(SID, 'ship it', 5, undefined, 'turn-1');
		tracker.resolveAck({ client_msg_id: frames[0].cid as string, ok: true, command_id: 'c' } as never);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(tracker.deliverySnapshot(SID).handed?.has(5)).toBe(true);
		tracker.arrived(SID, [null, 'another']);
		expect(tracker.deliverySnapshot(SID).pending.has(5)).toBe(true);
		tracker.arrived(SID, ['turn-1']);
		expect(tracker.deliverySnapshot(SID).pending.size).toBe(0);
		expect(frames).toHaveLength(1);
	});

	it('goes out as a new one when the daemon restarted in the middle of it', async () => {
		const why = 'the daemon restarted while it was delivering this message';
		const { tracker, frames } = await page(true, Promise.resolve({ ok: false, error: why }));
		tracker.trackedSend(SID, 'ship it', 5, undefined, 'turn-1');
		tracker.resolveAck({ client_msg_id: frames[0].cid as string, ok: true, command_id: 'c' } as never);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(frames).toHaveLength(1);
		expect(tracker.deliverySnapshot(SID).failed.get(5)).toBe(why);
		tracker.retryNow(SID, 5);
		expect(frames[1].turnId).not.toBe('turn-1');
	});
});

describe('a message the connection never took', () => {
	it('is there on the next page, red, and goes out once under its old turn id', async () => {
		const before = await page(false);
		before.tracker.trackedSend(SID, 'ship it', 5, undefined, 'turn-1', undefined, undefined, undefined, true);

		const after = await page(true);
		const [left] = await after.unsent.orphans(SID);
		expect(left).toMatchObject({ ts: 5, text: 'ship it', turnId: 'turn-1' });
		expect(after.unsent.forget(SID, left.ts)).toBe(true);
		expect(after.unsent.forget(SID, left.ts), 'a second pane does not take it again').toBe(false);
		after.tracker.restoreSend(SID, 9, left);
		expect(after.tracker.deliverySnapshot(SID).failed.has(9)).toBe(true);
		expect(after.frames).toEqual([]);

		after.tracker.retryNow(SID, 9);
		expect(after.frames).toMatchObject([{ text: 'ship it', turnId: 'turn-1', typed: true }]);
		expect(stored()).toHaveLength(1);
		after.tracker.resolveAck({ client_msg_id: after.frames[0].cid as string, ok: true, command_id: 'c' } as never);
		expect(stored(), 'the server has it').toEqual([]);
	});

	it('is forgotten when it is edited or its session archived', async () => {
		const { tracker } = await page(false);
		tracker.trackedSend(SID, 'one', 1);
		tracker.trackedSend(SID, 'two', 2);
		tracker.cancelSend(SID, 1);
		expect(stored().map((u) => u.text)).toEqual(['two']);
		tracker.clearDelivery(SID);
		expect(stored()).toEqual([]);
	});

	it('leaves a picked option to its question, which comes back by itself', async () => {
		const { tracker } = await page(false);
		tracker.trackedSend(SID, 'Yes', 1, [[0]], 'turn-1');
		expect(stored()).toEqual([]);
	});

	it('stays with a tab that is still open', async () => {
		const held: string[] = [];
		vi.stubGlobal('navigator', {
			locks: {
				request: (name: string) => {
					held.push(name);
					return new Promise(() => {});
				},
				query: async () => ({ held: held.map((name) => ({ name })) })
			}
		});
		const first = await page(false);
		first.tracker.trackedSend(SID, 'ship it', 5);
		const second = await page(false);
		expect(await second.unsent.orphans(SID)).toEqual([]);
		held.length = 0;
		expect(await second.unsent.orphans(SID)).toHaveLength(1);
	});

	it('is not written back, or sent for the next person, after a sign-out', async () => {
		let refuse = (_: { ok: boolean; error?: string }) => {};
		const { tracker, frames } = await page(true, new Promise((r) => (refuse = r)));
		tracker.trackedSend(SID, 'key <redacted>hunter2</redacted>', 1);
		tracker.resolveAck({ client_msg_id: frames[0].cid as string, ok: true, command_id: 'c' } as never);
		tracker.trackedSend('s2', 'another one', 2);

		localStorage.clear();
		tracker.forgetAll();
		refuse({ ok: false, error: 'the agent is gone' });
		await vi.advanceTimersByTimeAsync(120_000);
		tracker.redispatchParked();

		expect(localStorage.length).toBe(0);
		expect(frames).toHaveLength(2);
		expect(tracker.deliverySnapshot('s2').pending.size).toBe(0);
	});

	it('waits while nobody is signed in, and goes out under its turn id for the same person', async () => {
		const { tracker, frames } = await page(true);
		tracker.trackedSend(SID, 'ship it', 5, undefined, 'turn-1');
		tracker.hold();
		await vi.advanceTimersByTimeAsync(600_000);
		tracker.redispatchParked();
		expect(frames).toHaveLength(1);
		expect(stored()).toHaveLength(1);

		tracker.resume();
		tracker.redispatchParked();
		expect(frames.map((f) => f.turnId)).toEqual(['turn-1', 'turn-1']);
	});
});
