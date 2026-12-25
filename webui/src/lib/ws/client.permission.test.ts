// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from 'vitest';
import { WsClient } from './client.svelte';
import type { PermReq } from './frames';
import { LiveSocket } from './socket.svelte';

afterEach(() => vi.restoreAllMocks());

function open() {
	const client = new WsClient();
	const frame = {
		type: 'permission_request',
		session_id: 's-1',
		request_id: 'r-1',
		tool_name: 'Bash',
		description: 'run',
		input_preview: 'ls'
	};
	(client as unknown as { onFrame(raw: string): void }).onFrame(JSON.stringify(frame));
	let perms: PermReq[] = [];
	client.onPerms('s-1', (list) => (perms = list));
	return { client, waiting: () => perms.map((p) => p.request_id) };
}

it('keeps a prompt whose answer could not be sent', () => {
	const { client, waiting } = open();
	expect(waiting()).toEqual(['r-1']);
	expect(client.respondPermission('s-1', 'r-1', true)).toBe(false);
	expect(waiting()).toEqual(['r-1']);
});

it('takes the prompt away once the answer went out', () => {
	const { client, waiting } = open();
	const send = vi.spyOn(LiveSocket.prototype, 'send').mockReturnValue(true);
	expect(client.respondPermission('s-1', 'r-1', true)).toBe(true);
	expect(send).toHaveBeenCalledOnce();
	expect(waiting()).toEqual([]);
});
