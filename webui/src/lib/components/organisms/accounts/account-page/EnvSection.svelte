<script lang="ts">
	import { errMessage } from '#lib/api.ts';
	import { useAccountActions, type OAuthAccount, type UpdateAccount } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import FreeFormEnvEditor from '#lib/components/organisms/FreeFormEnvEditor.svelte';
	import { envObject } from '../account-editor.logic';
	import SaveBar from '#lib/components/molecules/SaveBar.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let { account }: { account: OAuthAccount } = $props();

	const actions = useAccountActions();
	let envRows = $state<{ name: string; value: string }[]>([]);
	let replaceEnv = $state(false);
	let envRemove = $state<string[]>([]);
	let saving = $state(false);

	const dirty = $derived(replaceEnv || envRemove.length > 0);

	function discard() {
		envRows = [];
		replaceEnv = false;
		envRemove = [];
	}

	async function save() {
		saving = true;
		try {
			const body: UpdateAccount = {};
			if (replaceEnv) body.env_json = envObject(envRows);
			else if (envRemove.length) body.env_remove = envRemove;
			await actions.update(account.id, body);
			toasts.ok(m.accounts_account_updated());
			discard();
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			saving = false;
		}
	}
</script>

<FreeFormEnvEditor
	bind:envRows
	bind:replaceEnv
	bind:envRemove
	storedNames={account.env_names ?? []}
/>

<SaveBar {dirty} {saving} onsave={save} ondiscard={discard} />
