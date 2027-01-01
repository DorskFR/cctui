<script lang="ts">
	import { renderMarkdown } from '#lib/markdown.ts';
	import type { PermReq } from '#lib/ws.svelte.ts';
	import { Badge, Button, Card, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { toasts } from '#lib/toast.svelte.ts';
	import { answerGuard } from './conversation/answerGuard';

	let {
		req,
		onrespond
	}: {
		req: PermReq;
		onrespond: (rid: string, allow: boolean, optionId?: string) => void;
	} = $props();

	let text = $state<HTMLElement>();
	let whole = $state(false);
	const unread = {
		text: () => text,
		open: () => {
			whole = true;
			toasts.info(m.permission_read_first());
		}
	};

	const options = $derived(req.options ?? []);
	const allows = (kind: string) => kind.startsWith('allow');
	const primaryId = $derived(
		(options.find((o) => o.kind === 'allow_once') ?? options.find((o) => allows(o.kind)))?.option_id
	);
	const variant = (o: { option_id: string; kind: string }): 'primary' | 'default' | 'ghost' =>
		o.option_id === primaryId ? 'primary' : allows(o.kind) ? 'default' : 'ghost';

	// ExitPlanMode fallback: the preview is the tool-input JSON with a `.plan`
	// markdown string. Render it as markdown (mirroring PlanCard) instead of a
	// raw code block; fall back to the raw preview if it doesn't parse.
	const planMarkdown = $derived.by(() => {
		if (req.tool_name !== 'ExitPlanMode' || !req.input_preview) return null;
		try {
			const plan = JSON.parse(req.input_preview)?.plan;
			return typeof plan === 'string' ? plan : null;
		} catch {
			return null;
		}
	});
</script>

<div class="guard" use:answerGuard={unread}>
<Card tone="attention" padding="sm" gap="var(--sp-2)">
	<div class="row">
		<Badge tone="warn">{m.permission_badge()}</Badge>
		<Text variant="code" weight="semibold" truncate>{req.tool_name}</Text>
	</div>
	{#if req.description}<Text as="p" tone="muted" size="sm">{req.description}</Text>{/if}
	{#if planMarkdown != null}
		<div class="plan-body md-read" class:whole bind:this={text}>{@html renderMarkdown(planMarkdown)}</div>
	{:else if req.input_preview}<pre class="prev mono" class:whole bind:this={text}>{req.input_preview}</pre>{/if}
	<div class="row acts">
		{#if options.length}
			{#each options as o, i (i)}
				<Button
					variant={variant(o)}
					data-answers={allows(o.kind) ? 'approve' : 'refuse'}
					onclick={() => onrespond(req.request_id, allows(o.kind), o.option_id)}>{o.name || o.kind}</Button
				>
			{/each}
		{:else}
			<Button variant="ghost" data-answers="refuse" onclick={() => onrespond(req.request_id, false)}
				>{m.permission_deny()}</Button
			>
			<Button variant="primary" data-answers="approve" onclick={() => onrespond(req.request_id, true)}
				>{m.permission_allow()}</Button
			>
		{/if}
	</div>
</Card>
</div>

<style>
	.guard {
		display: contents;
	}
	.prev {
		max-height: 8rem;
		overflow-y: auto;
		overflow-x: hidden;
		background: var(--bg);
		border-radius: var(--r-sm);
		padding: var(--sp-2);
		font-size: var(--fs-xs);
		white-space: pre-wrap;
		word-break: break-word;
	}
	.plan-body {
		max-height: 12rem;
		overflow-y: auto;
		overflow-x: hidden;
		background: var(--bg);
		border-radius: var(--r-sm);
		padding: var(--sp-2);
	}
	.whole {
		max-height: none;
	}
	.acts {
		justify-content: flex-end;
		gap: var(--sp-2);
		flex-wrap: wrap;
	}
</style>
