<script lang="ts">
	import { WAVE_BARS, barHeight } from '#lib/voice/dictationSession.svelte.ts';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { liveColor } from './liveLabel';
	import VoiceWave from './VoiceWave.svelte';

	let { voice }: { voice: Pick<LiveVoice, 'status' | 'muted' | 'asleep' | 'level'> } = $props();

	const TICK_MS = 80;
	/** `LiveVoice.level` is the frame RMS times this. */
	const LEVEL_GAIN = 4;

	let levels = $state<number[]>([]);
	$effect(() => {
		const ticker = setInterval(() => {
			const height = voice.muted || voice.asleep ? 0 : barHeight(voice.level / LEVEL_GAIN);
			levels = [...levels, height].slice(-WAVE_BARS);
		}, TICK_MS);
		return () => clearInterval(ticker);
	});
</script>

<VoiceWave {levels} color={liveColor(voice)} dim={voice.muted || voice.asleep} snug />
