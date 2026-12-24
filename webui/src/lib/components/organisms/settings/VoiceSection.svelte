<script lang="ts">
	import { Button, SegmentedControl, Select, Switch } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import {
		END_OF_TURN_MS,
		settings,
		type VoiceLanguage,
		type VoiceSpokenStyle
	} from '#lib/settings.svelte.ts';
	import { type AudioDevice, canPickSpeaker, listDevices, micBindsSpeaker } from '#lib/voice/devices.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { endpoints, useVoiceConfig } from '#lib/queries/index.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';

	const SPEEDS = [0.75, 1, 1.25, 1.5, 2];
	const REPLY_DELAYS = [0, 500, 1000, 2000, 3000, 5000];

	const voiceConfig = useVoiceConfig();
	const caps = $derived(voiceCaps(voiceConfig.data));
	let voices = $state<string[]>([]);
	const ttsModel = $derived(voiceConfig.data?.tts_model);
	$effect(() => {
		if (!caps.tts || !ttsModel) return;
		let current = true;
		endpoints
			.voiceVoices()
			.then((v) => current && (voices = v.voices))
			.catch(() => {});
		return () => {
			current = false;
		};
	});
	let mics = $state<AudioDevice[]>([]);
	let speakers = $state<AudioDevice[]>([]);
	const loadDevices = async () => {
		mics = await listDevices('audioinput');
		speakers = canPickSpeaker() ? await listDevices('audiooutput') : [];
	};
	/** Device names stay hidden until the page has used the microphone once. */
	const revealNames = async () => {
		const stream = await navigator.mediaDevices?.getUserMedia({ audio: true }).catch(() => null);
		for (const t of stream?.getTracks() ?? []) t.stop();
		await loadDevices();
	};
	$effect(() => {
		void loadDevices();
		navigator.mediaDevices?.addEventListener('devicechange', loadDevices);
		return () => navigator.mediaDevices?.removeEventListener('devicechange', loadDevices);
	});
	const unnamed = $derived(mics.some((d) => d.label.startsWith('🎙')));
	const LANGUAGES: [VoiceLanguage, () => string][] = [
		['auto', m.voice_live_language_auto],
		['en', m.voice_live_language_en],
		['fr', m.voice_live_language_fr]
	];
	const STYLES = [
		{ value: 'brief', label: m.settings_voice_style_brief() },
		{ value: 'normal', label: m.settings_voice_style_normal() },
		{ value: 'verbose', label: m.settings_voice_style_verbose() }
	];
	const PHONE_SPEAKERS = [
		{ value: 'mic', label: m.settings_voice_phone_speaker_auto() },
		{ value: 'media', label: m.settings_voice_phone_speaker_media() }
	];
	const END_OF_TURN = END_OF_TURN_MS.map((ms) => ({ value: String(ms), label: `${ms / 1000} s` }));
	const pick = (e: Event) => (e.currentTarget as HTMLSelectElement).value;

	/** A saved voice the model lacks, which the server swaps for the instance voice. */
	const unavailable = $derived.by(() => {
		const current = settings.voice.voice;
		return current && voices.length && !voices.includes(current) ? current : null;
	});
	const voiceChoices = $derived.by(() => {
		const current = settings.voice.voice;
		return current && !voices.includes(current) ? [current, ...voices] : voices;
	});
	/** The voice the server speaks instead: the instance voice if the model lists it, else its first. */
	const fallback = $derived.by(() => {
		const instance = voiceConfig.data?.tts_voice ?? '';
		return voices.length && !voices.includes(instance) ? voices[0] : instance;
	});
	const voiceLabel = (v: string) =>
		v === unavailable
			? m.settings_voice_voice_unavailable({
					voice: v,
					model: voiceConfig.data?.tts_model ?? '',
					fallback
				})
			: v;
</script>

