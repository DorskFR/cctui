<script lang="ts">
	import { goto } from '$app/navigation';
	import {
		useAccounts,
		useAccountActions,
		useAccountPools,
		useMe,
		useRedirectChips,
		useRedirectActions,
		useUsers,
		type OAuthAccount
	} from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import AccountCard from '#lib/components/organisms/AccountCard.svelte';
	import AccountsBoard from './AccountsBoard.svelte';
	import AccountEditorModal from './AccountEditorModal.svelte';
	import { availableKinds, ownsAccount } from './account-editor.logic';
	import { accountHref, providerHref } from './account-page/account-nav.logic';
	import { Button, ConfirmModal } from '@dorsk/tsumikit';
	import PageHead from '#lib/components/molecules/PageHead.svelte';
	import { m } from '#lib/paraglide/messages.js';

	const accounts = useAccounts();
	const pools = useAccountPools();
	const actions = useAccountActions();
	const redirectChips = useRedirectChips();
	const redirectActions = useRedirectActions();
	const me = useMe();
	const isAdmin = $derived(me.data?.role === 'admin');
	const users = useUsers(() => isAdmin);
	const activeUsers = $derived((users.data ?? []).filter((u) => !u.revoked_at));
	const guard = (p: Promise<unknown>) => p.catch((e: Error) => toasts.error(e.message));

	const rows = $derived([...(accounts.data ?? [])]);
	const poolList = $derived(pools.data ?? []);
	const sharing = $derived(hasFeature('account_sharing'));

	let drafting = $state(false);
	let editor = $state<AccountEditorModal>();

	const redirectsFor = (accountId: string) => redirectChips.chipsFor(accountId);
	const redirectTargetsFor = (acct: OAuthAccount) =>
		rows
			.filter((t) => t.id !== acct.id)
			.map((t) => ({ id: t.id, name: t.name, families: t.providers.map((p) => p.family) }))
			.filter((t) => t.families.length > 0);
	const setRedirect = (
		acct: OAuthAccount,
		targetId: string,
		untilHours: number | null,
		families: string[]
	) => {
		const until =
			untilHours === null ? null : new Date(Date.now() + untilHours * 3_600_000).toISOString();
		guard(
			Promise.all(
				families.map((family) =>
					redirectActions.put(acct.id, {
						to_account: targetId,
						family,
						until,
						user_id: isAdmin ? acct.user_id : null
					})
				)
			)
		);
	};
	const clearRedirect = (ruleId: string) => guard(redirectActions.remove(ruleId));

	let deleting = $state<OAuthAccount | null>(null);
	let confirmingDelete = $state(false);
	function removeAccount(a: OAuthAccount) {
		if (!ownsAccount(a, me.data)) return;
		deleting = a;
		confirmingDelete = true;
	}
	function deleteAccount() {
		const a = deleting;
		if (a && ownsAccount(a, me.data)) guard(actions.remove(a.id).then(() => toasts.ok(m.accounts_deleted())));
	}


	const isManaged = (a: OAuthAccount) => a.providers.length > 0 && a.providers.every((p) => p.managed);
</script>

<div class="panel">
	<PageHead title={m.accounts_title()}>
		{#if sharing}
			<Button data-journey="new-pool" onclick={() => (drafting = true)} disabled={drafting}>{m.accounts_add_pool()}</Button>
		{/if}
		<Button variant="primary" data-journey="new-account" onclick={() => editor?.openCreate()}>
			{m.accounts_new_account()}
		</Button>
	</PageHead>

	<AccountsBoard
		accounts={rows}
		pools={poolList}
		loading={accounts.isLoading}
		owners={isAdmin ? activeUsers : []}
		selfId={me.data?.user_id ?? null}
		bind:drafting
	>
		{#snippet card(a, pool, onmovepool)}
			<AccountCard
				account={a}
				{pool}
				pools={poolList}
				enabled
				managed={isManaged(a)}
				owned={ownsAccount(a, me.data)}
				canAddProvider={!isManaged(a) && ownsAccount(a, me.data) && availableKinds(a).length > 0}
				canShare={sharing && !isManaged(a) && ownsAccount(a, me.data)}
				showOwner={isAdmin}
				redirects={redirectsFor(a.id)}
				redirectTargets={redirectTargetsFor(a)}
				onsetredirect={(targetId, untilHours, families) =>
					setRedirect(a, targetId, untilHours, families)}
				onclearredirect={clearRedirect}
				onmovepool={sharing ? onmovepool : undefined}
				onedit={() => goto(accountHref(a.id))}
				onremove={() => removeAccount(a)}
				onaddprovider={() => editor?.openAddProvider(a)}
				oneditprovider={(p) => goto(providerHref(a.id, p.id))}
				onreauthprovider={(p) => editor?.reauth(a, p)}
			/>
		{/snippet}
	</AccountsBoard>
</div>

<AccountEditorModal
	bind:this={editor}
	{rows}
	{isAdmin}
	{activeUsers}
	selfId={me.data?.user_id ?? null}
/>

{#if deleting}
	<ConfirmModal
		bind:open={confirmingDelete}
		tone="danger"
		title={m.accounts_delete_account()}
		message={m.accounts_confirm_delete_account({ name: deleting.name })}
		confirmLabel={m.accounts_delete_account()}
		cancelLabel={m.common_cancel()}
		onconfirm={deleteAccount}
	/>
{/if}

<style>
	.panel {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
</style>
