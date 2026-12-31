// Construct during component init: it opens effects.
import { tick, untrack } from 'svelte';
import { errMessage } from '#lib/api.ts';
import {
	attachFiles,
	expandFileToken,
	fileCapError,
	fileId,
	fmtSize,
	isHeic,
	makeClipboardFiles,
	maskedPaste,
	maskedPasteText,
	normalizePicked,
	prefixImageTokens,
	removeFileByName,
	removeFileToken,
	rewriteFileTokens,
	type FileTokenMode
} from '#lib/attachments.ts';
import { attachmentDraftSync, attachmentStore, restoreDraftTokens } from '#lib/attachmentStore.ts';
import { drafts } from '#lib/drafts.ts';
import { uploadCaps } from '#lib/uploadCaps.svelte.ts';
import { uploads } from '#lib/uploads.svelte.ts';
import { imageAttachments } from '#lib/imageAttachments.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { m } from '#lib/paraglide/messages.js';

export interface PromptAttachmentsOpts {
	input: () => string;
	setInput: (text: string) => void;
	/** The prompt's textarea: attached files are marked at its caret. */
	el?: () => HTMLTextAreaElement | null | undefined;
	enabled?: () => boolean;
	/** Names already uploaded, so the next masked paste skips them. */
	stagedNames?: () => string[];
	/** Persist the list under this key, restoring it whenever the key changes.
	 *  Without it the owner calls `restore` and stores the list itself. */
	draftKey?: () => string;
	sync?: ReturnType<typeof attachmentDraftSync>;
}

const withoutTokens = (text: string, files: readonly File[]) =>
	files.reduce((t, f) => removeFileToken(t, f.name), text);

/** Takes files that were sent out of a draft nobody has open. */
export async function dropFromDraft(draftKey: string, files: readonly File[]): Promise<void> {
	const sent = new Set(files.map(fileId));
	const { files: kept } = await attachmentStore.get(draftKey);
	await attachmentStore.set(
		draftKey,
		kept.filter((f) => !sent.has(fileId(f)))
	);
	drafts.set(draftKey, withoutTokens(drafts.get(draftKey), files));
}

export class PromptAttachments {
	#o: PromptAttachmentsOpts;
	#sync: ReturnType<typeof attachmentDraftSync>;
	#clipboardFiles = makeClipboardFiles();
	files = $state<File[]>([]);
	uploading = $state(false);
	dragActive = $state(false);
	images = imageAttachments();
	// Key of the loaded draft; null while a restore is in flight so a key
	// switch never writes the old list under the new key.
	#key = $state<string | null>(null);
	error = $derived(fileCapError(this.files, uploadCaps));
	/** What was attached here earlier is still being read. */
	get restoring(): boolean {
		return this.#key === null && !!this.#o.draftKey;
	}

