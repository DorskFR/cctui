// Large files go to the server in parts, from the moment they are attached.
// The transfers live here and not in a component: they go on when the reader
// turns to another session, and a file attached again after a reload finds the
// parts that arrived before it.
import { SvelteMap } from 'svelte/reactivity';
import type { UploadedFile } from '@bindings/UploadedFile';
import type { UploadState } from '@bindings/UploadState';
import type { AttachmentProgress } from '@dorsk/tsumikit';
import { ApiError, apiFetch, throwApiError } from './api';
import { fileId } from './attachments';
import { apiBase } from './config';

/** Files up to this size ride in the request that uses them, as long as all of
 *  these together stay under `INLINE_TOTAL_BYTES`. */
export const INLINE_FILE_BYTES = 1024 * 1024;
export const INLINE_TOTAL_BYTES = 8 * 1024 * 1024;
/** Most the machine is asked to fetch within one request. */
const STAGE_BYTES = 100 * 1024 * 1024;

const FILES_AT_ONCE = 3;
const PARTS_AT_ONCE = 4;
const ATTEMPTS = 7;
const LONGEST_PAUSE_MS = 15_000;
/** The server keeps an upload nobody continues for a day. */
const KEPT_MS = 24 * 60 * 60 * 1000;
const STORAGE_KEY = 'cctui_uploads';

const NO_STORE = 501;

class Slots {
	#free: number;
	#queue: (() => void)[] = [];
	constructor(count: number) {
		this.#free = count;
	}
	async take<T>(signal: AbortSignal, work: () => Promise<T>): Promise<T> {
		if (this.#free > 0) this.#free--;
		else await new Promise<void>((resolve) => this.#queue.push(resolve));
		try {
			signal.throwIfAborted();
			return await work();
		} finally {
			const next = this.#queue.shift();
			if (next) next();
			else this.#free++;
		}
	}
}

type Known = Record<string, { id: string; at: number }>;

function known(): Known {
	try {
		const all = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? '{}') as Known;
		return Object.fromEntries(Object.entries(all).filter(([, u]) => Date.now() - u.at < KEPT_MS));
	} catch {
		return {};
	}
}

function remember(key: string, id: string | null): void {
	const all = known();
	if (id) all[key] = { id, at: Date.now() };
	else delete all[key];
	try {
		localStorage.setItem(STORAGE_KEY, JSON.stringify(all));
	} catch {
		// Without it a reload only starts over.
	}
}

async function call(method: string, path: string, init: RequestInit = {}): Promise<Response> {
	const res = await apiFetch(`${apiBase()}${path}`, { ...init, method });
	return res.ok ? res : throwApiError(res);
}

async function sha256(part: Blob): Promise<string | null> {
	if (!globalThis.crypto?.subtle) return null;
	const digest = await crypto.subtle.digest('SHA-256', await part.arrayBuffer());
	return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, '0')).join('');
}

/** The connection, or a server that is being replaced: worth another try. */
const passing = (e: unknown): boolean =>
	e instanceof ApiError
		? e.status === 0 || e.status === 400 || e.status === 429 || (e.status >= 500 && e.status !== NO_STORE)
		: e instanceof TypeError;
const gone = (e: unknown): boolean => e instanceof ApiError && e.status === 404;

const pause = (ms: number, signal: AbortSignal) =>
	new Promise<void>((resolve, reject) => {
		const timer = setTimeout(resolve, ms);
		signal.addEventListener(
			'abort',
			() => {
				clearTimeout(timer);
				reject(signal.reason);
			},
			{ once: true }
		);
	});

const files = new Slots(FILES_AT_ONCE);
const parts = new Slots(PARTS_AT_ONCE);
/** The server has no store for large files: they ride in the request after all. */
let noStore = false;

class Transfer {
	readonly file: File;
	readonly key: string;
	state = $state<'waiting' | 'uploading' | 'failed' | 'arrived'>('waiting');
	/** Bytes the server has said it has. */
	taken = $state(0);
	error: unknown;
	uploaded: UploadedFile | null = null;
	#id: string | null = null;
	#stop = new AbortController();
	result: Promise<UploadedFile | null>;

