// @vitest-environment happy-dom
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/environment', () => ({ browser: true }));

const get = vi.fn();
const put = vi.fn();
const del = vi.fn();
vi.mock('./api', () => ({ api: { get, put, del } }));

/** `serverDrafts.load()` runs once per module instance, and it installs itself
 *  into `drafts` on import, so both modules are re-imported together per test. */
async function fresh() {
	vi.resetModules();
	const draftsMod = await import('./drafts');
	const serverMod = await import('./serverDrafts');
	return { ...draftsMod, serverDrafts: serverMod.serverDrafts };
}

// The first import compiles the modules, which can outlast a test on a busy machine.
beforeAll(async () => void (await fresh()), 30_000);

beforeEach(() => {
	localStorage.clear();
	get.mockReset().mockResolvedValue({ drafts: [] });
	put.mockReset().mockResolvedValue(undefined);
	del.mockReset().mockResolvedValue(undefined);
	vi.useFakeTimers();
});

afterEach(() => {
	vi.useRealTimers();
});

describe('roaming writes', () => {
	it('debounces a composer draft into a single PUT of the last value', async () => {
		const { drafts, composerKey } = await fresh();
		const key = composerKey('s1');
		drafts.set(key, 'h');
		drafts.set(key, 'he');
		drafts.set(key, 'hello');
		expect(put).not.toHaveBeenCalled();

		vi.runAllTimers();

		expect(put).toHaveBeenCalledTimes(1);
		expect(put.mock.calls[0][0]).toBe(`/drafts/${encodeURIComponent(key)}`);
		expect(put.mock.calls[0][1]).toEqual({ text: 'hello' });
	});

	it('percent-encodes a spawn-slot key so its separators and slashes survive', async () => {
		const { drafts } = await fresh();
		drafts.set('cctui_spawn_draft\u001fm1\u001f/home/x', '{}');
		vi.runAllTimers();

		expect(put.mock.calls[0][0]).toBe('/drafts/cctui_spawn_draft%1Fm1%1F%2Fhome%2Fx');
	});

	it('deletes rather than storing an empty draft, and cancels a queued PUT', async () => {
		const { drafts, composerKey } = await fresh();
		const key = composerKey('s2');
		drafts.set(key, 'typed');
		drafts.set(key, '');
		vi.runAllTimers();

		expect(put).not.toHaveBeenCalled();
		expect(del).toHaveBeenCalledWith(`/drafts/${encodeURIComponent(key)}`);
	});

	it('leaves device-local UI state out of the server store', async () => {
		const { drafts, VIEW_OPTS } = await fresh();
		drafts.set(VIEW_OPTS, '{"paneWidth":300}');
		drafts.clear(VIEW_OPTS);
		vi.runAllTimers();

		expect(put).not.toHaveBeenCalled();
		expect(del).not.toHaveBeenCalled();
	});

	it('routes the per-session and prompt histories to the server too', async () => {
		const { history, promptHistory } = await fresh();
		history.push('s9', 'a reply');
		promptHistory.push('a spawn prompt');
		vi.runAllTimers();

		const paths = put.mock.calls.map((c) => c[0] as string);
		expect(paths).toContain(`/drafts/${encodeURIComponent('cctui_history_s9')}`);
		expect(paths).toContain(`/drafts/${encodeURIComponent('cctui_prompt_history')}`);
	});

	it('flushes a queued PUT with keepalive, so a reload cannot lose it', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		drafts.set(composerKey('s3'), 'unsent');
		serverDrafts.flush();

		expect(put).toHaveBeenCalledTimes(1);
		expect(put.mock.calls[0][2]).toEqual({ keepalive: true });
	});

	it('stops touching the server after a logout wipe', async () => {
		const { drafts, composerKey, clearCctuiStorage } = await fresh();
		clearCctuiStorage();
		drafts.set(composerKey('s4'), 'typed after logout');
		vi.runAllTimers();

		expect(put).not.toHaveBeenCalled();
		expect(del).not.toHaveBeenCalled();
	});
});