	constructor(o: PromptAttachmentsOpts) {
		this.#o = o;
		this.#sync = o.sync ?? attachmentDraftSync();
		$effect(() => () => this.images.reset());
		$effect(() => {
			if (this.error || !(o.enabled?.() ?? true)) return;
			const files = [...this.files];
			untrack(() => uploads.begin(files));
		});
		const draftKey = o.draftKey;
		if (!draftKey) return;
		$effect(() => {
			if (!this.#key) return;
			void this.#sync.persist(this.#key, [...this.files]);
		});
		$effect(() => {
			const key = draftKey();
			this.images.reset();
			this.#key = null;
			this.files = [];
			let live = true;
			void this.restore(key).then((ok) => {
				if (live && ok) this.#key = key;
			});
			return () => {
				live = false;
			};
		});
	}

	/** Load the list stored under `key`, keeping anything attached while the
	 *  read was in flight, and drop the draft's markers of files that did not
	 *  survive. False when a later restore or a send superseded this one. */
	async restore(key: string, extra?: (files: File[]) => File[]): Promise<boolean> {
		const restored = await this.#sync.restore(key);
		if (!restored) return false;
		const restoredNames = new Set(restored.files.map((f) => f.name));
		const merged = [...restored.files, ...this.files.filter((f) => !restoredNames.has(f.name))];
		this.files = extra ? extra(merged) : merged;
		const present = new Set(this.files.map((f) => f.name));
		const missing = restored.missing.filter((n) => !present.has(n));
		const { text, dropped } = restoreDraftTokens(this.#o.input(), { ...restored, missing });
		if (dropped) {
			this.#o.setInput(text);
			toasts.info(m.attachments_missing_dropped({ count: dropped }));
		}
		return true;
	}

	#enabled(): boolean {
		return (this.#o.enabled?.() ?? true) && !this.uploading;
	}

	/** Stage `incoming`, marking each file's `[name]` at the caret. */
	add = (incoming: File[], mode: FileTokenMode = 'name'): void => {
		if (!(this.#o.enabled?.() ?? true)) return;
		if (this.uploading) {
			toasts.error(m.attach_busy());
			return;
		}
		const el = this.#o.el?.();
		let caret = el ? el.selectionStart : undefined;
		this.images.add(
			incoming.map(normalizePicked),
			(file) => {
				if (file.size > uploadCaps.max_file_bytes)
					toasts.error(
						m.attach_too_large({ name: file.name, cap: fmtSize(uploadCaps.max_file_bytes) })
					);
				const next = attachFiles(this.files, this.#o.input(), [file], mode, caret);
				caret = next.caret;
				this.files = next.files;
				this.#o.setInput(next.text);
				if (el && document.activeElement === el) {
					const at = next.caret;
					void tick().then(() => el.setSelectionRange(at, at));
				}
			},
			(file) =>
				toasts.error(
					isHeic(file)
						? m.attach_heic_unsupported({ name: file.name })
						: m.attachments_compression_failed({ name: file.name })
				)
		);
	};

	remove = (name: string): void => {
		for (const f of this.files) if (f.name === name) uploads.cancel(f);
		this.files = removeFileByName(this.files, name);
		const text = this.#o.input();
		const next = removeFileToken(text, name);
		if (next !== text) this.#o.setInput(next);
	};

	/** They were sent some other way than with the draft. */
	drop = (sent: readonly File[]): void => {
		const ids = new Set(sent.map(fileId));
		this.files = this.files.filter((f) => !ids.has(fileId(f)));
		const kept = new Set(this.files.map((f) => f.name));
		this.#o.setInput(
			withoutTokens(
				this.#o.input(),
				sent.filter((f) => !kept.has(f.name))
			)
		);
	};

	/** Turn a masked paste back into prompt text at the caret. */
	insertAsText = async (file: File): Promise<void> => {
		const body = await maskedPasteText(file);
		if (!this.#enabled() || !this.files.includes(file)) return;
		const el = this.#o.el?.();
		const next = expandFileToken(this.#o.input(), file.name, body, el?.selectionStart);
		this.files = removeFileByName(this.files, file.name);
		this.#o.setInput(next.text);
		if (!el) return;
		await tick();
		el.focus();
		el.setSelectionRange(next.caret, next.caret);
	};

	setDragActive = (active: boolean): void => {
		this.dragActive = active;
	};

	/** Binary clipboard content attaches like the picker/drop; a large text
	 *  paste becomes a `paste-N.txt`; anything else pastes normally. */
	onPaste = (e: ClipboardEvent): void => {
		if (!this.#enabled()) return;
		const cd = e.clipboardData;
		if (!cd) return;
		const files = this.#clipboardFiles(cd);
		if (files.length > 0) {
			e.preventDefault();
			this.add(files);
			return;
		}
		const text = cd.getData('text/plain');
		const paste = maskedPaste(text, this.files, this.#o.input(), this.#o.stagedNames?.() ?? []);
		if (!paste) return;
		e.preventDefault();
		this.add([paste]);
		toasts.ok(m.composer_large_paste({ name: paste.name, lines: text.split('\n').length }));
	};

	/** Upload the staged files and fold their paths under `text`. Returns the
	 *  final body, or null when the upload failed (draft + files kept intact). */
	async stage(
		text: string,
		stageFiles: (files: File[]) => Promise<{ paths: string[] }>
	): Promise<string | null> {
		if (!this.files.length) return text;
		this.uploading = true;
		const key = this.#o.draftKey?.();
		try {
			const staged = [...this.files];
			const uploaded = await stageFiles(staged);
			// The field may be another session's by now: its list says nothing of these.
			const here = key === this.#o.draftKey?.();
			// What a spoken message took along meanwhile does not go a second time.
			const left = new Set((here ? this.files : staged).map(fileId));
			const files = staged.filter((f) => left.has(fileId(f)));
			const paths = uploaded.paths.filter((_, i) => !staged[i] || left.has(fileId(staged[i])));
			const own = withoutTokens(
				text,
				staged.filter((f) => !left.has(fileId(f)))
			);
			if (!paths.length) return own;
			const prose = prefixImageTokens(rewriteFileTokens(own, files, paths), files, paths);
			const list = paths.map((p) => `- ${p}`).join('\n');
			const header = paths.length === 1 ? 'Attached file:' : `Attached files (${paths.length}):`;
			if (here) this.files = [];
			if (key) {
				if (here) this.#key = key;
				void (here ? this.#sync.discard(key) : this.#sync.persist(key, []));
			}
			return prose ? `${prose}\n\n${header}\n${list}` : `${header}\n${list}`;
		} catch (e) {
			toasts.error(m.composer_attachment_upload_failed({ message: errMessage(e) }));
			return null;
		} finally {
			this.uploading = false;
		}
	}
}
