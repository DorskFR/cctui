// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { getPasskey, passkeysSupported } = vi.hoisted(() => ({ getPasskey: vi.fn(), passkeysSupported: vi.fn() }));
vi.mock('@dorsk/kagi', () => ({ getPasskey, passkeysSupported }));
vi.mock('./features.svelte', () => ({ routeAvailable: () => true, hasFeature: () => true }));

import { api } from './api';
import { m } from './paraglide/messages.js';

const REFUSED = { error: 'confirm with your passkey', code: 'step_up_required' };

describe('a refusal that asks for the passkey', () => {
	let calls: string[];
	let stale: boolean;

	beforeEach(() => {
		calls = [];
		stale = true;
		passkeysSupported.mockReset().mockReturnValue(true);
		getPasskey.mockReset().mockResolvedValue({ id: 'k' });
		vi.stubGlobal('fetch', async (url: string) => {
			const path = new URL(url).pathname.replace(/^.*\/api\/v1/, '');
			calls.push(path);
			const answer = (status: number, body: unknown) => new Response(JSON.stringify(body), { status });
			if (path === '/passkeys/test/start') return answer(200, { ceremony: 'c', options: {} });
			if (path === '/passkeys/test/finish') {
				stale = false;
				return answer(200, { label: 'mine' });
			}
			return stale ? answer(403, REFUSED) : answer(200, { key: 'cctui_u_new' });
		});
	});
	afterEach(() => vi.unstubAllGlobals());

	it('runs the ceremony once and repeats the request', async () => {
		await expect(api.post('/users/u/keys', {})).resolves.toEqual({ key: 'cctui_u_new' });
		expect(calls).toEqual([
			'/users/u/keys',
			'/passkeys/test/start',
			'/passkeys/test/finish',
			'/users/u/keys'
		]);
	});

	it('does so before a passkey is removed too', async () => {
		await api.del('/passkeys/p1');
		expect(calls.filter((c) => c === '/passkeys/p1')).toHaveLength(2);
		expect(getPasskey).toHaveBeenCalledOnce();
	});

	it('and before a key gets more rights', async () => {
		await api.patch('/users/u/keys/k/acls', { scopes: ['admin'] });
		expect(calls.filter((c) => c === '/users/u/keys/k/acls')).toHaveLength(2);
	});

	it('shares one dialog between requests refused together', async () => {
		await Promise.all([api.post('/users/u/keys', {}), api.post('/enroll', {})]);
		expect(getPasskey).toHaveBeenCalledOnce();
	});

	it('says why when the dialog is closed, and sends nothing again', async () => {
		getPasskey.mockImplementation(async () => {
			await new Promise((done) => setTimeout(done, 600));
			throw new DOMException('no', 'NotAllowedError');
		});
		await expect(api.post('/users/u/keys', {})).rejects.toMatchObject({
			status: 403,
			message: 'confirm with your passkey'
		});
		expect(calls.filter((c) => c === '/users/u/keys')).toHaveLength(1);
	});

	it('points to the browser where no passkey can be asked for', async () => {
		const elsewhere = { message: m.step_up_use_browser() };
		passkeysSupported.mockReturnValue(false);
		await expect(api.post('/users/u/keys', {})).rejects.toMatchObject(elsewhere);
		expect(calls).toEqual(['/users/u/keys']);
		passkeysSupported.mockReturnValue(true);
		for (const name of ['NotAllowedError', 'NotSupportedError', 'SecurityError']) {
			getPasskey.mockRejectedValue(new DOMException('no', name));
			await expect(api.post('/users/u/keys', {}), name).rejects.toMatchObject(elsewhere);
		}
	});

	it('does not loop when the server asks again', async () => {
		vi.stubGlobal('fetch', async (url: string) => {
			calls.push(url);
			const ok = url.includes('/passkeys/');
			return new Response(JSON.stringify(ok ? { ceremony: 'c', options: {} } : REFUSED), {
				status: ok ? 200 : 403
			});
		});
		await expect(api.post('/enroll', {})).rejects.toMatchObject({ code: 'step_up_required' });
		expect(getPasskey).toHaveBeenCalledOnce();
	});
});
