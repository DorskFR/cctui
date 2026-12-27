<script lang="ts">
	// Asks the pod's guard to move to another step; it decides.
	import type { GuardStepState } from '@bindings/GuardStepState';
	import { IconButton, Select } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		step,
		disabled = false,
		embedded = false,
		ontransition
	}: {
		step: GuardStepState;
		disabled?: boolean;
		/** Inside the chip. */
		embedded?: boolean;
		ontransition: (step: string) => void | Promise<void>;
	} = $props();

	const targets = $derived([...step.transitions.map(String), 'exit']);
	let target = $state('');
	$effect(() => {
		if (!targets.includes(target)) target = targets[0] ?? '';
	});
</script>

<Select
	variant={embedded ? 'embedded' : undefined}
	width="auto"
	size={embedded ? 'sm' : undefined}
	chevron={!embedded}
	bind:value={target}
	{disabled}
	aria-label={m.guard_step_target_aria()}
>
	{#each targets as t (t)}
		<option value={t}>{t === 'exit' ? m.guard_step_exit_option() : m.guard_step_step_option({ step: t })}</option>
	{/each}
</Select>
<IconButton
	chip={embedded}
	variant="default"
	icon="arrow-right"
	label={m.guard_step_go()}
	title={m.guard_step_go_title()}
	{disabled}
	onclick={() => target && void ontransition(target)}
/>
