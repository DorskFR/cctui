// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import { ws } from '#lib/ws.svelte.ts';
import { ConversationStream } from './stream.svelte';

const SID = 'unsent-sid';
const KEY = `cctui_unsent_${SID}`;

const line = (turn_id: string) =>
	({ type: 'text', content: '▷ User: ship it', meta: false, ts: 50, seq: 7, turn_id }) as unknown as AgentEvent;

async function reopened(history: AgentEvent[]) {
	const stream = new ConversationStream({
		id: () => SID,
		archived: () => false,
		historyData: () => history,
		pin: () => {},
		invalidateConversation: () => {},
		invalidateSessions: () => {},
		mergeIntoCache: () => {}
	});
	await Promise.all([stream.restoreUnsent(history), stream.restoreUnsent(history)]);
	return { live: stream.live, failed: ws.deliverySnapshot(SID).failed };
}

beforeEach(() =>
	localStorage.setItem(KEY, JSON.stringify([{ ts: 5, text: 'ship it', turnId: 'turn-1', page: 'gone' }]))
);
afterEach(() => ws.clearDelivery(SID));

describe('a message an earlier page could not deliver', () => {
	it('is shown last, once, as not delivered', async () => {
		const { live, failed } = await reopened([line('another')]);
		expect(live).toMatchObject([{ type: 'reply', content: 'ship it', turn_id: 'turn-1', seq: 8 }]);
		expect([...failed.keys()]).toEqual([live[0].ts]);
	});

	it('is dropped when the history shows that it did arrive', async () => {
		const { live, failed } = await reopened([line('turn-1')]);
		expect(live).toEqual([]);
		expect(failed.size).toBe(0);
		expect(localStorage.getItem(KEY)).toBeNull();
	});
});
