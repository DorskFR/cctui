<script lang="ts">
	import { Icon } from '@dorsk/tsumikit';
	import type { ContextItem } from '@bindings/ContextItem';
	import { m } from '#lib/paraglide/messages.js';
	import Pill from './Pill.svelte';

	let {
		item,
		title = true,
		owner = null
	}: {
		item: Pick<ContextItem, 'name' | 'title' | 'kind' | 'pending' | 'enabled' | 'must_deliver'>;
		title?: boolean;
		/** Another user the entry belongs to. */
		owner?: string | null;
	} = $props();
	const must = $derived(item.kind === 'rule' && item.must_deliver);
</script>

<span class="entry" title={item.title?.trim() ? `${item.name} · ${item.title}` : item.name}>
	<span class="slug" data-slug>{item.name}</span>
	{#if must}
		<span class="must" role="img" aria-label={m.context_page_must_on()} title={m.context_page_must_on()} data-must>
			<Icon name="pin" size={11} style="margin:0" filled />
		</span>
	{/if}
	{#if owner || item.kind === 'prompt' || item.pending || !item.enabled}
		<span class="tags">
			{#if owner}<span data-owner><Pill title={m.context_page_owner_of({ name: owner })}>{owner}</Pill></span>{/if}
			{#if item.kind === 'prompt'}<Pill>{m.context_page_tag_prompt()}</Pill>{/if}
			{#if item.pending}<Pill kind="warn">{m.context_page_tag_proposed()}</Pill>{/if}
			{#if !item.enabled}<Pill>{m.context_page_tag_disabled()}</Pill>{/if}
		</span>
	{/if}
	{#if title && item.title?.trim()}<span class="title" data-title>{item.title}</span>{/if}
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
		flex: none;
		max-width: 100%;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: var(--font-mono);
		font-size: var(--fs-sm);
		color: var(--text);
	}
	.must {
		display: inline-flex;
		flex: none;
		color: var(--text-faint);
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
