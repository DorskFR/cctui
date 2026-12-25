<script lang="ts">
	import { Text, Textarea } from '@dorsk/tsumikit';
	import type { ContextItem } from '@bindings/ContextItem';
	import { m } from '#lib/paraglide/messages.js';
	import { bodyBytes, bodyMax, formatSize } from './context.logic';

	let {
		body = $bindable(),
		kind,
		item,
		ownerName = null
	}: {
		body: string;
		kind: string;
		item: ContextItem | null;
		ownerName?: string | null;
	} = $props();

	const bytes = $derived(bodyBytes(body));
	const max = $derived(bodyMax(kind));
	const author = $derived.by(() => {
		const by = item?.updated_by_session ?? item?.created_by_session;
		return by ? m.context_page_by_session({ session: by.slice(0, 8) }) : (ownerName ?? m.context_page_by_you());
	});
</script>

<Textarea
	grow
	mono
	resize="none"
	spellcheck={false}
	aria-label={m.context_page_body()}
	placeholder={m.context_page_body_placeholder()}
	bind:value={body}
	data-body
/>
<Text size="xs" tone={bytes > max ? 'danger' : 'faint'} data-bytes>
	{m.context_page_body_meta({ size: formatSize(bytes), max: formatSize(max) })}{#if item}
		· v{item.version} · {m.context_page_updated_by({ who: author })}{/if}
</Text>
{#if kind === 'rule'}
	<Text size="xs" tone="faint">{m.context_page_rule_help()}</Text>
{:else if kind === 'prompt'}
	<Text size="xs" tone="faint">{m.context_page_prompt_vars({ vars: '{{cwd}} · {{name}} · {{topic}}' })}</Text>
{/if}
