<script lang="ts">
	import type { PermReq } from '#lib/ws.svelte.ts';
	import { Badge, Button, Card, ConfirmModal, Text } from '@dorsk/tsumikit';
	import InlineCode, { SLOT } from '#lib/components/atoms/InlineCode.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { answerGuard } from './conversation/answerGuard';
	import { trustCovers, trustCwd } from './trustCard.ts';

	let {
		req,
		onrespond,
		onopenterminal
	}: {
		req: PermReq;
		/** Returns `false` when the answer could not be sent. */
		onrespond: (rid: string, allow: boolean, optionId?: string) => unknown;
		onopenterminal?: () => void;
	} = $props();

	const COVERS = {
		repository: m.trust_covers_repository,
		repository_and_home: m.trust_covers_repository_and_home,
		worktrees: m.trust_covers_worktrees
	};

	const cwd = $derived(trustCwd(req));
	const covers = $derived(trustCovers(req));
	let confirmCancel = $state(false);
	let answered = $state(false);

	function answer(allow: boolean) {
		answered = onrespond(req.request_id, allow, allow ? 'trust' : 'cancel') !== false;
	}
</script>

<div class="guard" use:answerGuard>
<Card tone="attention" padding="sm" gap="var(--sp-2)" data-testid="trust-card">
	<div class="row">
		<Badge tone="warn">{m.trust_badge()}</Badge>
	</div>
	<Text as="p" weight="semibold">
		{#if cwd}
			<InlineCode text={m.trust_question({ cwd: SLOT })} code={cwd} />
		{:else}
			{m.trust_question_unknown()}
		{/if}
	</Text>
	{#if covers}
		<Text as="p">{COVERS[covers]()}</Text>
	{/if}
	<Text as="p" tone="muted" size="sm">{m.trust_help()}</Text>
	<div class="row acts">
		{#if onopenterminal}
			<Button variant="ghost" onclick={onopenterminal}>{m.trust_open_terminal()}</Button>
		{/if}
		<Button disabled={answered} onclick={() => (confirmCancel = true)}>{m.common_cancel()}</Button>
		<Button variant="primary" disabled={answered} data-answers="approve" onclick={() => answer(true)}
			>{m.trust_accept()}</Button
		>
	</div>
</Card>
</div>

<ConfirmModal
	bind:open={confirmCancel}
	tone="danger"
	title={m.trust_cancel_title()}
	message={m.trust_cancel_message()}
	confirmLabel={m.trust_cancel_confirm()}
	cancelLabel={m.common_cancel()}
	onconfirm={() => answer(false)}
/>

<style>
	.guard {
		display: contents;
	}
	.row {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
	}
	.acts {
		justify-content: flex-end;
		flex-wrap: wrap;
	}
</style>
