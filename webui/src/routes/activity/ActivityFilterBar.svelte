<script lang="ts">
	import { Button, FilterChips, Input } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import {
		KINDS,
		STATES,
		isFiltered,
		NO_FILTERS,
		type ActivityFilters,
		type ActivityKind,
		type ActivityState
	} from './activity.logic';

	let {
		filters,
		counts,
		onchange
	}: {
		filters: ActivityFilters;
		counts: Partial<Record<ActivityKind | ActivityState, number>>;
		onchange: (next: ActivityFilters) => void;
	} = $props();

	const kindLabel: Record<ActivityKind, () => string> = {
		inbox: m.activity_kind_inbox,
		dispatch: m.activity_kind_dispatch,
		event: m.activity_kind_event,
		notification: m.activity_kind_notification
	};
	const stateLabel: Record<ActivityState, () => string> = {
		failed: m.activity_state_failed,
		pending: m.activity_state_pending,
		ok: m.activity_state_ok,
		cancelled: m.activity_state_cancelled
	};
	const asList = (v: string | string[]) => (Array.isArray(v) ? v : v ? [v] : []);
	let q = $state('');
	$effect.pre(() => {
		q = filters.q;
	});
	const day = (v: unknown) => (typeof v === 'string' && v ? v : null);
</script>

<div class="bar" data-journey="activity-filters">
	<FilterChips
		label={m.activity_kind_label()}
		multiple
		size="sm"
		options={KINDS.map((k) => ({ id: k, label: kindLabel[k](), count: counts[k] }))}
		value={filters.kinds}
		onchange={(v) => onchange({ ...filters, kinds: asList(v) as ActivityKind[] })}
	/>
	<FilterChips
		label={m.activity_state_label()}
		multiple
		size="sm"
		options={STATES.map((s) => ({ id: s, label: stateLabel[s](), count: counts[s] }))}
		value={filters.states}
		onchange={(v) => onchange({ ...filters, states: asList(v) as ActivityState[] })}
	/>
	<div class="row">
		<Input
			type="search"
			size="sm"
			icon="search"
			grow
			placeholder={m.activity_search()}
			aria-label={m.activity_search()}
			bind:value={q}
			onenter={(v) => onchange({ ...filters, q: v.trim() })}
			clearable
			onclear={() => onchange({ ...filters, q: '' })}
			onblur={() => q.trim() !== filters.q && onchange({ ...filters, q: q.trim() })}
		/>
		<label class="date">
			<span>{m.activity_from()}</span>
			<Input
				type="date"
				size="sm"
				value={filters.from ?? ''}
				max={filters.to ?? undefined}
				onchange={(e: Event) => onchange({ ...filters, from: day((e.currentTarget as HTMLInputElement).value) })}
			/>
		</label>
		<label class="date">
			<span>{m.activity_to()}</span>
			<Input
				type="date"
				size="sm"
				value={filters.to ?? ''}
				min={filters.from ?? undefined}
				onchange={(e: Event) => onchange({ ...filters, to: day((e.currentTarget as HTMLInputElement).value) })}
			/>
		</label>
		{#if isFiltered(filters)}
			<Button size="sm" variant="ghost" onclick={() => onchange({ ...NO_FILTERS })}>
				{m.activity_clear_filters()}
			</Button>
		{/if}
	</div>
</div>

<style>
	.bar {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
	.row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-2);
	}
	.date {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		color: var(--text-faint);
		font-size: var(--fs-xs);
	}
</style>