describe('load', () => {
	it('adopts the server copy and imports this browser once', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		const mine = composerKey('local-only');
		const theirs = composerKey('from-phone');
		drafts.set(mine, 'written here');
		put.mockClear();
		get.mockResolvedValue({
			drafts: [{ key: theirs, text: 'written there', updated_at: '2026-01-01T00:00:00Z' }]
		});

		await serverDrafts.load();
		vi.runAllTimers();

		expect(drafts.get(theirs)).toBe('written there');
		expect(put).toHaveBeenCalledTimes(1);
		expect(put.mock.calls[0][1]).toEqual({ text: 'written here' });
	});

	it('is idempotent: a second call does not refetch', async () => {
		const { serverDrafts } = await fresh();
		await serverDrafts.load();
		await serverDrafts.load();

		expect(get).toHaveBeenCalledTimes(1);
	});

	it('keeps the cached copy when the server is unreachable', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		const key = composerKey('offline');
		drafts.set(key, 'kept');
		get.mockRejectedValue(new Error('offline'));

		await serverDrafts.load();

		expect(drafts.get(key)).toBe('kept');
	});

	it('does not re-import a draft the server no longer has', async () => {
		const { PROMPT_HISTORY, serverDrafts } = await fresh();
		localStorage.setItem('cctui_drafts_imported', '1');
		localStorage.setItem(PROMPT_HISTORY, '["deleted elsewhere"]');

		await serverDrafts.load();
		vi.runAllTimers();

		expect(put).not.toHaveBeenCalled();
	});

	it('does not overwrite the local copy of a key the server also holds', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		const key = composerKey('both');
		drafts.set(key, 'local');
		put.mockClear();
		get.mockResolvedValue({
			drafts: [{ key, text: 'server', updated_at: '2026-01-01T00:00:00Z' }]
		});

		await serverDrafts.load();
		vi.runAllTimers();

		expect(drafts.get(key)).toBe('server');
		expect(put).not.toHaveBeenCalled();
	});
});

describe('text the server did not get', () => {
	const offline = () => put.mockRejectedValue(new Error('offline'));
	const older = '2026-01-01T00:00:00Z';
	const newer = '2999-01-01T00:00:00Z';
	const listed = (key: string, text: string, updated_at: string) =>
		get.mockResolvedValue({ drafts: [{ key, text, updated_at }] });

	async function typedOffline(text = 'typed on the train') {
		const page = await fresh();
		const key = page.composerKey('s1');
		offline();
		page.drafts.set(key, text);
		await vi.runAllTimersAsync();
		put.mockReset().mockResolvedValue(undefined);
		return key;
	}

	it('is kept at the next load and sent again, once', async () => {
		const key = await typedOffline();
		listed(key, 'what was there before', older);
		const { drafts, serverDrafts } = await fresh();
		await serverDrafts.load();
		await vi.runAllTimersAsync();
		expect(drafts.get(key)).toBe('typed on the train');
		expect(put.mock.calls.map((c) => c[1])).toEqual([{ text: 'typed on the train' }]);

		put.mockClear();
		listed(key, 'changed on the phone', older);
		const next = await fresh();
		await next.serverDrafts.load();
		await vi.runAllTimersAsync();
		expect(next.drafts.get(key), 'saved by now, so the server decides again').toBe('changed on the phone');
		expect(put).not.toHaveBeenCalled();
	});

	it('gives way to what another device wrote later', async () => {
		const key = await typedOffline();
		listed(key, 'written on the phone since', newer);
		const { drafts, serverDrafts } = await fresh();
		await serverDrafts.load();
		await vi.runAllTimersAsync();
		expect(drafts.get(key)).toBe('written on the phone since');
		expect(put).not.toHaveBeenCalled();
	});

	it('does not come back once it was cleared offline', async () => {
		const page = await fresh();
		const key = page.composerKey('s1');
		page.drafts.set(key, 'just sent');
		await vi.runAllTimersAsync();
		del.mockRejectedValueOnce(new Error('offline'));
		page.drafts.set(key, '');
		await vi.runAllTimersAsync();
		del.mockClear();
		listed(key, 'just sent', older);
		const { drafts, serverDrafts } = await fresh();
		await serverDrafts.load();
		await vi.runAllTimersAsync();
		expect(drafts.get(key)).toBe('');
		expect(del).toHaveBeenCalledTimes(1);
	});

	it('is sent as soon as the server is back, masked', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		const key = composerKey('s1');
		offline();
		drafts.set(key, 'login with <redacted>hunter2-xyz</redacted>');
		await vi.runAllTimersAsync();
		put.mockReset().mockResolvedValue(undefined);
		serverDrafts.retry();
		await vi.runAllTimersAsync();
		serverDrafts.retry();
		expect(put.mock.calls.map((c) => c[1])).toEqual([{ text: 'login with [REDACTED:user]' }]);
	});

	it('a text nobody changed is not sent over a newer one', async () => {
		const { drafts, composerKey } = await fresh();
		const key = composerKey('s1');
		localStorage.setItem(key, 'old copy');
		drafts.set(key, 'old copy');
		await vi.runAllTimersAsync();
		expect(put).not.toHaveBeenCalled();
	});
});

