<script lang="ts">
	// The one-line header of a foldout strip above the composer.
	let {
		title,
		count,
		now
	}: { title: string; count?: string | number; now?: string } = $props();
</script>

<span class="strip-text">
	<span class="title">{title}</span>
	{#if count !== undefined}<span class="count">{count}</span>{/if}
	{#if now !== undefined}<span class="now" title={now}>{now}</span>{/if}
</span>

<style>
	.strip-text {
		display: flex;
		align-items: baseline;
		gap: var(--sp-2);
		min-width: 0;
		color: var(--text-muted);
		font-size: var(--fs-xs);
		font-weight: var(--fw-normal);
	}
	.title {
		flex: none;
	}
	.count {
		flex: none;
		color: var(--text-faint);
		font-variant-numeric: tabular-nums;
	}
	.now {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--text-faint);
	}
</style>
