<script lang="ts">
	import { useQueryClient } from '@tanstack/svelte-query';
	import { qk, useAccounts, useMe, useSessionBindings } from '#lib/queries/index.ts';
	import ReloginBanner from './ReloginBanner.svelte';
	import { reloginState } from './relogin.logic';

	let { sessionId, working }: { sessionId: string; working: boolean } = $props();

	const bindings = useSessionBindings(() => sessionId);
	const accounts = useAccounts(() => (bindings.data?.length ?? 0) > 0);
	const me = useMe();
	const qc = useQueryClient();

	const relogin = $derived(
		reloginState(bindings.data ?? [], accounts.data ?? [], me.data?.user_id)
	);

	// The account is flagged the moment the provider refuses it, which ends the
	// turn: re-read it then, at most once per window, rather than polling.
	const REFRESH_EVERY_MS = 30_000;
	let wasWorking = false;
	let lastRefresh = 0;
	$effect(() => {
		const now = working;
		if (wasWorking && !now && Date.now() - lastRefresh > REFRESH_EVERY_MS) {
			lastRefresh = Date.now();
			void qc.invalidateQueries({ queryKey: qk.accounts });
		}
		wasWorking = now;
	});
</script>

{#if relogin}
	<ReloginBanner {relogin} />
{/if}
