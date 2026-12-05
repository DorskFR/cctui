<script lang="ts">
	import { Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let { machine }: { machine: string } = $props();
</script>

<div class="offline" role="status" data-testid="machine-offline">
	<Text tone="warn" size="sm">{m.composer_followup_machine_offline({ machine })}</Text>
</div>

<style>
	.offline {
		min-width: 0;
		overflow-wrap: anywhere;
	}
</style>
