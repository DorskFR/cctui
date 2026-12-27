<script lang="ts">
	// What the steps of a guarded job refuse, to complete their lists from.
	import type { GuardStepState } from '@bindings/GuardStepState';
	import { Button, Checkbox, Drawer } from '@dorsk/tsumikit';
	import { MediaQuery } from 'svelte/reactivity';
	import GuardRefusalRow from '#lib/components/molecules/GuardRefusalRow.svelte';
	import GuardStepMove from '#lib/components/molecules/GuardStepMove.svelte';
	import { copyText } from '#lib/clipboard.ts';
	import { allowedLines, refusedSteps, type RefusedStep } from '#lib/guardRefusals.ts';
	import { stepLabel, toolsText } from '#lib/guardStep.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		state: guard,
		withStep = false,
		busy = false,
		ontransition,
		onclose
	}: {
		state: GuardStepState;
		/** Says the step and moves it, where the chip has no room to. */
		withStep?: boolean;
		busy?: boolean;
		ontransition?: (step: string) => void | Promise<void>;
		onclose: () => void;
	} = $props();

	const phone = new MediaQuery('(max-width: 47.99rem)');
	const steps = $derived(guard.calls ? refusedSteps(guard.calls) : []);
	let chosen = $state.raw<ReadonlySet<string>>(new Set());
	const lines = $derived(allowedLines(steps, chosen));

	function choose(keys: string[], on: boolean) {
		const next = new Set(chosen);
		for (const key of keys) {
			if (on) next.add(key);
			else next.delete(key);
		}
		chosen = next;
	}

	const heading = (s: RefusedStep) => (s.step < 0 ? m.guard_refused_after_exit() : stepLabel(s));
	const exited = $derived(guard.step < 0);
	const tools = $derived(toolsText(guard));
	const title = $derived(
		steps.length === 0
			? m.guard_sheet_title()
			: guard.calls?.binds
				? m.guard_refused_title_binds()
				: m.guard_refused_title_watches()
	);
</script>

<Drawer
	side={phone.current ? 'bottom' : 'right'}
	width="34rem"
	flush
	{title}
	{onclose}
>
	{#if withStep}
		<div class="now" data-journey="guard-now">
			<span class="words">
				<span class="title">{exited ? m.guard_step_exited() : stepLabel(guard)}</span>
				{#if tools}<span class="of">{tools.text}</span>{/if}
			</span>
			{#if !exited && ontransition}<GuardStepMove step={guard} disabled={busy} {ontransition} />{/if}
		</div>
	{/if}
	<div class="list" data-journey="guard-refusals">
		{#each steps as s (s.step)}
			{@const open = s.rows.filter((r) => r.needs && !r.wide).map((r) => r.key)}
			{@const on = open.filter((key) => chosen.has(key)).length}
			<section>
				<div class="step">
					<span class="box">
						{#if open.length}
							<Checkbox
								size="sm"
								label={heading(s)}
								labelHidden
								checked={on === open.length}
								indeterminate={on > 0 && on < open.length}
								onchange={() => choose(open, on < open.length)}
							/>
						{/if}
					</span>
					<span class="title">{heading(s)}</span>
					<span class="of">{m.guard_refused_of({ refused: s.refused, judged: s.judged })}</span>
				</div>
				<ul>
					{#each s.rows as row (row.key)}
						<GuardRefusalRow {row} chosen={chosen.has(row.key)} onchoose={(yes) => choose([row.key], yes)} />
					{/each}
				</ul>
			</section>
		{:else}
			<p class="none">{m.guard_refused_none()}</p>
		{/each}
	</div>
	{#if steps.length > 0}
	<div class="bar">
		<Button variant="primary" disabled={lines.length === 0} onclick={() => copyText(lines.join('\n\n') + '\n')}>
			{lines.length > 1
				? m.guard_refused_copy_many({ count: lines.length })
				: lines.length === 1
					? m.guard_refused_copy_one()
					: m.guard_refused_copy()}
		</Button>
	</div>
	{/if}
</Drawer>

<style>
	.now {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3) var(--sp-3) var(--sp-4);
		font-size: var(--fs-sm);
	}
	.words {
		display: flex;
		flex-direction: column;
		flex: 1 1 0;
		min-width: 0;
	}
	.none {
		margin: 0;
		padding: var(--sp-3) var(--sp-4) var(--sp-6);
		font-size: var(--fs-sm);
		color: var(--text-muted);
	}
	.step {
		position: sticky;
		top: 0;
		z-index: 1;
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-height: 2rem;
		padding: 0 var(--sp-3) 0 var(--sp-2);
		background: var(--bg-elevated-2);
		font-size: var(--fs-sm);
	}
	.box {
		display: grid;
		place-items: center;
		flex: none;
		width: 1.75rem;
	}
	.title {
		flex: 1 1 auto;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: var(--fw-semibold);
	}
	.of {
		flex: none;
		font-size: var(--fs-xs);
		color: var(--text-muted);
		font-variant-numeric: tabular-nums;
	}
	ul {
		margin: 0;
		padding: var(--sp-1) 0 var(--sp-2);
		list-style: none;
	}
	.bar {
		position: sticky;
		bottom: 0;
		z-index: 1;
		display: flex;
		justify-content: flex-end;
		padding: var(--sp-2) var(--sp-3);
		background: var(--bg-elevated);
	}
	@media (pointer: coarse) {
		.step {
			min-height: 2.75rem;
		}
		.box {
			width: 2.75rem;
			height: 2.75rem;
		}
		.now,
		.bar {
			--control-height: 2.75rem;
		}
	}
</style>
