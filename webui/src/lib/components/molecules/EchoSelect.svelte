<script lang="ts">
	import { Select, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { echo, ECHO_CHOICES, type EchoChoice } from '#lib/voice/echo.svelte.ts';

	let { size }: { size?: 'sm' | 'md' } = $props();

	const NAMES: Record<EchoChoice, () => string> = {
		auto: m.voice_echo_auto,
		on: m.voice_echo_on,
		off: m.voice_echo_off
	};
	const now = $derived.by(() => {
		if (echo.refused && !echo.on) return m.voice_echo_refused();
		if (echo.choice !== 'auto') return null;
		if (echo.media) return m.voice_echo_now_media();
		if (echo.headphones) return echo.headphones === 'usb' ? m.voice_echo_now_usb() : m.voice_echo_now_wired();
		return m.voice_echo_now_on();
	});
</script>

<div class="echo">
	<Select
		value={echo.choice}
		style="width:100%"
		{size}
		aria-label={m.voice_echo_label()}
		onchange={(e: Event) => echo.pick((e.currentTarget as HTMLSelectElement).value as EchoChoice)}
	>
		{#each ECHO_CHOICES as c (c)}
			<option value={c}>{NAMES[c]()}</option>
		{/each}
	</Select>
	{#if now}<Text size="xs" tone="muted">{now}</Text>{/if}
</div>

<style>
	.echo {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		width: 100%;
	}
</style>
