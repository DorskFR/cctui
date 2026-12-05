<script lang="ts">
	import { ConfirmModal } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let { answer }: { answer: ((confirmed: boolean) => void) | null } = $props();
</script>

{#if answer}
	<ConfirmModal
		open
		tone="danger"
		title={m.spawn_sharing_title()}
		message={m.spawn_sharing_message()}
		confirmLabel={m.spawn_sharing_confirm()}
		cancelLabel={m.common_cancel()}
		onconfirm={() => answer?.(true)}
		oncancel={() => answer?.(false)}
	/>
{/if}