	constructor(file: File) {
		this.file = file;
		this.key = fileId(file);
		this.result = this.#start();
	}

	#start(): Promise<UploadedFile | null> {
		this.state = 'waiting';
		this.error = undefined;
		const signal = this.#stop.signal;
		const result = files.take(signal, async () => {
			this.state = 'uploading';
			try {
				return await this.#upload(signal);
			} catch (e) {
				if (!gone(e)) throw e;
				// Nobody continued it in time: from the beginning, once.
				remember(this.key, null);
				return await this.#upload(signal);
			}
		});
		return result.then(
			(uploaded) => {
				this.uploaded = uploaded;
				this.state = 'arrived';
				return uploaded;
			},
			(e: unknown) => {
				this.error = e;
				this.state = 'failed';
				throw e;
			}
		);
	}

	retry(): void {
		if (this.state !== 'failed') return;
		this.result = this.#start();
		this.result.catch(() => {});
	}

	async #found(): Promise<UploadState | null> {
		const id = known()[this.key]?.id;
		if (!id) return null;
		try {
			const seen = (await (await call('GET', `/uploads/${id}`)).json()) as UploadState;
			return seen.size === this.file.size ? seen : null;
		} catch (e) {
			if (gone(e)) return null;
			throw e;
		}
	}

	async #begun(signal: AbortSignal): Promise<UploadState> {
		// Not cut short by `signal`: its answer is what a cancel has to remove.
		const res = await call('POST', '/uploads', {
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify({
				name: this.file.name,
				size: this.file.size,
				content_type: this.file.type || null
			})
		});
		const begun = (await res.json()) as UploadState;
		if (signal.aborted) this.#remove(begun.id);
		signal.throwIfAborted();
		return begun;
	}

	async #upload(signal: AbortSignal): Promise<UploadedFile | null> {
		let upload: UploadState;
		try {
			upload = await this.#again(signal, async () => (await this.#found()) ?? this.#begun(signal));
		} catch (e) {
			if (!(e instanceof ApiError) || e.status !== NO_STORE) throw e;
			noStore = true;
			return null;
		}
		this.#id = upload.id;
		remember(this.key, upload.id);
		if (upload.hash) {
			this.taken = this.file.size;
			return { name: upload.name, hash: upload.hash };
		}
		const { part_bytes: size } = upload;
		const sizeOf = (n: number) => Math.min(size, this.file.size - (n - 1) * size);
		const here = new Set(upload.received);
		this.taken = [...here].reduce((sum, n) => sum + sizeOf(n), 0);
		const missing = Array.from({ length: Math.ceil(this.file.size / size) }, (_, i) => i + 1).filter(
			(n) => !here.has(n)
		);
		// One part that fails for good lets the others under way arrive: they do
		// not go again when this is tried once more.
		let failed: { why: unknown } | null = null;
		await Promise.all(
			missing.map((n) =>
				parts
					.take(signal, async () => {
						if (failed) return;
						await this.#again(signal, () => this.#send(upload.id, n, (n - 1) * size, sizeOf(n), signal));
						this.taken += sizeOf(n);
					})
					.catch((why: unknown) => {
						failed ??= { why };
					})
			)
		);
		if (failed) throw (failed as { why: unknown }).why;
		const done = await this.#again(signal, () =>
			call('POST', `/uploads/${upload.id}/finish`, { signal })
		);
		return (await done.json()) as UploadedFile;
	}

	async #send(id: string, n: number, from: number, size: number, signal: AbortSignal) {
		const part = this.file.slice(from, from + size, 'application/octet-stream');
		const hash = await sha256(part);
		await call('PUT', `/uploads/${id}/parts/${n}`, {
			headers: hash ? { 'x-cctui-part-sha256': hash } : {},
			body: part,
			signal
		});
	}

	async #again<T>(signal: AbortSignal, work: () => Promise<T>): Promise<T> {
		for (let attempt = 1; ; attempt++) {
			try {
				return await work();
			} catch (e) {
				signal.throwIfAborted();
				if (!passing(e) || attempt >= ATTEMPTS) throw e;
				await pause(Math.min(LONGEST_PAUSE_MS, 1000 * 2 ** (attempt - 1)), signal);
			}
		}
	}

	/** Ends it and removes from the server what arrived. */
	cancel(): void {
		this.#stop.abort(new Error('cancelled'));
		const id = this.#id ?? known()[this.key]?.id;
		remember(this.key, null);
		if (id) this.#remove(id);
	}

	#remove(id: string): void {
		void call('DELETE', `/uploads/${id}`, { keepalive: true }).catch(() => {});
	}
}

