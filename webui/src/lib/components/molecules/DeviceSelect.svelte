<script lang="ts">
	// The microphones or the speakers of this device.
	import { Button, Select } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { settings } from '#lib/settings.svelte.ts';
	import { type AudioDevice, listDevices } from '#lib/voice/devices.ts';

	let { kind, reveal = false }: { kind: 'mic' | 'speaker'; /** Offer to ask for hidden names. */ reveal?: boolean } = $props();

	const setting = $derived(kind === 'mic' ? 'micId' : 'speakerId');
	let devices = $state<AudioDevice[]>([]);
	const load = async () => {
		devices = await listDevices(kind === 'mic' ? 'audioinput' : 'audiooutput');
	};
	/** Device names stay hidden until the page has used the microphone once. */
	const revealNames = async () => {
		const stream = await navigator.mediaDevices?.getUserMedia({ audio: true }).catch(() => null);
		for (const t of stream?.getTracks() ?? []) t.stop();
		await load();
	};
	$effect(() => {
		void load();
		navigator.mediaDevices?.addEventListener('devicechange', load);
		return () => navigator.mediaDevices?.removeEventListener('devicechange', load);
	});
</script>

<div class="device">
	<Select
		value={settings.voice[setting] ?? ''}
		style="width:100%"
		aria-label={kind === 'mic' ? m.settings_voice_mic_label() : m.settings_voice_speaker_label()}
		onchange={(e: Event) => settings.setVoice({ [setting]: (e.currentTarget as HTMLSelectElement).value })}
	>
		<option value="">{m.settings_voice_device_default()}</option>
		{#each devices as d (d.id)}
			<option value={d.id}>{d.label}</option>
		{/each}
	</Select>
	{#if reveal && devices.some((d) => d.label.startsWith('🎙'))}
		<Button variant="ghost" size="sm" onclick={revealNames}>
			{m.settings_voice_device_names()}
		</Button>
	{/if}
</div>

<style>
	.device {
		display: flex;
		gap: var(--sp-2);
		align-items: center;
		width: 100%;
		min-width: 0;
	}
</style>
