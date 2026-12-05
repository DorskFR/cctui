<script lang="ts">
	import type { OAuthAccount } from '#lib/queries/index.ts';
	import { ConfirmModal } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import AccountHeader from './AccountHeader.svelte';
	import IdentitySection from './IdentitySection.svelte';

	let {
		account,
		owner = null,
		owned = false
	}: { account: OAuthAccount; owner?: string | null; owned?: boolean } = $props();

	let editing = $state(false);
	let dirty = $state(false);
	let confirming = $state(false);

	function toggle() {
		if (editing && dirty) confirming = true;
		else editing = !editing;
	}

	function discard() {
		confirming = false;
		dirty = false;
		editing = false;
	}
</script>

<AccountHeader {account} {owner} {owned} {editing} ontoggle={toggle} />

{#if owned && editing}
	<IdentitySection {account} {owner} {owned} bind:dirty />
{/if}

<ConfirmModal
	open={confirming}
	tone="danger"
	title={m.account_page_unsaved_title()}
	confirmLabel={m.account_page_discard()}
	cancelLabel={m.account_page_unsaved_stay()}
	onconfirm={discard}
	oncancel={() => (confirming = false)}
/>
