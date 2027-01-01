<script lang="ts">
	// A number of seconds on the kit's slider. The number beside it follows the
	// finger; `onpick` hears only where it lets go, and each step of a key.
	import { Slider } from '@dorsk/tsumikit';
	import { getLocale } from '#lib/paraglide/runtime.js';
	import type { MsRange } from '#lib/settings.svelte.ts';

	let {
		value,
		range,
		label,
		disabled = false,
		onpick
	}: {
		/** In ms. */
		value: number;
		range: MsRange;
		label: string;
		disabled?: boolean;
		onpick: (ms: number) => void;
	} = $props();

	let dragged = $state<number | null>(null);
	const said = (e: Event) => Number((e.currentTarget as HTMLInputElement).value);
	const seconds = (ms: number) => `${(ms / 1000).toLocaleString(getLocale())} s`;
</script>

<Slider
	min={range.min}
	max={range.max}
	step={range.step}
	value={dragged ?? value}
	showValue
	format={seconds}
	{label}
	{disabled}
	oninput={(e) => (dragged = said(e))}
	onchange={(e: Event) => {
		onpick(said(e));
		dragged = null;
	}}
	onblur={() => (dragged = null)}
/>
