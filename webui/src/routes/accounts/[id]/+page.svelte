<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { useAccounts, useAccountActions, useMe, useUsers } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { Breadcrumb, Button, ConfirmModal, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import AccountEditorModal from '#lib/components/organisms/accounts/AccountEditorModal.svelte';
	import {
		availableKinds,
		canEditProvider,
		ownsAccount
	} from '#lib/components/organisms/accounts/account-editor.logic.ts';
	import {
		ACCOUNTS_HREF,
		accountCrumbs
	} from '#lib/components/organisms/accounts/account-page/account-nav.logic.ts';
	import AccountIdentity from '#lib/components/organisms/accounts/account-page/AccountIdentity.svelte';
	import AccountSettingsSummary from '#lib/components/organisms/accounts/account-page/AccountSettingsSummary.svelte';
	import ProviderRow from '#lib/components/organisms/accounts/account-page/ProviderRow.svelte';
	import DangerSection from '#lib/components/organisms/accounts/account-page/DangerSection.svelte';

	const accounts = useAccounts();
	const actions = useAccountActions();
	const me = useMe();
	const isAdmin = $derived(me.data?.role === 'admin');
	const users = useUsers(() => isAdmin);
	const activeUsers = $derived((users.data ?? []).filter((u) => !u.revoked_at));

	const id = $derived(page.params.id ?? '');
	const rows = $derived(accounts.data ?? []);
	const account = $derived(rows.find((a) => a.id === id));
	const owner = $derived(activeUsers.find((u) => u.id === account?.user_id)?.name ?? null);
	const owned = $derived(!!account && ownsAccount(account, me.data));
	const managed = $derived(
		!!account && account.providers.length > 0 && account.providers.every((p) => p.managed)
	);
	const crumbs = $derived(
		accountCrumbs(id, { accounts: m.accounts_title(), account: account?.name ?? m.common_loading() })
	);

	$effect(() => {
		if (account && me.data && !owned) goto(ACCOUNTS_HREF, { replaceState: true });
	});

	let editor = $state<AccountEditorModal>();

	let confirmingDelete = $state(false);
	function removeAccount() {
		if (!account || !owned) return;
		actions
			.remove(account.id)
			.then(() => {
				toasts.ok(m.accounts_deleted());
				goto(ACCOUNTS_HREF);
			})
			.catch((e: Error) => toasts.error(e.message));
	}
</script>

<div class="page">
	<Breadcrumb items={crumbs} />

	{#if account && owned}
		<AccountIdentity {account} {owner} {owned} />

		<SettingGroup title={m.account_section_providers()}>
			<div data-usage-group>
				{#each account.providers as p (p.id)}
					<ProviderRow
						provider={p}
						canManage={canEditProvider(p, owned) && !managed}
						onreauth={() => editor?.reauth(account, p)}
					/>
				{:else}
					<div class="empty"><Text tone="faint" size="sm">{m.accounts_no_credentials()}</Text></div>
				{/each}
			</div>
			{#if !managed && availableKinds(account).length > 0}
				<div class="add">
					<Button size="sm" variant="link" onclick={() => editor?.openAddProvider(account)}>
						{m.accounts_add_provider()}
					</Button>
				</div>
			{/if}
		</SettingGroup>

		<AccountSettingsSummary {account} {managed} />
		<DangerSection {account} disabled={managed} ondelete={() => (confirmingDelete = true)} />
	{:else if accounts.isLoading || account}
		<Text tone="faint">{m.common_loading()}</Text>
	{:else}
		<Text tone="faint">{m.account_not_found()}</Text>
	{/if}
</div>

<AccountEditorModal bind:this={editor} {rows} {isAdmin} {activeUsers} />

{#if account && owned}
	<ConfirmModal
		bind:open={confirmingDelete}
		tone="danger"
		title={m.accounts_delete_account()}
		message={m.accounts_confirm_delete_account({ name: account.name })}
		confirmLabel={m.accounts_delete_account()}
		cancelLabel={m.common_cancel()}
		onconfirm={removeAccount}
	/>
{/if}

<style>
	.page {
		display: flex;
		flex-direction: column;
		gap: var(--sp-4);
	}
	.empty,
	.add {
		padding: var(--sp-3) var(--sp-4);
	}
	.add {
		border-top: 1px solid var(--border);
	}
</style>
