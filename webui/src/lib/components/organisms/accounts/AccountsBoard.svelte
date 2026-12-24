<script lang="ts">
	import FirstRunChecklist from '#lib/components/molecules/FirstRunChecklist.svelte';
	import type { Snippet } from 'svelte';
	import type { AccountPoolView } from '@bindings/AccountPoolView';
	import {
		useAccountPoolActions,
		useAccountPoolsUsage,
		useAllAccountsUsage,
		type OAuthAccount
	} from '#lib/queries/index.ts';
	import { Busy } from '#lib/busy.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { EmptyState, Stack } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import NewPoolZone from './NewPoolZone.svelte';
	import PoolEditorModal from './PoolEditorModal.svelte';
	import PoolZone from './PoolZone.svelte';
	import { groupAccounts, membershipAfterMove, newPoolOwner } from './pools.logic';

	let {
		accounts,
		pools,
		loading = false,
		owners = [],
		selfId = null,
		drafting = $bindable(false),
		card
	}: {
		accounts: OAuthAccount[];
		pools: AccountPoolView[];
		loading?: boolean;
		/** Admin only: users a pool may belong to; also labels each pool's owner. */
		owners?: { id: string; name: string }[];
		/** The signed-in user, the default owner of a pool an admin creates empty. */
		selfId?: string | null;
		/** The empty "+ Add pool" zone, first so its name field is in reach on a phone. */
		drafting?: boolean;
		card: Snippet<[OAuthAccount, AccountPoolView | null, (to: AccountPoolView | null) => void]>;
	} = $props();

	const actions = useAccountPoolActions();
	const groups = $derived(groupAccounts(accounts, pools));
	// One request for every pool's aggregate, handed to each zone by id.
	const poolsUsage = useAccountPoolsUsage(() => pools.length > 0);
	const usageOf = (poolId: string) =>
		poolsUsage.data?.find((u) => u.pool_id === poolId) ?? null;
	const accountsUsage = useAllAccountsUsage(() => pools.length > 0);
	const ownerName = (id: string) => owners.find((u) => u.id === id)?.name ?? null;

	let editing = $state<AccountPoolView | null | undefined>(undefined);
	const busy = new Busy();

	async function move(accountId: string, to: AccountPoolView | null) {
		const changes = membershipAfterMove(pools, accountId, to);
		if (changes.length === 0 || busy.on) return;
		await busy.run(async () => {
			await actions.move(changes);
			toasts.ok(m.pools_updated());
		});
	}

	async function createPool(name: string, accountId: string | null) {
		if (busy.on) return;
		await busy.run(async () => {
			const account = accountId ? accounts.find((a) => a.id === accountId) : null;
			if (account) await actions.move(membershipAfterMove(pools, account.id, null));
			await actions.create({
				name,
				strategy: 'headroom',
				failover: false,
				accounts: account ? [account.id] : [],
				user_id: newPoolOwner(owners, account?.user_id, selfId)
			});
			toasts.ok(m.pools_created());
			drafting = false;
		});
	}
</script>

<Stack gap="var(--sp-4)" data-journey="accounts">
	{#if loading}
		<EmptyState loading size="inline" />
	{:else if accounts.length === 0 && !drafting}
		<EmptyState size="inline" title={m.accounts_empty()} />
		<FirstRunChecklist />
	{:else}
		{#if drafting}
			<NewPoolZone {accounts} busy={busy.on} oncreate={createPool} ondiscard={() => (drafting = false)} />
		{/if}
		{#each groups.pooled as g (g.pool.id)}
			<PoolZone
				pool={g.pool}
				{accounts}
				usage={usageOf(g.pool.id)}
				accountUsage={accountsUsage.data ?? null}
				ownerName={ownerName(g.pool.user_id)}
				onedit={() => (editing = g.pool)}
				ondrop={(id) => move(id, g.pool)}
			>
				{#each g.accounts as a (a.id)}
					{@render card(a, g.pool, (to) => move(a.id, to))}
				{/each}
			</PoolZone>
		{/each}
		{#each groups.solo as a (a.id)}
			{@render card(a, null, (to) => move(a.id, to))}
		{/each}
	{/if}
</Stack>

{#if editing !== undefined}
	<PoolEditorModal pool={editing} {accounts} {owners} onclose={() => (editing = undefined)} />
{/if}
