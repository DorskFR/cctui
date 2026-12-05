<script lang="ts">
	import { Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import ActivityRow from './ActivityRow.svelte';
	import { daysAgo, type ActivityEntry, type DayGroup, type RowAction } from './activity.logic';

	let {
		groups,
		focused,
		onaction
	}: {
		groups: DayGroup[];
		focused: string | null;
		onaction: (entry: ActivityEntry, action: RowAction) => Promise<void>;
	} = $props();

	function label(day: string): string {
		const ago = daysAgo(day);
		if (ago === 0) return m.activity_today();
		if (ago === 1) return m.activity_yesterday();
		const [y, mo, d] = day.split('-').map(Number);
		return new Date(y, mo - 1, d).toLocaleDateString(undefined, {
			weekday: 'short',
			month: 'short',
			day: 'numeric',
			year: y === new Date().getFullYear() ? undefined : 'numeric'
		});
	}
</script>

{#each groups as g (g.day)}
	<div class="day" data-journey="activity-day" data-day={g.day}>
		<h3 class="heading"><Text size="xs" tone="faint" weight="bold">{label(g.day)}</Text></h3>
		<ul class="rows">
			{#each g.entries as entry (entry.key)}
				<ActivityRow {entry} focused={entry.key === focused} {onaction} />
			{/each}
		</ul>
	</div>
{/each}

<style>
	.day {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
	}
	.heading {
		margin: 0;
		font-size: inherit;
	}
	.rows {
		display: flex;
		flex-direction: column;
		margin: 0;
		padding: 0;
		list-style: none;
	}
</style>
