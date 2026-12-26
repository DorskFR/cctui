<script lang="ts">
	import { WAVE_BARS, barHeight } from '#lib/voice/dictationSession.svelte.ts';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { liveColor } from './liveLabel';
	import VoiceWave from './VoiceWave.svelte';

	let { voice }: { voice: Pick<LiveVoice, 'status' | 'muted' | 'asleep' | 'level'> } = $props();

	const TICK_MS = 80;
	/** The page is this late when something else takes the processor: drawing would delay the voice. */
	const LATE_MS = 60;
	const REST_MS = 2000;
	/** `LiveVoice.level` is the frame RMS times this. */
	const LEVEL_GAIN = 4;

	let levels = $state<number[]>([]);
	$effect(() => {
		let due = performance.now() + TICK_MS;
		let restUntil = 0;
		const ticker = setInterval(() => {
			const now = performance.now();
			if (now - due > LATE_MS) restUntil = now + REST_MS;
			due = now + TICK_MS;
			if (document.hidden || now < restUntil) return;
			const height = voice.muted || voice.asleep ? 0 : barHeight(voice.level / LEVEL_GAIN);
			levels = [...levels, height].slice(-WAVE_BARS);
		}, TICK_MS);
		return () => clearInterval(ticker);
	});
</script>

<VoiceWave {levels} color={liveColor(voice)} dim={voice.muted || voice.asleep} snug />
