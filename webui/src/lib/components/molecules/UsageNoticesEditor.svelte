<script lang="ts">
	import { Switch, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { SLOT } from '#lib/components/atoms/InlineCode.svelte';
	import NumberInText from '#lib/components/molecules/NumberInText.svelte';
	import type { UsageNotices } from '#lib/queries/index.ts';

	let { value = $bindable({ enabled: false, step_pct: 10 }) }: { value: UsageNotices } = $props();
	const stepId = 'usage-notices-step';
</script>

<div class="usage-notices">
	<div class="line">
		<Switch
			bind:checked={() => value.enabled, (v) => (value = { ...value, enabled: v })}
			label={m.usage_notices_enabled()}
			labelVisible
			size="sm"
		/>
	</div>
	<div class="line">
		<NumberInText
			id={stepId}
			text={m.usage_notices_step({ field: SLOT })}
			min="1"
			max="100"
			step="1"
			disabled={!value.enabled}
			bind:value={value.step_pct}
		/>
	</div>
	<Text as="p" tone="faint" size="xs">{m.usage_notices_help()}</Text>
</div>

<style>
	.usage-notices {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		padding-top: var(--sp-2);
		border-top: 1px solid var(--border);
	}
	.line {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
</style>
