<script lang="ts">
	import { Button, Text } from '@dorsk/tsumikit';
	import ContextPicker from '#lib/components/molecules/ContextPicker.svelte';
	import { shownTitle } from '#lib/components/molecules/context.logic.ts';
	import { newerVersion, useAttachContext, useContextItems } from '#lib/queries/index.ts';
	import type { SessionContextResponse } from '@bindings/SessionContextResponse';
	import type { ContextSource } from '@bindings/ContextSource';
	import { errMessage } from '#lib/api.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		sessionId,
		attached,
		canAttach
	}: {
		sessionId: string;
		attached: SessionContextResponse | undefined;
		canAttach: boolean;
	} = $props();

	const SOURCE: Record<ContextSource, () => string> = {
		all_machines: m.context_chip_source_all_machines,
		this_machine: m.context_chip_source_this_machine,
		attached: m.context_chip_source_attached
	};

	const items = useContextItems(() => canAttach);
	const attach = useAttachContext();
	const memories = $derived((items.data ?? []).filter((i) => i.enabled && i.kind === 'memory'));
	let picks = $state<string[]>([]);
	let busy = $state(false);

	async function submit() {
		if (!picks.length || busy) return;
		busy = true;
		try {
			const res = await attach(sessionId, picks);
			if (res.attached.length)
				toasts.ok(m.conversation_context_attached({ names: res.attached.join(', ') }));
			if (res.unknown.length)
				toasts.error(m.conversation_context_unknown({ names: res.unknown.join(', ') }));
			picks = [];
		} catch (e) {
			toasts.error(m.conversation_context_attach_failed({ error: errMessage(e) }));
		} finally {
			busy = false;
		}
	}
</script>

<div class="panel">
	<Text size="xs" tone="faint" data-part="all-machines-note">{m.context_chip_all_machines_note()}</Text>
	{#each [{ title: m.conversation_context_rules(), rows: attached?.rules ?? [] }, { title: m.conversation_context_memories(), rows: attached?.memories ?? [] }] as group (group.title)}
		<div class="group">
			<Text size="xs" weight="medium">{group.title}</Text>
			{#if group.rows.length}
				<ul>
					{#each group.rows as r (r.id)}
						{@const newer = newerVersion(r, items.data)}
						<li>
							<span class="title">{shownTitle(r)}</span>
							<span class="version">v{r.version}</span>
							{#if r.source}
								<span class="source" data-part="source" data-source={r.source}
									>{SOURCE[r.source]()}</span
								>
							{/if}
							{#if newer !== null}
								<span class="newer" data-part="newer"
									>{m.conversation_context_newer({ version: newer })}</span
								>
							{/if}
						</li>
					{/each}
				</ul>
			{:else}
				<Text size="xs" tone="faint">{m.conversation_context_none()}</Text>
			{/if}
		</div>
	{/each}
	{#if attached?.dropped?.length}
		<div class="group" data-part="left-out">
			<Text size="xs" weight="medium" tone="warn">{m.conversation_context_left_out()}</Text>
			<ul>
				{#each attached.dropped as r (r.id)}
					<li>{shownTitle(r)}</li>
				{/each}
			</ul>
		</div>
	{/if}
	{#if canAttach}
		<div class="group">
			<Text size="xs" weight="medium">{m.conversation_context_attach()}</Text>
			<ContextPicker
				items={memories}
				bind:value={picks}
				label={m.conversation_context_attach()}
				placement="top-start"
			/>
			<Button size="sm" variant="primary" disabled={busy || !picks.length} onclick={submit}
				>{m.conversation_context_attach_btn({ count: picks.length })}</Button
			>
		</div>
	{/if}
</div>

<style>
	.panel {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
		min-width: 0;
		padding: var(--sp-2);
	}
	.group {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		min-width: 0;
	}
	ul {
		margin: 0;
		padding-left: var(--sp-4);
		font-size: var(--fs-sm);
	}
	li {
		overflow-wrap: anywhere;
	}
	.version,
	.source {
		color: var(--text-faint);
	}
	.newer {
		color: var(--warn);
	}
	.source::before,
	.newer::before {
		content: '· ';
	}
</style>
