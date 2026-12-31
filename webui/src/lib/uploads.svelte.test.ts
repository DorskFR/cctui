// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';

const PART = 5 * 1024 * 1024;
const apiFetch = vi.fn();
vi.mock('./api', async (original) => ({
	...(await original<typeof import('./api')>()),
	apiFetch: (url: string, init: RequestInit) => apiFetch(url, init),
	throwApiError: async (res: Response) => {
		throw new ApiError(res.status, `status ${res.status}`);
	}
}));

/** What the server has: uploads by id, and how often each part came. */
interface Kept {
	size: number;
	parts: Map<number, number>;
	hash: string | null;
}
let server: Map<string, Kept>;
let sent: string[];
/** Answers instead of the server while it returns something. */
let broken: (method: string, path: string) => Response | Error | undefined;

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

function answer(url: string, init: RequestInit): Response {
	const path = url.slice(url.indexOf('/uploads'));
	const method = init.method ?? 'GET';
	sent.push(`${method} ${path}`);
	const failed = broken(method, path);
	if (failed instanceof Error) throw failed;
	if (failed) return failed;
	const [, , id, what, n] = path.split('/');
	if (method === 'POST' && !id) {
		const { name, size } = JSON.parse(init.body as string);
		const made = `u${server.size + 1}`;
		server.set(made, { size, parts: new Map(), hash: null });
		return json({ id: made, name, size, part_bytes: PART, received: [], hash: null }, 201);
	}
	const upload = server.get(id);
	if (!upload) return json({}, 404);
	if (method === 'DELETE') {
		server.delete(id);
		return new Response(null, { status: 204 });
	}
	if (what === 'parts') {
		upload.parts.set(Number(n), (init.body as Blob).size);
		return new Response(null, { status: 204 });
	}
	if (what === 'finish') {
		const bytes = [...upload.parts.values()].reduce((a, b) => a + b, 0);
		if (bytes !== upload.size) return json({}, 409);
		upload.hash = `hash of ${id}`;
		return json({ name: 'film.mp4', hash: upload.hash });
	}
	const received = [...upload.parts.keys()];
	return json({ id, name: 'film.mp4', size: upload.size, part_bytes: PART, received, hash: upload.hash });
}

/** The module as a page that was just opened has it. */
async function page() {
	vi.resetModules();
	return import('./uploads.svelte');
}

const film = (mb = 12) =>
	new File([new Uint8Array(mb * 1024 * 1024)], 'film.mp4', { lastModified: 1, type: 'video/mp4' });
const parts = () => sent.filter((s) => s.startsWith('PUT')).map((s) => Number(s.split('/').pop()));

beforeEach(() => {
	localStorage.clear();
	server = new Map();
	sent = [];
	broken = () => undefined;
	apiFetch.mockReset();
	apiFetch.mockImplementation(async (url: string, init: RequestInit) => answer(url, init));
});

describe('uploads', () => {
	it('sends a large file in parts and names it, a small one rides along', async () => {
		const { withFiles, uploads } = await page();
		const small = new File(['hi'], 'note.txt');
		const large = film();
		const form = await withFiles([small, large], async (f) => f);
		expect(parts().sort()).toEqual([1, 2, 3]);
		expect((form.get('files') as File).name).toBe('note.txt');
		expect(JSON.parse(form.get('uploaded') as string)).toEqual({ name: 'film.mp4', hash: 'hash of u1' });
		expect(uploads.progress(large)).toBeUndefined();
	});

	it('counts what the server has taken', async () => {
		const { uploads } = await page();
		const large = film(10);
		let release = () => {};
		const held = new Promise<void>((r) => (release = r));
		apiFetch.mockImplementation(async (url: string, init: RequestInit) => {
			if (url.endsWith('/parts/2')) await held;
			return answer(url, init);
		});
		uploads.begin([large]);
		await vi.waitFor(() => expect(uploads.progress(large)).toEqual({ state: 'uploading', value: 0.5 }));
		release();
		await vi.waitFor(() => expect(uploads.progress(large)).toBeUndefined());
	});

	it('sends a part again that broke, and no other', async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true, advanceTimeDelta: 200 });
		try {
			const { withFiles } = await page();
			let failures = 2;
			broken = (method, path) =>
				method === 'PUT' && path.endsWith('/2') && failures-- > 0 ? new TypeError('reset') : undefined;
			await withFiles([film()], async (f) => f);
			expect(parts().sort()).toEqual([1, 2, 2, 2, 3]);
		} finally {
			vi.useRealTimers();
		}
	});

	it('goes on after a reload with the parts that are missing', async () => {
		const first = await page();
		broken = (method, path) => (method === 'PUT' && path.endsWith('/3') ? json({}, 403) : undefined);
		await expect(first.withFiles([film()], async (f) => f)).rejects.toThrow('403');
		expect(first.uploads.progress(film())?.state).toBe('failed');
		sent = [];
		broken = () => undefined;
		const second = await page();
		await second.withFiles([film()], async (f) => f);
		expect(sent).toEqual(['GET /uploads/u1', 'PUT /uploads/u1/parts/3', 'POST /uploads/u1/finish']);
	});

	it('starts over when the server gave the upload up', async () => {
		const first = await page();
		await first.withFiles([film()], async (f) => f);
		server.clear();
		const second = await page();
		await second.withFiles([film()], async (f) => f);
		expect(server.size).toBe(1);
	});

	it('uploads once more when the file is gone as it is named', async () => {
		const { withFiles } = await page();
		const send = vi.fn().mockRejectedValueOnce(new ApiError(422, 'gone')).mockResolvedValueOnce('sent');
		expect(await withFiles([film()], send)).toBe('sent');
		expect(sent.filter((s) => s === 'POST /uploads')).toHaveLength(2);
	});

	it('removes from the server what is cancelled, also while it begins', async () => {
		const { uploads } = await page();
		const large = film();
		uploads.begin([large]);
		await vi.waitFor(() => expect(parts().length).toBeGreaterThan(0));
		uploads.cancel(large);
		await vi.waitFor(() => expect(server.size).toBe(0));
		expect(uploads.progress(large)).toBeUndefined();
		expect(localStorage.getItem('cctui_uploads')).toBe('{}');

		uploads.begin([large]);
		await vi.waitFor(() => expect(sent.filter((s) => s === 'POST /uploads')).toHaveLength(2));
		uploads.cancel(large);
		await vi.waitFor(() => expect(server.size).toBe(0));
	});

	it('lets files ride along on a server without a store', async () => {
		const { withFiles } = await page();
		broken = (_, path) => (path === '/uploads' ? json({}, 501) : undefined);
		const form = await withFiles([film(2)], async (f) => f);
		expect((form.get('files') as File).name).toBe('film.mp4');
		expect(form.get('uploaded')).toBeNull();
	});

	it('hands a machine at most 100 MB at once', async () => {
		const { stageGroups } = await page();
		const of = (mb: number) => ({ size: mb * 1024 * 1024 }) as File;
		expect(stageGroups([of(60), of(60), of(30), of(100), of(1)]).map((g) => g.length)).toEqual([1, 2, 1, 1]);
	});
});