describe('refresh', () => {
	const there = (text: string) => get.mockResolvedValue({ key: 'k', text, updated_at: '2026-01-01T00:00:00Z' });

	it('leaves the draft alone, without a word, when there is no usable answer', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		const key = composerKey('s1');
		drafts.set(key, 'half a thought');
		serverDrafts.reset();
		for (const answer of [{}, null]) {
			get.mockResolvedValueOnce(answer);
			await expect(serverDrafts.refresh(key)).resolves.toBeUndefined();
		}
		get.mockRejectedValueOnce(new Error('offline'));
		await expect(serverDrafts.refresh(key)).resolves.toBeUndefined();
		expect(drafts.get(key)).toBe('half a thought');
	});

	it('adopts words the server added, into an empty field and below a text', async () => {
		const { drafts, composerKey, serverDrafts, DRAFT_ADDED } = await fresh();
		const added = vi.fn();
		window.addEventListener(DRAFT_ADDED, added);
		const key = composerKey('s1');
		there('water the plants');
		await serverDrafts.refresh(key);
		expect(drafts.get(key)).toBe('water the plants');
		there('water the plants\n\nand the lawn');
		await serverDrafts.refresh(key);
		expect(drafts.get(key)).toBe('water the plants\n\nand the lawn');
		expect(added).toHaveBeenCalledTimes(2);
		expect(put).not.toHaveBeenCalled();
		window.removeEventListener(DRAFT_ADDED, added);
	});

	it('does not bring back what was cleared or changed here and is not saved yet', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		const key = composerKey('s1');
		there('just sent');
		del.mockReturnValue(new Promise(() => {}));
		drafts.set(key, '');
		await serverDrafts.refresh(key);
		expect(drafts.get(key)).toBe('');
		drafts.set(key, 'just');
		await serverDrafts.refresh(key);
		expect(drafts.get(key)).toBe('just');
	});
});

describe('account boundary', () => {
	const listOf = (key: string, text: string) => ({
		drafts: [{ key, text, updated_at: '2026-01-01T00:00:00Z' }]
	});

	it('re-registers the remote and pulls again after logout then login', async () => {
		const { drafts, composerKey, clearCctuiStorage, serverDrafts } = await fresh();
		await serverDrafts.load();
		clearCctuiStorage();

		await serverDrafts.load();
		const key = composerKey('second-account');
		drafts.set(key, 'typed after signing back in');
		vi.runAllTimers();

		expect(get).toHaveBeenCalledTimes(2);
		expect(put).toHaveBeenCalledTimes(1);
		expect(put.mock.calls[0][0]).toBe(`/drafts/${encodeURIComponent(key)}`);
	});

	it('drops a late pull from the previous account after logout then login', async () => {
		const { drafts, composerKey, clearCctuiStorage, serverDrafts } = await fresh();
		const previous = composerKey('previous-account');
		const next = composerKey('next-account');
		let answerPrevious!: (list: unknown) => void;
		get.mockImplementationOnce(() => new Promise((resolve) => (answerPrevious = resolve)));
		const late = serverDrafts.load();

		clearCctuiStorage();
		get.mockResolvedValueOnce(listOf(next, 'next text'));
		await serverDrafts.load();
		answerPrevious(listOf(previous, 'previous text'));
		await late;
		vi.runAllTimers();

		expect(drafts.get(next)).toBe('next text');
		expect(drafts.get(previous)).toBe('');
		expect(put).not.toHaveBeenCalled();
	});

	it('cancels writes queued before sign-out', async () => {
		const { drafts, composerKey, clearCctuiStorage, serverDrafts } = await fresh();
		drafts.set(composerKey('previous-account'), 'not yet sent');
		clearCctuiStorage();

		await serverDrafts.load();
		vi.runAllTimers();

		expect(put).not.toHaveBeenCalled();
	});

	it('a sign-in that ran out sends nothing, and the newer text wins when the person is back', async () => {
		const { drafts, composerKey, suspendDrafts, serverDrafts } = await fresh();
		await serverDrafts.load();
		const key = composerKey('s1');
		drafts.set(key, 'typed just before');
		suspendDrafts();
		drafts.set(composerKey('s2'), 'typed while it closed');
		await vi.runAllTimersAsync();
		await serverDrafts.retry();
		expect(put).not.toHaveBeenCalled();

		get.mockResolvedValueOnce(listOf(key, 'older'));
		await serverDrafts.load();
		await vi.runAllTimersAsync();
		expect(drafts.get(key)).toBe('typed just before');
		expect(put.mock.calls.map(([, body]) => body.text)).toEqual(['typed just before', 'typed while it closed']);
	});

	it('pulls again after a failed pull', async () => {
		const { serverDrafts } = await fresh();
		get.mockRejectedValueOnce(new Error('offline'));
		await serverDrafts.load();
		await serverDrafts.load();

		expect(get).toHaveBeenCalledTimes(2);
	});
});

