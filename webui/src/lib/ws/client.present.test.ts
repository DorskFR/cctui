// @vitest-environment happy-dom
import { expect, it, vi } from 'vitest';
import { WsClient } from './client.svelte';
import { LiveSocket } from './socket.svelte';

it('says once that nobody is here, and once that somebody came back', () => {
	const send = vi.spyOn(LiveSocket.prototype, 'send').mockReturnValue(true);
	const client = new WsClient();
	for (const here of [true, false, false, true, true]) client.present(here);
	expect(send.mock.calls.map(([frame]) => frame)).toEqual([
		{ type: 'present', present: false },
		{ type: 'present', present: true }
	]);
	send.mockRestore();
});
