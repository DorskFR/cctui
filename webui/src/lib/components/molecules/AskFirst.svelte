<script lang="ts">
	import { ConfirmModal } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	type Question = { title: string; message?: string; label: string; run: () => void };
	let question = $state<Question | null>(null);
	let open = $state(false);

	/** Runs `run` only once the user confirms. */
	export function ask(q: Question) {
		question = q;
		open = true;
	}
</script>

{#if question}
	<ConfirmModal
		bind:open
		tone="danger"
		title={question.title}
		message={question.message}
		confirmLabel={question.label}
		cancelLabel={m.common_cancel()}
		onconfirm={question.run}
	/>
{/if}
