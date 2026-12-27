<script lang="ts">
	import { Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let { given }: { given?: string | null } = $props();
</script>

{#if given === 'ask' || given === 'auto'}
	<details class="notice" data-testid="mode-notice">
		<summary>
			<Text as="span" tone="faint" size="xs">
				{given === 'ask' ? m.mode_notice_ask() : m.mode_notice_auto()}
			</Text>
		</summary>
		<Text as="p" tone="faint" size="xs">{m.mode_notice_more()}</Text>
	</details>
{/if}

<style>
	.notice {
		padding: 0 var(--sp-3);
		flex: none;
	}
	summary {
		cursor: pointer;
	}
</style>
