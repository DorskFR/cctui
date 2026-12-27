<script lang="ts">
	import { Text } from '@dorsk/tsumikit';
	import AdapterIcon from '#lib/components/atoms/AdapterIcon.svelte';
	import AccountAvatar from '#lib/components/molecules/AccountAvatar.svelte';
	import ResetSoonChip from '#lib/components/molecules/ResetSoonChip.svelte';
	import UsageBars from '#lib/components/molecules/UsageBars.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { providerLabel } from '#lib/providers.ts';
	import { useAccounts, useMe, useRedirectChips } from '#lib/queries/index.ts';
	import { useUsageGauge } from '#lib/stats/accounts.svelte.ts';

	const accounts = useAccounts();
	const gauge = useUsageGauge('all');
	const me = useMe();
	const chips = useRedirectChips();
	const rows = $derived(accounts.data ?? []);
	const usageOf = (providerId: string) => gauge.rows.find((r) => r.entry.providerId === providerId)?.usage ?? [];
</script>

{#if accounts.isLoading}
	<Text tone="faint" size="sm">{m.common_loading()}</Text>
{:else if rows.length === 0}
	<Text tone="faint" size="sm">{m.stats_dock_no_accounts()}</Text>
{:else}
	<div class="list" data-journey="account-usage">
		{#each rows as a (a.id)}
			<article class="card" data-usage-group>
				<header class="head">
					<AccountAvatar emoji={a.emoji} name={a.name} id={a.id} size={20} decorative />
					<Text size="sm" weight="semibold" truncate title={a.name}>{a.name}</Text>
					{#if a.user_name && me.data && a.user_id !== me.data.user_id}
						<Text size="xs" tone="faint" truncate>{m.accounts_owner_meta({ owner: a.user_name })}</Text>
					{/if}
				</header>
				{#each chips.chipsFor(a.id) as r (r.id)}
					<Text size="xs" tone="muted">{r.family} {m.accounts_redirect_to({ target: r.targetName })}</Text>
				{/each}
				{#each a.providers as p (p.id)}
					<section class="provider">
						<div class="head">
							<AdapterIcon provider={p.provider} size={14} />
							<Text size="xs" tone="muted">{providerLabel(p.provider)}</Text>
							<span class="end"
								><ResetSoonChip rows={usageOf(p.id)} quiet /></span
							>
						</div>
						{#if p.needs_reauth}
							<Text size="xs" tone="danger">{m.providers_credential_rejected()}</Text>
						{/if}
						<UsageBars id={p.id} provider={p.provider} softLimits={p.soft_limits} />
					</section>
				{/each}
			</article>
		{/each}
	</div>
{/if}

<style>
	.list {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
	/* The dock is itself --bg-elevated: one step up makes the card stand off it. */
	.card {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
		padding: var(--sp-2) var(--sp-3);
		border-radius: var(--r-lg);
		background: var(--bg-elevated-2);
	}
	.provider {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.head {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.end {
		display: flex;
		margin-left: auto;
	}
</style>
