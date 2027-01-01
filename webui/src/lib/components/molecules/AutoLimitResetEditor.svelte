<script lang="ts">
	import { Switch, Text } from '@dorsk/tsumikit';
	import { SLOT } from '#lib/components/atoms/InlineCode.svelte';
	import NumberInText from '#lib/components/molecules/NumberInText.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import type { AutoLimitReset } from '#lib/components/organisms/accounts/provider-drawer/auto-limit-reset.logic.ts';

	let {
		value = $bindable(),
		family
	}: {
		value: AutoLimitReset;
		family: 'openai' | 'anthropic';
	} = $props();
	const idBase = $derived(`auto-limit-reset-${family}`);
</script>

<div class="auto-reset">
	<div class="line">
		<Switch
			bind:checked={() => value.enabled, (v) => (value = { ...value, enabled: v })}
			label={m.auto_limit_reset_enabled()}
			labelVisible
			size="sm"
		/>
	</div>
	<div class="knobs">
		<NumberInText
			id="{idBase}-used"
			text={m.auto_limit_reset_used({ percent: SLOT })}
			min="0"
			max="100"
			step="1"
			disabled={!value.enabled}
			bind:value={value.week_used_pct}
		/>
		<NumberInText
			id="{idBase}-left"
			text={m.auto_limit_reset_left({ days: value.week_days_left ?? 0, field: SLOT })}
			min="0"
			max="6"
			step="1"
			disabled={!value.enabled}
			bind:value={value.week_days_left}
		/>
	</div>
	<Text as="p" tone="faint" size="xs">{m.auto_limit_reset_help()}</Text>
</div>

<style>
	.auto-reset {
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
	.knobs {
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-2);
	}
</style>
