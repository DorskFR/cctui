<script lang="ts">
	import { Input, Switch, Text } from '@dorsk/tsumikit';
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
		<label class="knob" for="{idBase}-used">
			<Text as="span" size="xs" tone="muted">{m.auto_limit_reset_used_before()}</Text>
			<Input
				id="{idBase}-used"
				type="number"
				min="0"
				max="100"
				step="1"
				size="sm"
				mono
				width="64px"
				disabled={!value.enabled}
				bind:value={value.week_used_pct}
			/>
			<Text as="span" size="xs" tone="muted">{m.auto_limit_reset_used_after()}</Text>
		</label>
		<label class="knob" for="{idBase}-left">
			<Text as="span" size="xs" tone="muted">{m.auto_limit_reset_left_before()}</Text>
			<Input
				id="{idBase}-left"
				type="number"
				min="0"
				max="6"
				step="1"
				size="sm"
				mono
				width="56px"
				disabled={!value.enabled}
				bind:value={value.week_days_left}
			/>
			<Text as="span" size="xs" tone="muted">
				{m.auto_limit_reset_left_after({ days: value.week_days_left ?? 0 })}
			</Text>
		</label>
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
	.knob {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		white-space: nowrap;
	}
</style>
