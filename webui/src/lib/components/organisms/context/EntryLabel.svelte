<script lang="ts">
	import { Badge } from '@dorsk/tsumikit';
	import type { ContextItem } from '@bindings/ContextItem';
	import { m } from '#lib/paraglide/messages.js';

	let { item, title = true }: { item: Pick<ContextItem, 'name' | 'title' | 'kind' | 'pending' | 'enabled'>; title?: boolean } =
		$props();
</script>

<span class="entry" title={`${item.name} · ${item.title}`}>
	<span class="slug" data-slug>{item.name}</span>
	{#if item.kind === 'prompt' || item.pending || !item.enabled}
		<span class="tags">
			{#if item.kind === 'prompt'}<Badge size="xs" tone="muted">{m.context_page_tag_prompt()}</Badge>{/if}
			{#if item.pending}<Badge size="xs" tone="warn">{m.context_page_tag_proposed()}</Badge>{/if}
			{#if !item.enabled}<Badge size="xs" tone="muted">{m.context_page_tag_disabled()}</Badge>{/if}
		</span>
	{/if}
	{#if title}<span class="title" data-title>{item.title}</span>{/if}
</span>

<style>
	.entry {
		display: flex;
		align-items: center;
		gap: var(--sp-1-5);
		min-width: 0;
		overflow: hidden;
	}
	.slug {
		flex: 0 1 auto;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: var(--font-mono);
		font-size: var(--fs-sm);
		color: var(--text);
	}
	.tags {
		display: flex;
		gap: var(--sp-1);
		flex: 0 100 auto;
		min-width: 0;
		overflow: hidden;
		white-space: nowrap;
	}
	.title {
		flex: 1 1 0;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--text-faint);
	}
</style>
