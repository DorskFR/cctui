<script lang="ts">
	import { Button, Callout, Text } from '@dorsk/tsumikit';
	import { accountHref } from '#lib/components/organisms/accounts/account-page/account-nav.logic.ts';
	import { m } from '#lib/paraglide/messages.js';
	import type { ReloginState } from './relogin.logic';

	let { relogin }: { relogin: ReloginState } = $props();
</script>

{#snippet openAccount()}
	<Button
		as="a"
		size="sm"
		variant="primary"
		href={accountHref(relogin.accountId)}
		data-testid="relogin-open-account"
	>
		{m.relogin_open_account()}
	</Button>
{/snippet}

<Callout
	tone="danger"
	icon="alert"
	data-testid="relogin-banner"
	title={m.relogin_title({ provider: relogin.provider, account: relogin.accountName })}
	actions={relogin.owner ? openAccount : undefined}
>
	{#if relogin.cause}
		<Text as="p" size="sm" data-testid="relogin-cause">{m.relogin_cause({ cause: relogin.cause })}</Text>
	{/if}
	<Text as="p" size="sm" data-testid="relogin-hint">
		{relogin.owner
			? m.relogin_owner_hint()
			: relogin.ownerName
				? m.relogin_ask_owner({ owner: relogin.ownerName })
				: m.relogin_ask_owner_unknown()}
	</Text>
</Callout>
