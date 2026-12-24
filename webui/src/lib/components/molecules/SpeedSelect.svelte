<script lang="ts">
	import { Select } from '@dorsk/tsumikit';

	const SPEEDS = [0.75, 1, 1.25, 1.5, 2];

	let {
		value,
		none,
		label,
		size,
		onpick
	}: {
		/** Null picks no speed, which only `none` offers. */
		value: number | null;
		none?: string;
		label: string;
		size?: 'sm' | 'md';
		onpick: (speed: number | null) => void;
	} = $props();

	const speeds = $derived(
		value === null || SPEEDS.includes(value) ? SPEEDS : [...SPEEDS, value].sort((a, b) => a - b)
	);
	function change(e: Event) {
		const { value: picked } = e.currentTarget as HTMLSelectElement;
		onpick(picked ? Number(picked) : null);
	}
</script>

<Select value={value === null ? '' : String(value)} style="width:100%" {size} aria-label={label} onchange={change}>
	{#if none !== undefined}<option value="">{none}</option>{/if}
	{#each speeds as s (s)}
		<option value={String(s)}>{s}×</option>
	{/each}
</Select>
