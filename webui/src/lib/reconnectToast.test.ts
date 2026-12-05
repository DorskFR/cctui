import { type Mock, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { toasts } from '@dorsk/tsumikit';
import { ReconnectToast, type ReconnectView } from './reconnectToast';

const down = (over: Partial<ReconnectView> = {}): ReconnectView => ({
	outage: 'reconnecting',
	nextRetryAt: 18_000,
	probing: false,
	...over
});
const live = () => toasts.items.filter((t) => !t.leaving);

let retry: Mock<() => void>;
let ctl: ReconnectToast;

beforeEach(() => {
	for (const t of [...toasts.items]) toasts.remove(t.id);
	retry = vi.fn<() => void>();
	ctl = new ReconnectToast(retry);
});
afterEach(() => {
	for (const t of [...toasts.items]) toasts.remove(t.id);
});

describe('ReconnectToast', () => {
	it('shows nothing while the backend is up', () => {
		ctl.sync({ outage: 'none', nextRetryAt: null, probing: false }, 10_000);
		expect(live()).toHaveLength(0);
	});

	it('raises one sticky warn status toast with the countdown as detail', () => {
		ctl.sync(down(), 10_000);
		expect(live()).toHaveLength(1);
		const [t] = live();
		expect(t).toMatchObject({
			status: true,
			tone: 'warn',
			busy: false,
			duration: 0,
			message: 'Reconnecting…',
			detail: 'next retry in 8 s'
		});
		expect(t.action?.label).toBe('Retry');
	});

	it('counts down in place on the same toast', () => {
		ctl.sync(down(), 10_000);
		const id = live()[0].id;
		ctl.sync(down(), 13_000);
		expect(live()).toHaveLength(1);
		expect(live()[0]).toMatchObject({ id, detail: 'next retry in 5 s' });
	});

	it('a probe in flight is busy with no redundant detail line', () => {
		ctl.sync(down(), 10_000);
		ctl.sync(down({ nextRetryAt: null, probing: true }), 11_000);
		expect(live()).toHaveLength(1);
		expect(live()[0].busy).toBe(true);
		expect(live()[0].detail).toBeUndefined();
	});

	it('retry runs the probe and leaves the toast up', async () => {
		ctl.sync(down(), 10_000);
		await toasts.act(live()[0].id);
		expect(retry).toHaveBeenCalledTimes(1);
		expect(live()).toHaveLength(1);
	});

	it('retry is ignored while a probe is running', async () => {
		ctl.sync(down({ nextRetryAt: null, probing: true }), 10_000);
		await toasts.act(live()[0].id);
		expect(retry).not.toHaveBeenCalled();
	});

	it('goes away on reconnect', () => {
		ctl.sync(down(), 10_000);
		ctl.sync({ outage: 'none', nextRetryAt: null, probing: false }, 11_000);
		expect(live()).toHaveLength(0);
	});

	it('goes away when the outage escalates to the full-page screen', () => {
		ctl.sync(down(), 10_000);
		ctl.sync(down({ outage: 'offline' }), 11_000);
		expect(live()).toHaveLength(0);
	});

	it('stays dismissed for the rest of the outage, and comes back on the next one', () => {
		ctl.sync(down(), 10_000);
		toasts.dismiss(live()[0].id);
		ctl.sync(down(), 11_000);
		ctl.sync(down(), 12_000);
		expect(live()).toHaveLength(0);
		ctl.sync({ outage: 'none', nextRetryAt: null, probing: false }, 13_000);
		ctl.sync(down(), 14_000);
		expect(live()).toHaveLength(1);
	});
});
