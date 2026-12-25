import { fileId } from '#lib/attachments.ts';
import { randomId } from './liveVoice.svelte.ts';

export interface Field {
	upload: (files: File[]) => Promise<{ paths: string[] }>;
	failed: (error: unknown) => void;
}

interface Staged {
	id: string;
	/** What the message field showed, to tell news from a repeat. */
	shows: string;
	files: File[];
	/** More are being made ready. */
	pending: boolean;
	field: Field;
}

/** Attaches that a message may still take, of those put aside. */
const KEPT = 50;

/** What is attached in a message field goes with the next message spoken to its
 *  session. One for the page: a session can be open in two panes. */
export class SpokenFiles {
	readonly #attach: (session: string, id: string, files: string[] | null) => void;
	readonly #staged = new Map<string, Staged>();
	readonly #known = new Map<string, { session: string; files: File[] }>();
	readonly #uploads = new Map<string, Promise<string>>();
	readonly #refused = new Set<string>();
	readonly #fields = new Set<(session: string, files: File[]) => boolean>();
	/** Nobody has the session's message field open. */
	forget: (session: string, files: File[]) => void = () => {};

	constructor(attach: (session: string, id: string, files: string[] | null) => void) {
		this.#attach = attach;
	}

	/** Takes what went with a message out of a field; false when it is not its
	 *  session's. Returns what ends it. */
	onGone(drop: (session: string, files: File[]) => boolean): () => void {
		this.#fields.add(drop);
		return () => this.#fields.delete(drop);
	}

	/** The message field of `session` holds these now. */
	show(session: string, files: readonly File[], pending: boolean, field: Field) {
		const here = new Set(files.map((f) => this.#key(session, f)));
		for (const key of this.#refused) if (key.startsWith(`${session} `) && !here.has(key)) this.#refused.delete(key);
		const news = files.filter((f) => !this.#refused.has(this.#key(session, f)));
		const shows = `${pending} ${news.map(fileId).join('\n')}`;
		if (this.#staged.get(session)?.shows === shows) return;
		if (!news.length && !pending) return this.#takeBack(session);
		const id = randomId();
		const staged: Staged = { id, shows, files: news, pending, field };
		this.#staged.set(session, staged);
		this.#known.set(id, { session, files: news });
		if (this.#known.size > KEPT) this.#known.delete(this.#known.keys().next().value as string);
		this.#attach(session, id, null);
		if (!pending) void this.#send(session, staged);
	}

	/** The message field of `session` is closed: nothing more gets ready there. */
	left(session: string) {
		const staged = this.#staged.get(session);
		if (staged?.pending) this.show(session, staged.files, false, staged.field);
	}

	/** Another call starts, which knows of nothing yet. */
	reset() {
		this.#staged.clear();
		this.#refused.clear();
		// The machine clears its upload folder from time to time.
		this.#uploads.clear();
	}

	/** A message took the files of this attach along. */
	gone(id: string) {
		const known = this.#known.get(id);
		if (!known) return;
		this.#known.delete(id);
		const { session, files } = known;
		if (this.#staged.get(session)?.id === id) this.#staged.delete(session);
		for (const f of files) this.#uploads.delete(this.#key(session, f));
		if (![...this.#fields].map((drop) => drop(session, files)).some(Boolean)) this.forget(session, files);
	}

	#takeBack(session: string) {
		const staged = this.#staged.get(session);
		if (!staged) return;
		this.#staged.delete(session);
		this.#attach(session, staged.id, []);
	}

	async #send(session: string, staged: Staged) {
		const current = () => this.#staged.get(session) === staged;
		const results = await Promise.allSettled(staged.files.map((f) => this.#path(session, f, staged.field)));
		const failed = results.find((r) => r.status === 'rejected');
		if (!failed) {
			if (current()) this.#attach(session, staged.id, results.map((r) => (r as PromiseFulfilledResult<string>).value));
			return;
		}
		// Not tried again until it is attached anew; the others still go.
		for (const [i, r] of results.entries())
			if (r.status === 'rejected') this.#refused.add(this.#key(session, staged.files[i]));
		staged.field.failed(failed.reason);
		if (current()) this.show(session, staged.files, false, staged.field);
	}

	#key = (session: string, file: File) => `${session} ${fileId(file)}`;

	#path(session: string, file: File, field: Field): Promise<string> {
		const key = this.#key(session, file);
		const known = this.#uploads.get(key);
		if (known) return known;
		const upload = field.upload([file]).then(({ paths }) => {
			if (!paths[0]) throw new Error('no path');
			return paths[0];
		});
		this.#uploads.set(key, upload);
		upload.catch(() => this.#uploads.delete(key));
		return upload;
	}
}