describe('redacted spans', () => {
	it('syncs the masked form while the local copy keeps the real value', async () => {
		const { drafts, composerKey } = await fresh();
		const key = composerKey('r1');
		drafts.set(key, 'login with <redacted>hunter2-xyz</redacted> please');
		vi.runAllTimers();

		expect(put).toHaveBeenCalledTimes(1);
		expect(put.mock.calls[0][1]).toEqual({ text: 'login with [REDACTED:user] please' });
		expect(JSON.stringify(put.mock.calls)).not.toContain('hunter2-xyz');
		expect(drafts.get(key)).toContain('hunter2-xyz');
	});

	it('masks the prompt inside a spawn slot and keeps the document valid', async () => {
		const { drafts, spawnSlotKey } = await fresh();
		drafts.set(
			spawnSlotKey('m1', '/repo'),
			JSON.stringify({ prompt: 'deploy <redacted>s3cr3t\nline</redacted>', name: 'n' })
		);
		vi.runAllTimers();

		const sent = put.mock.calls[0][1].text as string;
		expect(sent).not.toContain('s3cr3t');
		expect(JSON.parse(sent).prompt).toBe('deploy [REDACTED:user]');
	});

	it('masks the one-time import of a pre-existing local draft', async () => {
		const { composerKey, serverDrafts } = await fresh();
		localStorage.setItem(composerKey('old'), 'x <redacted>hunter2-xyz</redacted>');

		await serverDrafts.load();
		vi.runAllTimers();

		expect(put).toHaveBeenCalledTimes(1);
		expect(put.mock.calls[0][1]).toEqual({ text: 'x [REDACTED:user]' });
	});

	it('keeps the local real value when the server copy is its masked form', async () => {
		const { drafts, composerKey, serverDrafts } = await fresh();
		const key = composerKey('r2');
		const real = 'x <redacted>hunter2-xyz</redacted>';
		drafts.set(key, real);
		put.mockClear();
		get.mockResolvedValue({
			drafts: [{ key, text: 'x [REDACTED:user]', updated_at: '2026-01-01T00:00:00Z' }]
		});

		await serverDrafts.load();

		expect(drafts.get(key)).toBe(real);
	});

	it('stores sent-message and spawn-prompt history masked, locally and remotely', async () => {
		const { history, promptHistory } = await fresh();
		history.push('s1', 'use <REDACTED>hunter2-xyz</REDACTED>');
		promptHistory.push('spawn with <redacted>tok-123</redacted>');
		vi.runAllTimers();

		expect(history.get('s1')).toEqual(['use [REDACTED:user]']);
		expect(promptHistory.get()).toEqual(['spawn with [REDACTED:user]']);
		const sent = JSON.stringify(put.mock.calls);
		expect(sent).not.toContain('hunter2-xyz');
		expect(sent).not.toContain('tok-123');
	});
});

describe('with drafts off', () => {
	async function freshOff() {
		const mods = await fresh();
		const { setCapabilitiesForTest } = await import('./features.svelte');
		setCapabilitiesForTest({ features: [], switchable: ['drafts'] });
		return mods;
	}

	it('neither loads, writes nor deletes on the server', async () => {
		const { drafts, composerKey, serverDrafts } = await freshOff();
		await serverDrafts.load();
		const key = composerKey('s1');
		drafts.set(key, 'typed');
		vi.runAllTimers();
		drafts.set(key, '');
		vi.runAllTimers();
		expect(get).not.toHaveBeenCalled();
		expect(put).not.toHaveBeenCalled();
		expect(del).not.toHaveBeenCalled();
		expect(drafts.get(key)).toBe('');
	});

	it('keeps the local mirror', async () => {
		const { drafts, composerKey } = await freshOff();
		const key = composerKey('s1');
		drafts.set(key, 'typed');
		expect(drafts.get(key)).toBe('typed');
	});
});