const transfers = new SvelteMap<string, Transfer>();

function resumeBroken(): void {
	for (const t of transfers.values()) if (t.state === 'failed' && passing(t.error)) t.retry();
}
if (typeof window !== 'undefined') {
	window.addEventListener('online', resumeBroken);
	document.addEventListener('visibilitychange', () => {
		if (document.visibilityState === 'visible') resumeBroken();
	});
}

/** The files of `list` that go up in parts, the others ride along. */
function ahead(list: readonly File[]): Set<File> {
	let inline = 0;
	const out = new Set<File>();
	for (const f of list) {
		if (f.size > INLINE_FILE_BYTES || inline + f.size > INLINE_TOTAL_BYTES) out.add(f);
		else inline += f.size;
	}
	return noStore ? new Set() : out;
}

function transferOf(file: File): Transfer {
	let t = transfers.get(fileId(file));
	if (!t) {
		t = new Transfer(file);
		t.result.catch(() => {});
		transfers.set(t.key, t);
	}
	return t;
}

export const uploads = {
	/** Begins with the large files of `list`; those under way go on. */
	begin(list: readonly File[]): void {
		for (const f of ahead(list)) transferOf(f);
	},
	progress(file: { name: string }): AttachmentProgress | undefined {
		if (!(file instanceof File)) return undefined;
		const t = transfers.get(fileId(file));
		if (!t || t.state === 'arrived') return undefined;
		return { state: t.state, value: t.file.size ? t.taken / t.file.size : 0 };
	},
	retry(file: File): void {
		transfers.get(fileId(file))?.retry();
	},
	cancel(file: File): void {
		const t = transfers.get(fileId(file));
		transfers.delete(fileId(file));
		t?.cancel();
	},
	/** They are used now: the server keeps them with their session. */
	release(list: readonly File[]): void {
		for (const f of list) {
			transfers.delete(fileId(f));
			remember(fileId(f), null);
		}
	}
};

function ride(form: FormData, list: readonly File[]): FormData {
	for (const f of list) form.append('files', f, f.name);
	return form;
}

async function fill(form: FormData, list: readonly File[]): Promise<FormData> {
	const large = ahead(list);
	const waiting = new Map([...large].map((f) => [f, transferOf(f)]));
	for (const t of waiting.values()) t.retry();
	for (const f of list) {
		const uploaded = await waiting.get(f)?.result;
		if (uploaded) form.append('uploaded', JSON.stringify({ name: f.name, hash: uploaded.hash }));
		else form.append('files', f, f.name);
	}
	return form;
}

/** Sends `list` with `send`, once all of it is on the server. A file the server
 *  has dropped meanwhile goes up again, once. */
export async function withFiles<T>(
	list: readonly File[],
	send: (form: FormData) => Promise<T>,
	form: () => FormData = () => new FormData()
): Promise<T> {
	// Sent in the same step, so that it stays within the caller's trace.
	if (!ahead(list).size) return send(ride(form(), list));
	try {
		return await send(await fill(form(), list));
	} catch (e) {
		if (!(e instanceof ApiError) || e.status !== 422 || !ahead(list).size) throw e;
		uploads.release(list);
		return send(await fill(form(), list));
	}
}

/** `list` in groups a machine fetches within one request. */
export function stageGroups(list: readonly File[]): File[][] {
	const groups: File[][] = [];
	let bytes = Number.POSITIVE_INFINITY;
	for (const f of list) {
		if (bytes + f.size > STAGE_BYTES) {
			groups.push([]);
			bytes = 0;
		}
		groups[groups.length - 1].push(f);
		bytes += f.size;
	}
	return groups;
}
