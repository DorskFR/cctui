<script lang="ts">
	import type { AccountProvider } from '#lib/queries/index.ts';
	import UsageBars from '#lib/components/molecules/UsageBars.svelte';
	import AdapterIcon from '#lib/components/atoms/AdapterIcon.svelte';
	import { Button, Icon, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { providerLabel } from '#lib/providers.ts';
	import { providerHref } from './account-nav.logic';
	import { modelSummary } from './summary.logic';

	let {
		provider,
		canManage = false,
		onreauth
	}: { provider: AccountProvider; canManage?: boolean; onreauth?: () => void } = $props();

	const p = $derived(provider);
	const label = $derived(providerLabel(p.provider));
	const models = $derived(p.managed ? m.providers_managed() : modelSummary(p));
	const native = $derived(p.provider === 'anthropic' || p.provider === 'openai');
</script>

<div class="row" data-journey="account-provider-row" data-journey-key={p.provider}>
	<a class="link" href={providerHref(p.account_id, p.id)} aria-label={m.account_page_open_provider({ provider: label })}>
		<span class="mark"><AdapterIcon provider={p.provider} size={18} /></span>
		<Text as="span" size="sm" weight="semibold">{label}</Text>
		{#if models}
			<span class="models" title={models}><Text as="span" tone="faint" size="xs">{models}</Text></span>
		{/if}
		<span class="spacer"></span>
		<span class="chev"><Icon name="chevron-right" size={16} /></span>
	</a>
	{#if p.needs_reauth}
		<div class="reauth" title={p.last_auth_error ?? undefined}>
			<Text as="span" size="xs">{m.providers_credential_rejected()}</Text>
			{#if canManage && native}
				<Button size="sm" variant="primary" onclick={onreauth}>{m.providers_reauthenticate()}</Button>
			{/if}
		</div>
	{/if}
	<UsageBars id={p.id} provider={p.provider} softLimits={p.soft_limits} />
</div>

<style>
	.row {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		padding: var(--sp-3) var(--sp-4);
		border-top: 1px solid var(--border);
		min-width: 0;
	}
	.row:first-child {
		border-top: 0;
	}
	.link {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		min-height: var(--touch-target, 2.75rem);
		margin: calc(-1 * var(--sp-2)) 0;
		color: inherit;
		text-decoration: none;
	}
	.chev {
		display: inline-flex;
		flex: none;
	}
	.link:hover .chev,
	.link:focus-visible .chev {
		color: var(--accent);
	}
	.mark {
		display: inline-flex;
		flex: none;
	}
	.models {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.spacer {
		flex: 1;
	}
	.reauth {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--sp-2);
		padding: var(--sp-1) var(--sp-2);
		border-radius: var(--r-sm);
		background: color-mix(in srgb, var(--danger) 12%, transparent);
		color: var(--danger);
	}
</style>
