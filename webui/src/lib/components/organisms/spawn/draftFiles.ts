import { ApiError, apiBlob, throwApiError } from '#lib/api.ts';
import { endpoints } from '#lib/queries/index.ts';
import { attachmentBlobUrl } from '#lib/queries/types.ts';

export interface DraftFiles {
	files: File[];
	/** Names of files whose content the server no longer has. */
	missing: string[];
}

const gone = (status: number) => status === 404;

/** The files the server keeps with a draft; none for a draft it does not know. */
export async function storedDraftFiles(draftId: string): Promise<DraftFiles> {
	const out: DraftFiles = { files: [], missing: [] };
	const rows = await endpoints.sessionAttachments(draftId).catch((e: unknown) => {
		if (e instanceof ApiError && gone(e.status)) return [];
		throw e;
	});
	for (const row of rows) {
		const res = await apiBlob(attachmentBlobUrl(draftId, row.hash));
		if (gone(res.status)) out.missing.push(row.name);
		else if (!res.ok) await throwApiError(res);
		else out.files.push(new File([await res.blob()], row.name, { type: row.content_type ?? '' }));
	}
	return out;
}
