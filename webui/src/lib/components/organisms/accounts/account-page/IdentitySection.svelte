<script lang="ts">
	import { untrack } from 'svelte';
	import { errMessage } from '#lib/api.ts';
	import { useAccountActions, type OAuthAccount, type UpdateAccount } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { isValidAccountEmoji } from '#lib/components/molecules/avatar.ts';
	import SaveBar from '#lib/components/molecules/SaveBar.svelte';
	import { Button, Card, EmojiPicker, Field, Input, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		account,
		owner = null,
		owned = false,
		dirty = $bindable(false)
	}: { account: OAuthAccount; owner?: string | null; owned?: boolean; dirty?: boolean } = $props();

	const actions = useAccountActions();
	// Seeded once: a refetch must not overwrite what the operator is typing.
	let name = $state(untrack(() => account.name));
	let emoji = $state(untrack(() => account.emoji ?? ''));
	// Relative plan size for the pool gauge; the provider only reports
	// percentages, so the operator states the ratio. Kept as a string so a
	// half-typed "0." never snaps back to a number under the cursor.
	let weight = $state(untrack(() => String(account.pool_weight ?? 1)));
	let saving = $state(false);

	const emojiOk = $derived(isValidAccountEmoji(emoji));
	const weightValue = $derived(Number.parseFloat(weight));
	const weightOk = $derived(Number.isFinite(weightValue) && weightValue > 0);
	const weightChanged = $derived(weightOk && weightValue !== (account.pool_weight ?? 1));
	const changed = $derived(
		name !== account.name || emoji !== (account.emoji ?? '') || weightChanged
	);
	$effect(() => {
		dirty = changed;
	});

	function discard() {
		name = account.name;
		emoji = account.emoji ?? '';
		weight = String(account.pool_weight ?? 1);
	}

	async function save() {
		if (!owned) return;
		if (!name.trim()) {
			toasts.error(m.accounts_err_name_required());
			return;
		}
		if (!emojiOk) {
			toasts.error(m.account_emoji_invalid());
			return;
		}
		saving = true;
		try {
			const body: UpdateAccount = { name: name.trim(), emoji: emoji.trim() };
			if (weightChanged) body.pool_weight = weightValue;
			await actions.update(account.id, body);
			toasts.ok(m.accounts_account_updated());
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			saving = false;
		}
	}
</script>

<Card title={m.account_section_identity()} subtitle={m.account_section_identity_help()}>
	<div class="body">
		{#if owned}
			<Field label={m.accounts_field_name()}>
				<Input bind:value={name} placeholder={m.accounts_field_name_placeholder()} />
			</Field>

			<Field label={m.account_emoji_label()}>
				<div class="emoji">
					<EmojiPicker
						value={emoji}
						onselect={(v) => (emoji = v)}
						label={m.emoji_picker_open()}
						searchLabel={m.emoji_picker_search()}
						emptyLabel={m.emoji_picker_empty()}
					/>
					{#if emoji}
						<Button size="sm" variant="ghost" onclick={() => (emoji = '')}>
							{m.account_emoji_clear()}
						</Button>
					{/if}
				</div>
				{#if !emojiOk}
					<Text tone="danger" size="xs">{m.account_emoji_invalid()}</Text>
				{:else}
					<Text tone="faint" size="xs">{m.account_emoji_hint()}</Text>
				{/if}
			</Field>

			{#if hasFeature('account_sharing')}
				<Field label={m.accounts_field_pool_weight()} hint={m.accounts_field_pool_weight_help()}>
					<Input
						type="number"
						min="0.1"
						step="0.1"
						width="6rem"
						bind:value={weight}
						aria-label={m.accounts_field_pool_weight()}
					/>
				</Field>
			{/if}

			{#if owner}
				<Field label={m.accounts_field_owner()}>
					<Text as="div" size="sm">{owner}</Text>
				</Field>
			{/if}

		{:else}
			<Field label={m.accounts_field_name()}>
				<Text as="div" size="sm" data-journey="identity-name">{account.name}</Text>
			</Field>
			<Field label={m.account_emoji_label()}>
				<Text as="div" size="sm">{account.emoji || m.common_none()}</Text>
			</Field>
			{#if hasFeature('account_sharing')}
				<Field label={m.accounts_field_pool_weight()}>
					<Text as="div" size="sm">{account.pool_weight ?? 1}</Text>
				</Field>
			{/if}
			{#if owner}
				<Field label={m.accounts_field_owner()}>
					<Text as="div" size="sm">{owner}</Text>
				</Field>
			{/if}
		{/if}
	</div>
</Card>

{#if owned}
	<SaveBar dirty={changed} {saving} invalid={!name.trim() || !emojiOk} onsave={save} ondiscard={discard} />
{/if}

<style>
	.body {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	.emoji {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		flex-wrap: wrap;
	}
</style>
