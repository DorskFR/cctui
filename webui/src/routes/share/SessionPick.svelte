<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { AttachmentList, Icon, OptionButton, Text, Timestamp } from '@dorsk/tsumikit';
	import PageHead from '#lib/components/molecules/PageHead.svelte';
	import { livenessClass } from '#lib/components/organisms/conversation/liveness.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { sessionLabel } from '#lib/sessionLabel.ts';

	let {
		prompt,
		files,
		sessions,
		takes,
		onpick,
		onnew
	}: {
		prompt: string;
		files: File[];
		sessions: SessionListItem[];
		/** Whether the session accepts what is shared. */
		takes: (s: SessionListItem) => boolean;
		onpick: (s: SessionListItem) => void;
		onnew: () => void;
	} = $props();
</script>

<PageHead title={m.share_pick_title()} />
<div class="shared">
	{#if files.length}<AttachmentList {files} tiles="auto" />{/if}
	{#if prompt}<p class="text">{prompt}</p>{/if}
</div>
<div class="list">
	<OptionButton row block align="start" class="share-row" onclick={onnew}>
		<span class="in">
			<span class="lead"><Icon name="plus" size={16} /></span>
			<span class="name">{m.sessions_new()}</span>
		</span>
	</OptionButton>
	{#each sessions as s (s.id)}
		{@const ok = takes(s)}
		<OptionButton row block align="start" class="share-row" disabled={!ok} data-session={s.id} onclick={() => onpick(s)}>
			<span class="in">
				<span class="lead"><span class="dot {livenessClass(s)}"></span></span>
				<span class="name">{sessionLabel(s)}</span>
				<span class="meta">
					{#if !ok}
						<Text size="xs" tone="faint">{m.share_pick_no_files()}</Text>
					{:else if s.last_message_at}
						<Timestamp value={s.last_message_at} mode="relative" short tone="faint" size="xs" />
					{/if}
					{#if s.pinned}<span class="star"><Icon name="star" size={14} filled /></span>{/if}
				</span>
			</span>
		</OptionButton>
	{/each}
</div>

<style>
	.shared {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		margin-bottom: var(--sp-3);
	}
	.text {
		margin: 0;
		color: var(--text-muted);
		font-size: var(--fs-sm);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		display: -webkit-box;
		-webkit-box-orient: vertical;
		-webkit-line-clamp: 3;
		line-clamp: 3;
		overflow: hidden;
	}
	.list {
		display: flex;
		flex-direction: column;
	}
	/* Rows of a list, as on the Sessions page, not a stack of cards. */
	.list :global(.share-row) {
		min-height: 48px;
		padding-inline: 0;
		border-color: transparent transparent var(--border-faint);
		border-radius: 0;
		background: none;
		box-shadow: none;
		font-weight: var(--fw-normal);
	}
	.in {
		display: flex;
		align-items: center;
		align-self: center;
		gap: var(--sp-2);
		width: 100%;
		min-width: 0;
	}
	.lead {
		display: grid;
		place-items: center;
		width: 20px;
		flex: none;
		color: var(--accent);
	}
	.name {
		flex: 1;
		min-width: 0;
		color: var(--text);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.meta {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		flex: none;
	}
	.star {
		display: inline-flex;
		color: var(--c-gold);
	}
</style>
