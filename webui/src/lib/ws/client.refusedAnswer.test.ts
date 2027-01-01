// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { m } from '#lib/paraglide/messages.js';
import { toasts } from '#lib/toast.svelte.ts';
import { LiveSocket } from './socket.svelte';
import { WsClient } from './client.svelte';

vi.stubGlobal('__CLIENT_VERSION__', '0.0.0-test');
vi.spyOn(LiveSocket.prototype, 'send').mockReturnValue(true);
const said = vi.spyOn(toasts, 'error').mockImplementation(() => undefined as never);

const refuse = (client: WsClient, request: string, error: string) =>
	(client as unknown as { onFrame(raw: string): void }).onFrame(
		JSON.stringify({ type: 'command_result', command_id: request, ok: false, error, session_id: 's-1' })
	);

describe('an answer the server refuses', () => {
	beforeEach(() => said.mockClear());

	it.each([
		['permission_not_pending', () => m.permission_refused_gone()],
		['permission_session_gone', () => m.permission_refused_session_gone()],
		['permission_unbound', () => m.permission_refused_old_daemon()],
		['Permission response forbidden', () => m.permission_refused_forbidden()],
		['Permission response could not be delivered', () => m.permission_refused_undelivered()],
		['something new', () => m.permission_refused_other({ error: 'something new' })]
	])('says why: %s', (error, words) => {
		const client = new WsClient();
		client.respondPermission('s-1', 'r-1', true);
		refuse(client, 'r-1', error);
		expect(said.mock.calls).toEqual([[words()]]);
	});

	it('says it once, and nothing of an answer another page gave', () => {
		const client = new WsClient();
		refuse(client, 'r-2', 'permission_not_pending');
		expect(said).not.toHaveBeenCalled();
		client.respondPermission('s-1', 'r-1', false);
		refuse(client, 'r-1', 'permission_not_pending');
		refuse(client, 'r-1', 'permission_not_pending');
		expect(said).toHaveBeenCalledTimes(1);
	});
});