{#if caps.stt || caps.tts}
	<SettingSection id="voice" icon="🔊" title={m.settings_voice_title()}>
		<SettingGroup>
			{#if caps.tts}
				<SettingRow label={m.settings_voice_autoplay_label()} help={m.settings_voice_autoplay_help()}>
					<Switch
						bind:checked={
							() => settings.voice.autoPlayVoiceNotes,
							(v) => settings.setVoice({ autoPlayVoiceNotes: v })
						}
						label={m.settings_voice_autoplay_label()}
					/>
				</SettingRow>
			{/if}
			{#if caps.stt}
				<SettingRow label={m.settings_voice_mic_label()} help={m.settings_voice_mic_help()}>
					<div class="device">
						<Select
							value={settings.voice.micId ?? ''}
							style="width:100%"
							aria-label={m.settings_voice_mic_label()}
							onchange={(e: Event) => settings.setVoice({ micId: pick(e) })}
						>
							<option value="">{m.settings_voice_device_default()}</option>
							{#each mics as d (d.id)}
								<option value={d.id}>{d.label}</option>
							{/each}
						</Select>
						{#if unnamed}
							<Button variant="ghost" size="sm" onclick={revealNames}>
								{m.settings_voice_device_names()}
							</Button>
						{/if}
					</div>
				</SettingRow>
			{/if}
			{#if caps.tts && canPickSpeaker()}
				<SettingRow label={m.settings_voice_speaker_label()} help={m.settings_voice_speaker_help()}>
					<Select
						value={settings.voice.speakerId ?? ''}
						style="width:100%"
						aria-label={m.settings_voice_speaker_label()}
						onchange={(e: Event) => settings.setVoice({ speakerId: pick(e) })}
					>
						<option value="">{m.settings_voice_device_default()}</option>
						{#each speakers as d (d.id)}
							<option value={d.id}>{d.label}</option>
						{/each}
					</Select>
				</SettingRow>
			{/if}
			{#if caps.live && micBindsSpeaker()}
				<SettingRow label={m.settings_voice_speaker_label()} help={m.settings_voice_phone_speaker_help()} selfLabelled>
					<SegmentedControl
						options={PHONE_SPEAKERS}
						label={m.settings_voice_speaker_label()}
						bind:value={
							() => (settings.voice.phoneHeadphones ? 'media' : 'mic'),
							(v) => settings.setVoice({ phoneHeadphones: v === 'media' })
						}
					/>
				</SettingRow>
			{/if}
			{#if caps.stt}
				<SettingRow label={m.voice_live_language()} help={m.settings_voice_language_help()}>
					<Select
						value={settings.voice.language}
						style="width:100%"
						aria-label={m.voice_live_language()}
						onchange={(e: Event) => settings.setVoice({ language: pick(e) as VoiceLanguage })}
					>
						{#each LANGUAGES as [value, label] (value)}
							<option {value}>{label()}</option>
						{/each}
					</Select>
				</SettingRow>
			{/if}
			{#if caps.tts}
				<SettingRow label={m.settings_voice_voice_label()} help={m.settings_voice_voice_help()}>
					<Select
						value={settings.voice.voice ?? ''}
						style="width:100%"
						aria-label={m.settings_voice_voice_label()}
						onchange={(e: Event) =>
							settings.setVoice({ voice: (e.currentTarget as HTMLSelectElement).value })}
					>
						<option value="">{m.settings_voice_voice_default()}</option>
						{#each voiceChoices as v (v)}
							<option value={v}>{voiceLabel(v)}</option>
						{/each}
					</Select>
				</SettingRow>
				{#if voiceConfig.data?.can_summarize}
					<SettingRow label={m.settings_voice_summarize_label()} help={m.settings_voice_summarize_help()}>
						<Switch
							bind:checked={
								() => settings.voice.summarizeLong,
								(v) => settings.setVoice({ summarizeLong: v })
							}
							label={m.settings_voice_summarize_label()}
						/>
					</SettingRow>
				{/if}
				<SettingRow label={m.settings_voice_speed_label()}>
					<Select
						value={String(settings.voice.speed)}
						style="width:100%"
						onchange={(e) =>
							settings.setVoice({ speed: Number((e.currentTarget as HTMLSelectElement).value) })}
					>
						{#each SPEEDS as s (s)}
							<option value={String(s)}>{s}×</option>
						{/each}
					</Select>
				</SettingRow>
			{/if}
			{#if caps.stt}
				<SettingRow label={m.settings_voice_autosend_label()} help={m.settings_voice_autosend_help()}>
					<Switch
						bind:checked={() => settings.voice.autoSend, (v) => settings.setVoice({ autoSend: v })}
						label={m.settings_voice_autosend_label()}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_media_button_label()} help={m.settings_voice_media_button_help()}>
					<Switch
						bind:checked={() => settings.voice.mediaButton, (v) => settings.setVoice({ mediaButton: v })}
						label={m.settings_voice_media_button_label()}
					/>
				</SettingRow>
			{/if}
			{#if caps.live}
				<SettingRow label={m.settings_voice_sent_sound_label()} help={m.settings_voice_sent_sound_help()}>
					<Switch
						bind:checked={() => settings.voice.sentSound, (v) => settings.setVoice({ sentSound: v })}
						label={m.settings_voice_sent_sound_label()}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_bargein_label()} help={m.settings_voice_bargein_help()}>
					<Switch
						bind:checked={() => settings.voice.bargeIn, (v) => settings.setVoice({ bargeIn: v })}
						label={m.settings_voice_bargein_label()}
					/>
				</SettingRow>
				<SettingRow
					label={m.settings_voice_reply_delay_label()}
					help={m.settings_voice_reply_delay_help()}
				>
					<Select
						value={String(settings.voice.replyDelayMs)}
						style="width:100%"
						aria-label={m.settings_voice_reply_delay_label()}
						onchange={(e: Event) => settings.setVoice({ replyDelayMs: Number(pick(e)) })}
					>
						{#each REPLY_DELAYS as ms (ms)}
							<option value={String(ms)}>{ms / 1000} s</option>
						{/each}
					</Select>
				</SettingRow>
				<SettingRow
					label={m.settings_voice_end_of_turn_label()}
					help={m.settings_voice_end_of_turn_help()}
					selfLabelled
				>
					<SegmentedControl
						options={END_OF_TURN}
						label={m.settings_voice_end_of_turn_label()}
						bind:value={
							() => String(settings.voice.endOfTurnMs),
							(v) => settings.setVoice({ endOfTurnMs: Number(v) })
						}
					/>
				</SettingRow>
				<SettingRow label={m.settings_voice_style_label()} help={m.settings_voice_style_help()} selfLabelled>
					<SegmentedControl
						options={STYLES}
						label={m.settings_voice_style_label()}
						bind:value={
							() => settings.voice.spokenStyle,
							(v) => settings.setVoice({ spokenStyle: v as VoiceSpokenStyle })
						}
					/>
				</SettingRow>
			{/if}
		</SettingGroup>
	</SettingSection>
{/if}

<style>
	.device {
		display: flex;
		gap: var(--sp-2);
		align-items: center;
		width: 100%;
	}
</style>
