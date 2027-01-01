<script lang="ts">
	import { fileCapError, isMaskedPaste } from '#lib/attachments.ts';
	import { previewFile } from '#lib/fileviewer.ts';
	import { uploadCaps } from '#lib/uploadCaps.svelte.ts';
	import { uploads } from '#lib/uploads.svelte.ts';
	import type { PromptAttachments } from '#lib/promptAttachments.svelte.ts';
	import { AttachmentList, Button } from '@dorsk/tsumikit';
	import Error from '#lib/components/atoms/Error.svelte';
	import ImageCompressionStatus from './ImageCompressionStatus.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let { att }: { att: Pick<PromptAttachments, 'files' | 'images' | 'remove' | 'uploading' | 'insertAsText'> } = $props();

	const pastes = $derived(att.files.filter(isMaskedPaste));
	const error = $derived(fileCapError(att.files, uploadCaps));
</script>

<ImageCompressionStatus pending={att.images.pending} />
{#if att.files.length}
	<AttachmentList
		files={att.files}
		tiles="auto"
		removeLabel={m.common_remove()}
		openLabel={m.common_open()}
		onremove={(i) => att.remove(att.files[i].name)}
		onopen={(i) => previewFile(att.files[i])}
		progress={(f) => uploads.progress(f)}
		onretry={(i) => uploads.retry(att.files[i])}
	/>
{/if}
{#if pastes.length}
	<div class="pastes">
		{#each pastes as file (file.name)}
			<Button
				size="sm"
				variant="ghost"
				style="min-height: max(var(--control-height-compact), var(--hit-target))"
				disabled={att.uploading}
				onclick={() => void att.insertAsText(file)}
			>
				{m.attach_insert_as_text({ name: file.name })}
			</Button>
		{/each}
	</div>
{/if}
{#if error}<Error>{error}</Error>{/if}

<style>
	.pastes {
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-1);
	}
</style>
