<script lang="ts">
	// The session's workflow-guard step as its pod reports it, with a request
	// to move. The pod's guard decides; this only shows the mirror and asks.
	import type { GuardStepState } from '@bindings/GuardStepState';
	import { Badge, Icon } from '@dorsk/tsumikit';
	import { refusedCount } from '#lib/guardRefusals.ts';
	import { stepLabel, toolsText } from '#lib/guardStep.ts';
	import GuardStepMove from './GuardStepMove.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let {
		step,
		disabled = false,
		compact = false,
		ontransition,
		onrefusals
	}: {
		step: GuardStepState;
		/** No control: an archived session, or a request already in flight. */
		disabled?: boolean;
		/** Only the step's number and the count; the rest is in what it opens. */
		compact?: boolean;
		ontransition?: (step: string) => void | Promise<void>;
		/** Opens the list of what the guard refused. */
		onrefusals?: () => void;
	} = $props();

	const exited = $derived(step.step < 0);
	const label = $derived(exited ? m.guard_step_exited() : stepLabel(step));
	const tools = $derived(toolsText(step));
	const hint = $derived(
		[
			m.guard_step_title({ allowed: step.allowed || '—', disallowed: step.disallowed || '—' }),
			tools?.hint
		]
			.filter(Boolean)
			.join('\n')
	);
	const movable = $derived(!exited && !!ontransition);
	const refused = $derived(onrefusals ? refusedCount(step.calls) : 0);
	const count = $derived(
		step.calls?.binds
			? m.guard_refused_count_binds({ count: refused })
			: m.guard_refused_count_watches({ count: refused })
	);
	const loose = $derived(!!tools && (step.tools === 'watches' || step.tools === 'unchecked'));
</script>

{#snippet chip()}
	<Badge tone={exited ? 'muted' : loose ? 'warn' : 'info'} mono style="display:inline-flex;align-items:center;gap:var(--sp-1);min-width:0;max-width:100%">
		{#if compact}
			<span>⛨ {exited ? m.guard_step_exited_short() : step.step}</span>
			{#if refused > 0}<span class="count">{refused}</span>{/if}
			<Icon name="chevron-down" size={12} />
		{:else if refused > 0}
			<!-- tsumikit-lint-ignore no-raw-control -- two lines of text inside a badge; Button chrome does not fit -->
			<button type="button" class="text list" data-journey="guard-refused" onclick={onrefusals}>
				<span class="label">⛨ {label}</span>
				<span class="tools"
					>{#if tools && step.tools === 'unchecked'}{tools.text} · {/if}{count}<Icon name="chevron-down" size={12} /></span
				>
			</button>
		{:else}
			<span class="text">
				<span class="label">⛨ {label}</span>
				{#if tools}<span class="tools">{tools.text}</span>{/if}
			</span>
		{/if}
		{#if !compact && !exited && ontransition}<GuardStepMove {step} {disabled} embedded {ontransition} />{/if}
	</Badge>
{/snippet}

<span class="guard" class:compact data-journey="head-guard" title={hint}>
	{#if compact}
		<!-- tsumikit-lint-ignore no-raw-control -- a badge with a larger hit box; Button chrome does not fit -->
		<button
			type="button"
			class="open"
			data-journey="guard-refused"
			aria-label={[label, tools?.text, refused > 0 && count].filter(Boolean).join(', ')}
			onclick={onrefusals}>{@render chip()}</button
		>
	{:else}
		{@render chip()}
	{/if}
</span>

<style>
	.guard {
		display: inline-flex;
		flex: 0 1 auto;
		min-width: 0;
	}
	.text {
		display: flex;
		flex-direction: column;
		min-width: 0;
		line-height: 1.2;
	}
	.list {
		position: relative;
		justify-content: center;
		margin: 0;
		padding: var(--sp-0-5) 0;
		border: 0;
		background: none;
		font: inherit;
		line-height: 1.2;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.list::before {
		content: '';
		position: absolute;
		inset: calc(-1 * var(--sp-2));
		inset-inline-end: 0;
	}
	.list .tools {
		color: var(--warn);
	}
	.tools {
		font-size: 0.85em;
		white-space: nowrap;
	}
	.compact {
		flex: none;
	}
	.open {
		position: relative;
		display: inline-flex;
		margin: 0;
		padding: 0;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		cursor: pointer;
	}
	/* Down rather than up: above it is the session's title. */
	.open::before {
		content: '';
		position: absolute;
		inset: calc(-1 * var(--sp-1)) calc(-1 * var(--sp-1)) calc(-1 * var(--sp-4));
	}
	.count {
		font-weight: var(--fw-semibold);
		color: var(--warn);
	}
	@media (pointer: coarse) {
		.list {
			min-height: 2.75rem;
		}
	}
	.label {
		min-width: 0;
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}
</style>
