import { attachFiles, fileCapError, maskedPaste, MAX_TOTAL_BYTES, normalizePicked } from '#lib/attachments.ts';
import { attachmentStore, restoreDraftTokens } from '#lib/attachmentStore.ts';
import { insertBlock } from '#lib/components/organisms/conversation/insertText.ts';
import { compressImage } from '#lib/compressImage.ts';
import { composerKey, drafts } from '#lib/drafts.ts';
import { m } from '#lib/paraglide/messages.js';
import { uploadCaps } from '#lib/uploadCaps.svelte.ts';

/** Adds a share to the stored draft of a session, after what is there. The message field shows it when the session
 *  opens; nothing is sent. Resolves to why it could not be kept, then the draft is as it was, or to null. */
export async function putIntoDraft(
	sessionId: string,
	prompt: string,
	shared: readonly File[],
	takesFiles: boolean
): Promise<string | null> {
	const key = composerKey(sessionId);
	const incoming: File[] = [];
	// One at a time: several decoded photos are too much for a phone.
	for (const file of shared) incoming.push(await compressImage(normalizePicked(file)).catch(() => file));

	const stored = await attachmentStore.get(key);
	const before = drafts.get(key);
	const draft = restoreDraftTokens(before, stored).text;
	const paste = takesFiles ? maskedPaste(prompt, [...stored.files, ...incoming], draft) : null;
	if (paste) incoming.unshift(paste);
	const text = paste || !prompt ? draft : insertBlock(draft, prompt).value;
	const next = attachFiles(stored.files, text, incoming);

	const caps = { ...uploadCaps, max_total_bytes: Math.min(uploadCaps.max_total_bytes, MAX_TOTAL_BYTES) };
	const tooMuch = incoming.length ? fileCapError(next.files, caps) : null;
	if (tooMuch) return tooMuch;

	if (incoming.length) await attachmentStore.set(key, next.files);
	drafts.set(key, next.text);
	const kept = await attachmentStore.get(key);
	if (drafts.get(key) === next.text && kept.files.length === next.files.length) return null;
	await attachmentStore.set(key, stored.files);
	drafts.set(key, before);
	return m.share_not_kept();
}
